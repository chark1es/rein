//! Content-addressed blob storage, chunked uploads and refcount GC (ADR-008).
//!
//! # Layout
//!
//! ```text
//! <data_dir>/blobs/meta.db             SQLite metadata + refcounts
//! <data_dir>/blobs/ab/cdef...          committed blob bytes
//! <data_dir>/blobs/ab/cdef.thumb.png   256 px thumbnail, when generated
//! <data_dir>/blobs/pending/up_...part  in-flight upload bytes
//! <data_dir>/attachments/th_.../...    per-thread materialised copy
//! ```
//!
//! Blobs are addressed by the BLAKE3 digest of their bytes, so two messages
//! carrying the same file store it once. Refcounts keep a blob alive while a
//! thread references it; the GC only removes rows that are unreferenced and
//! older than the configured grace window, which keeps an upload that has just
//! been committed but not yet attached from being swept between two requests.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_harness::image_decode;
use rein_protocol::{
    Attachment, AttachmentId, BlobDownload, BlobInfo, BlobRange, ProtoError, ProtoErrorCode,
    ThreadId, UploadState, UploadTicket,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

use super::upload::AppendError;
use super::upload::{UPLOAD_CHUNK_SIZE, UploadOwner, UploadSession};

/// Longest display name kept in metadata; the filesystem limit is 255 bytes
/// and the id prefix is added on materialisation.
const MAX_NAME_LEN: usize = 120;

/// Starts the holder of one ordinary send or queue edit; see
/// [`new_send_holder`]. A guest's holder is its own transcript item id.
const SEND_HOLD_PREFIX: &str = "send:";

/// Attachment storage failures, mapped to protocol errors at the boundary.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The blob or upload does not exist (or was swept).
    #[error("attachment {0} does not exist")]
    NotFound(String),
    /// The upload id is unknown.
    #[error("upload {0} does not exist or was already swept")]
    UploadNotFound(String),
    /// A declared size exceeds the configured limit.
    #[error("attachment is {size} bytes; this daemon accepts at most {max}")]
    TooLarge {
        /// Declared size.
        size: u64,
        /// Configured maximum.
        max: u64,
    },
    /// A frame arrived out of order.
    #[error("chunk {got} arrived before the daemon expected it (expected {expected})")]
    ChunkSequence {
        /// Expected sequence.
        expected: u64,
        /// Sequence received.
        got: u64,
    },
    /// One binary frame was larger than the advertised chunk size.
    #[error("chunk is {got} bytes; the daemon accepts at most {max} per frame")]
    ChunkTooLarge {
        /// Payload length.
        got: usize,
        /// Advertised maximum.
        max: usize,
    },
    /// The upload is shorter than declared.
    #[error("upload is incomplete: received {received} of {size} bytes")]
    Incomplete {
        /// Bytes accepted.
        received: u64,
        /// Declared size.
        size: u64,
    },
    /// The declared digest is not a BLAKE3 address.
    #[error("declared hash {0:?} is not 64 lowercase hex characters")]
    InvalidHash(String),
    /// The bytes do not hash to the declared digest.
    #[error("content hash did not match the declared digest")]
    HashMismatch,
    /// A file that claims to be an image does not contain image bytes.
    #[error("the file claims to be an image but its bytes are not a recognised image")]
    InvalidImage,
    /// The display name was unusable.
    #[error("the attachment name is not usable")]
    InvalidName,
    /// The blob database failed.
    #[error("blob database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A file operation failed.
    #[error("attachment storage error: {0}")]
    Io(#[from] std::io::Error),
}

impl BlobError {
    /// The wire error shown under the composer.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::NotFound(id) => ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("attachment {id} is no longer available"),
                "Upload the file again, then send the message",
            ),
            Self::UploadNotFound(id) => ProtoError::new(
                ProtoErrorCode::NotFound,
                format!("upload {id} is no longer available"),
                "Start the upload again; nothing was attached",
            ),
            Self::TooLarge { size, max } => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!(
                    "the attachment is {} MiB; the limit is {} MiB",
                    size / (1024 * 1024),
                    max / (1024 * 1024)
                ),
                "Choose a smaller file or split it before sending",
            ),
            Self::ChunkSequence { expected, got } => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!("upload chunk {got} arrived when the daemon expected {expected}"),
                "QueryUpload for the accepted byte count, then resume from there",
            ),
            Self::ChunkTooLarge { got, max } => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!("upload chunk is {got} bytes; the frame limit is {max}"),
                "Split the file into smaller chunks and retry",
            ),
            Self::Incomplete { received, size } => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!("upload has {received} of {size} bytes"),
                "Send the missing bytes, or abort the upload and retry",
            ),
            Self::InvalidHash(value) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                format!("{value:?} is not a BLAKE3 content address"),
                "Recompute the 64-character lowercase BLAKE3 digest and retry",
            ),
            Self::HashMismatch => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "the uploaded bytes do not match the declared BLAKE3 digest",
                "Recompute the digest from the exact bytes and retry the commit",
            ),
            Self::InvalidImage => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "the file is named like an image but does not contain image data",
                "Choose a real PNG, JPEG, GIF or WebP file, or send it as a document",
            ),
            Self::InvalidName => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "the attachment name is not usable",
                "Rename the file with a normal name and retry",
            ),
            Self::Database(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.to_string(),
                "Retry the request",
            ),
            Self::Io(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.to_string(),
                "Retry the request",
            ),
        }
    }
}

/// Resolves upload ids for the thread manager and materialises them per thread.
#[async_trait]
pub trait AttachmentResolver: Send + Sync {
    /// Looks up committed blobs, writes a per-thread copy and retains them.
    async fn resolve(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
    ) -> Result<Vec<Attachment>, BlobError>;

    /// Undoes every retain [`Self::resolve`] took for `thread_id`, including
    /// the per-thread files it materialised.
    ///
    /// A fork adopts its attachments all or nothing: the daemon resolves them
    /// for the new thread before the thread is journaled, so a failure part way
    /// through — or a failed journal append — has to leave nothing behind.
    /// Releasing an id this thread never retained is a no-op, which lets a
    /// rollback name the whole batch.
    async fn release(&self, thread_id: &ThreadId, ids: &[AttachmentId]) -> Result<(), BlobError>;
    /// Resolves the ids for a send or a queue edit on behalf of `holder`.
    ///
    /// The references are recorded under `holder` in the same transaction that
    /// takes them, so the caller can either confirm exactly the references it
    /// took or release exactly those, never a reference another message of the
    /// same thread already held. A failure takes nothing and leaves no file. A
    /// resolver that cannot track holds keeps the plain behaviour.
    async fn resolve_for(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
        holder: &str,
    ) -> Result<Vec<Attachment>, BlobError> {
        let _ = holder;
        self.resolve(thread_id, ids).await
    }

    /// Hands `holder`'s references to the message they were taken for: it was
    /// accepted, or may have been.
    async fn confirm_hold(&self, holder: &str) -> Result<(), BlobError> {
        let _ = holder;
        Ok(())
    }

    /// Gives `holder`'s references back after a definite refusal, with every
    /// per-thread copy no other message of that thread uses.
    async fn release_hold(&self, holder: &str) -> Result<(), BlobError> {
        let _ = holder;
        Ok(())
    }
}

/// A holder for one attempt of a send or a queue edit.
///
/// Each attempt has its own, so a refused attempt can never give back the
/// references of a retry that was accepted.
pub(crate) fn new_send_holder() -> String {
    format!("{SEND_HOLD_PREFIX}{}", ThreadId::new_uuid_v7().as_str())
}

/// The daemon's content-addressed blob store.
pub struct BlobStore {
    root: PathBuf,
    attachments_root: PathBuf,
    max_bytes: u64,
    grace: Duration,
    pool: SqlitePool,
    uploads: Mutex<UploadBook>,
    next_stream: AtomicU32,
    /// Serialises the two halves that touch one blob's file and row: "put
    /// the bytes in place and upsert the row" (an upload's commit, an adopted
    /// image) and "delete the row and unlink the file" (the sweep, an
    /// immediate discard). Without it a sweep could unlink a file a re-upload
    /// had just found intact, leaving a fresh row with no bytes. Striped by
    /// blob id, so memory stays fixed.
    blob_locks: Box<[tokio::sync::Mutex<()>]>,
    /// Serialises "write a thread's copy and take its reference" with "give
    /// the reference back and remove the copy". Without it a refused send
    /// could remove the copy another send of the same file had just found in
    /// place. Striped by thread id. No blob lock is taken while one is held.
    thread_locks: Box<[tokio::sync::Mutex<()>]>,
}

/// Stripes in [`BlobStore::blob_locks`] and [`BlobStore::thread_locks`].
const BLOB_LOCK_STRIPES: usize = 64;

#[derive(Default)]
struct UploadBook {
    by_id: HashMap<String, UploadSession>,
    by_stream: HashMap<u32, String>,
}

/// Refuses an upload the caller does not own, without revealing it exists.
fn check_owner(session: &UploadSession, owner: UploadOwner) -> Result<(), BlobError> {
    if session.owner == owner {
        Ok(())
    } else {
        Err(BlobError::UploadNotFound(session.upload_id.clone()))
    }
}

impl std::fmt::Debug for BlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobStore")
            .field("root", &self.root)
            .field("max_bytes", &self.max_bytes)
            .field("grace", &self.grace)
            .finish_non_exhaustive()
    }
}

impl BlobStore {
    /// Opens (or creates) the store under `root`.
    pub async fn open(
        root: impl Into<PathBuf>,
        attachments_root: impl Into<PathBuf>,
        max_bytes: u64,
        grace: Duration,
    ) -> Result<Self, BlobError> {
        let root = root.into();
        let attachments_root = attachments_root.into();
        create_private_dir(&root)?;
        create_private_dir(&root.join("pending"))?;
        create_private_dir(&attachments_root)?;

        let options = rein_core::wal_store_options(
            SqliteConnectOptions::new()
                .filename(root.join("meta.db"))
                .create_if_missing(true),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;

        let store = Self {
            root,
            attachments_root,
            max_bytes,
            grace,
            pool,
            uploads: Mutex::new(UploadBook::default()),
            next_stream: AtomicU32::new(1),
            blob_locks: new_lock_stripes(),
            thread_locks: new_lock_stripes(),
        };
        store.ensure_schema().await?;
        store.forget_interrupted_sends().await?;
        rein_core::optimize_sqlite_on_open(&store.pool).await;
        Ok(store)
    }

    /// The configured maximum blob size.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    async fn ensure_schema(&self) -> Result<(), BlobError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS blobs (
                id            TEXT PRIMARY KEY,
                name          TEXT NOT NULL,
                mime          TEXT NOT NULL,
                size          INTEGER NOT NULL,
                created_at    TEXT NOT NULL,
                refcount      INTEGER NOT NULL DEFAULT 0,
                has_thumbnail INTEGER NOT NULL DEFAULT 0
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS blob_thread_refs (
                blob_id   TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                refs      INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (blob_id, thread_id)
            )",
        )
        .execute(&self.pool)
        .await?;
        // References a send or a queue edit has taken for its thread but not
        // yet settled. The holder names the attempt (for a guest Send, its
        // request, which recovery settles), so a refusal releases exactly what
        // that attempt took even when the same file is also attached to an
        // earlier message in the thread. A hold is one reference
        // per blob: taking it again for a retry is a no-op, so release always
        // gives back exactly what was taken.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS blob_holds (
                holder    TEXT NOT NULL,
                blob_id   TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                PRIMARY KEY (holder, blob_id)
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_blobs_unreferenced
             ON blobs (refcount, created_at)",
        )
        .execute(&self.pool)
        .await?;
        // Images an agent showed in a thread by path (ADR-128). The copy is
        // kept under the thread's reference, so the image stays visible after
        // the agent deletes its temporary file; size and mtime let a repeat
        // ask skip reading a file that has not changed.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS message_images (
                thread_id TEXT NOT NULL,
                path_key  TEXT NOT NULL,
                blob_id   TEXT NOT NULL,
                size      INTEGER NOT NULL,
                mtime_ns  INTEGER NOT NULL,
                PRIMARY KEY (thread_id, path_key)
            )",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drops the hold rows of sends a stopped daemon never settled, keeping
    /// their references.
    ///
    /// Whether such a message was accepted is not known here, so its files
    /// stay with the thread. Only the rows go: left behind, they would keep
    /// the blobs from ever being swept. Guest holds stay for their own
    /// recovery, which reads the answer from the journal.
    async fn forget_interrupted_sends(&self) -> Result<(), BlobError> {
        sqlx::query("DELETE FROM blob_holds WHERE substr(holder, 1, ?) = ?")
            .bind(SEND_HOLD_PREFIX.len() as i64)
            .bind(SEND_HOLD_PREFIX)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The copy kept of an image a thread's agent showed by path, with the
    /// file's size and mtime when it was copied. `None` when there is no copy
    /// or its blob is gone.
    pub async fn message_image(
        &self,
        thread_id: &ThreadId,
        path_key: &str,
    ) -> Result<Option<(BlobInfo, u64, i64)>, BlobError> {
        let row = sqlx::query(
            "SELECT blob_id, size, mtime_ns FROM message_images
             WHERE thread_id = ? AND path_key = ?",
        )
        .bind(thread_id.as_str())
        .bind(path_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id = AttachmentId::new(row.try_get::<String, _>("blob_id")?);
        let size: i64 = row.try_get("size")?;
        let mtime: i64 = row.try_get("mtime_ns")?;
        match self.info(&id).await {
            Ok(info) => Ok(Some((info, size.max(0) as u64, mtime))),
            Err(BlobError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Stores the bytes of an image a thread's agent showed by path and
    /// records the copy against `(thread_id, path_key)`.
    ///
    /// The caller has already checked the file is a referenced, regular image
    /// under the size cap and sniffed its media type. The blob dedupes by
    /// content like an upload, gets the same 256 px thumbnail when the image
    /// crate can decode it, and is held by one reference of the thread for as
    /// long as any of the thread's paths points at it.
    pub async fn adopt_message_image(
        &self,
        thread_id: &ThreadId,
        path_key: &str,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
        mtime_ns: i64,
    ) -> Result<BlobInfo, BlobError> {
        let name = sanitize_name(name)?;
        let size = bytes.len() as u64;
        let id = AttachmentId::from_content(&bytes);
        let blob_path = self.blob_path(&id);
        let raster = mime.starts_with("image/") && mime != "image/svg+xml";
        // Held until the row is written: a sweep of this blob waits, so the
        // file found or written here is still there when the row says so.
        let _placing = self.blob_lock(&id).await;
        let written = blob_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), BlobError> {
            let intact = std::fs::metadata(&written).is_ok_and(|meta| meta.len() == size);
            if !intact {
                if let Some(parent) = written.parent() {
                    create_private_dir(parent)?;
                }
                std::fs::write(&written, &bytes)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| BlobError::Io(std::io::Error::other(error)))??;
        let has_thumbnail = raster && make_thumbnail(blob_path).await;

        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO blobs (id, name, mime, size, created_at, refcount, has_thumbnail)
             VALUES (?, ?, ?, ?, ?, 0, ?)
             ON CONFLICT(id) DO UPDATE SET
                created_at = excluded.created_at,
                has_thumbnail = MAX(blobs.has_thumbnail, excluded.has_thumbnail)",
        )
        .bind(id.as_str())
        .bind(&name)
        .bind(mime)
        .bind(size as i64)
        .bind(Utc::now().to_rfc3339())
        .bind(i64::from(has_thumbnail))
        .execute(&mut *transaction)
        .await?;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT blob_id FROM message_images WHERE thread_id = ? AND path_key = ?",
        )
        .bind(thread_id.as_str())
        .bind(path_key)
        .fetch_optional(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO message_images (thread_id, path_key, blob_id, size, mtime_ns)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(thread_id, path_key) DO UPDATE SET
                blob_id = excluded.blob_id, size = excluded.size, mtime_ns = excluded.mtime_ns",
        )
        .bind(thread_id.as_str())
        .bind(path_key)
        .bind(id.as_str())
        .bind(size as i64)
        .bind(mtime_ns)
        .execute(&mut *transaction)
        .await?;
        // One thread reference per blob the thread's paths point at: taken
        // when the first path points at it, given back when the last stops.
        if previous.as_deref() != Some(id.as_str()) {
            let held: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM message_images
                 WHERE thread_id = ? AND blob_id = ? AND path_key != ?",
            )
            .bind(thread_id.as_str())
            .bind(id.as_str())
            .bind(path_key)
            .fetch_optional(&mut *transaction)
            .await?;
            if held.is_none() {
                take_thread_ref(&mut transaction, thread_id, &id).await?;
            }
            if let Some(previous) = previous {
                let still: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM message_images WHERE thread_id = ? AND blob_id = ?",
                )
                .bind(thread_id.as_str())
                .bind(&previous)
                .fetch_optional(&mut *transaction)
                .await?;
                if still.is_none() {
                    drop_thread_ref(&mut transaction, thread_id, &previous).await?;
                }
            }
        }
        transaction.commit().await?;
        self.info(&id).await
    }

    /// Opens a chunked upload and returns the stream id to write to.
    pub fn begin_upload(
        &self,
        owner: UploadOwner,
        name: &str,
        size: u64,
        mime_hint: Option<String>,
    ) -> Result<UploadTicket, BlobError> {
        if size > self.max_bytes {
            return Err(BlobError::TooLarge {
                size,
                max: self.max_bytes,
            });
        }
        let name = sanitize_name(name)?;
        let upload_id = new_upload_id();
        let stream_id = self.next_stream.fetch_add(1, Ordering::SeqCst);
        let path = self.root.join("pending").join(format!("{upload_id}.part"));
        std::fs::write(&path, [])?;
        let session = UploadSession::new(
            upload_id.clone(),
            stream_id,
            name,
            size,
            mime_hint,
            path,
            owner,
        );
        let mut book = self.book();
        book.by_stream.insert(stream_id, upload_id.clone());
        book.by_id.insert(upload_id.clone(), session);
        Ok(UploadTicket {
            upload_id,
            stream_id,
            chunk_size: UPLOAD_CHUNK_SIZE,
        })
    }

    /// Appends one binary chunk and returns the new resumable state.
    pub fn append_chunk(
        &self,
        owner: UploadOwner,
        stream_id: u32,
        seq: u64,
        payload: &[u8],
    ) -> Result<UploadState, BlobError> {
        if payload.len() > UPLOAD_CHUNK_SIZE as usize {
            return Err(BlobError::ChunkTooLarge {
                got: payload.len(),
                max: UPLOAD_CHUNK_SIZE as usize,
            });
        }
        let mut book = self.book();
        let upload_id = book
            .by_stream
            .get(&stream_id)
            .cloned()
            .ok_or_else(|| BlobError::UploadNotFound(format!("stream {stream_id}")))?;
        let session = book
            .by_id
            .get_mut(&upload_id)
            .ok_or_else(|| BlobError::UploadNotFound(upload_id.clone()))?;
        check_owner(session, owner)?;
        session
            .append(seq, payload, self.max_bytes)
            .map_err(|error| match error {
                AppendError::Gap { expected, got } => BlobError::ChunkSequence { expected, got },
                AppendError::TooLargeChunk { got, max } => BlobError::ChunkTooLarge { got, max },
                AppendError::TooLong { total, declared } => BlobError::TooLarge {
                    size: total,
                    max: declared,
                },
                AppendError::Io(error) => BlobError::Io(error),
            })?;
        Ok(session.state())
    }

    /// Verifies and finishes an upload, deduping against an existing blob.
    pub async fn commit_upload(
        &self,
        owner: UploadOwner,
        upload_id: &str,
        declared_blake3: &str,
    ) -> Result<BlobInfo, BlobError> {
        if !is_blake3_hex(declared_blake3) {
            return Err(BlobError::InvalidHash(declared_blake3.to_owned()));
        }
        let (snapshot, already_committed) = {
            let book = self.book();
            let session = book
                .by_id
                .get(upload_id)
                .ok_or_else(|| BlobError::UploadNotFound(upload_id.to_owned()))?;
            check_owner(session, owner)?;
            match &session.committed {
                Some(committed) => (None, Some(committed.clone())),
                None => (
                    Some(Snapshot {
                        path: session.path.clone(),
                        name: session.name.clone(),
                        size: session.size,
                        received: session.received,
                        mime_hint: session.mime_hint.clone(),
                    }),
                    None,
                ),
            }
        };
        if let Some(committed) = already_committed {
            return self.info(&committed).await;
        }
        let snapshot = snapshot.expect("an uncommitted upload has a snapshot");

        if snapshot.received != snapshot.size {
            return Err(BlobError::Incomplete {
                received: snapshot.received,
                size: snapshot.size,
            });
        }

        // Hashing, sniffing and copying read the file in pieces on the
        // blocking pool, so a large upload neither sits whole in memory nor
        // holds an async worker (t3code #52888).
        let declared = declared_blake3.to_owned();
        let checking = snapshot.clone();
        let (id, mime, length) =
            tokio::task::spawn_blocking(move || verify_upload(&checking, &declared))
                .await
                .map_err(|error| BlobError::Io(std::io::Error::other(error)))??;
        // From placing the bytes until the row is written, a sweep of this
        // blob waits: it can't unlink a file this commit found intact.
        let _placing = self.blob_lock(&id).await;
        let blob_root = self.root.clone();
        let placing = snapshot.path.clone();
        let placed_id = id.clone();
        tokio::task::spawn_blocking(move || place_upload(&blob_root, &placed_id, &placing, length))
            .await
            .map_err(|error| BlobError::Io(std::io::Error::other(error)))??;
        let has_thumbnail = mime.starts_with("image/") && make_thumbnail(self.blob_path(&id)).await;

        let created_at = Utc::now();
        sqlx::query(
            "INSERT INTO blobs (id, name, mime, size, created_at, refcount, has_thumbnail)
             VALUES (?, ?, ?, ?, ?, 0, ?)
             ON CONFLICT(id) DO UPDATE SET
                created_at = excluded.created_at,
                has_thumbnail = MAX(blobs.has_thumbnail, excluded.has_thumbnail)",
        )
        .bind(id.as_str())
        .bind(&snapshot.name)
        .bind(&mime)
        .bind(snapshot.size as i64)
        .bind(created_at.to_rfc3339())
        .bind(i64::from(has_thumbnail))
        .execute(&self.pool)
        .await?;

        // The pending file is no longer needed once the content is in place.
        let _ = std::fs::remove_file(&snapshot.path);
        {
            let mut book = self.book();
            if let Some(session) = book.by_id.get_mut(upload_id) {
                session.committed = Some(id.clone());
            }
        }

        self.info(&id).await
    }

    /// Discards an upload and its partial bytes.
    pub fn abort_upload(&self, owner: UploadOwner, upload_id: &str) -> Result<(), BlobError> {
        {
            let book = self.book();
            let session = book
                .by_id
                .get(upload_id)
                .ok_or_else(|| BlobError::UploadNotFound(upload_id.to_owned()))?;
            check_owner(session, owner)?;
        }
        self.remove_upload(upload_id)
    }

    /// Removes one upload regardless of owner (the sweeper and an authorised
    /// abort use this).
    fn remove_upload(&self, upload_id: &str) -> Result<(), BlobError> {
        let mut book = self.book();
        let session = book
            .by_id
            .remove(upload_id)
            .ok_or_else(|| BlobError::UploadNotFound(upload_id.to_owned()))?;
        book.by_stream.remove(&session.stream_id);
        let _ = std::fs::remove_file(&session.path);
        Ok(())
    }

    /// Resumable progress of one upload.
    pub fn query_upload(
        &self,
        owner: UploadOwner,
        upload_id: &str,
    ) -> Result<UploadState, BlobError> {
        let book = self.book();
        let session = book
            .by_id
            .get(upload_id)
            .ok_or_else(|| BlobError::UploadNotFound(upload_id.to_owned()))?;
        check_owner(session, owner)?;
        Ok(session.state())
    }

    /// Metadata for one committed blob.
    pub async fn info(&self, id: &AttachmentId) -> Result<BlobInfo, BlobError> {
        let row = sqlx::query(
            "SELECT id, name, mime, size, created_at, has_thumbnail FROM blobs WHERE id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| BlobError::NotFound(id.to_string()))?;
        row_to_info(&row)
    }

    /// Every blob `thread_id` uses (files attached to its messages and images
    /// shown in it), newest first.
    pub async fn thread_blobs(&self, thread_id: &ThreadId) -> Result<Vec<BlobInfo>, BlobError> {
        let rows = sqlx::query(
            "SELECT b.id, b.name, b.mime, b.size, b.created_at, b.has_thumbnail FROM blobs b \
             JOIN blob_thread_refs r ON r.blob_id = b.id \
             WHERE r.thread_id = ? AND r.refs > 0 ORDER BY b.created_at DESC, b.id",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_info).collect()
    }

    /// Metadata and the whole content of one committed blob, for the daemon's
    /// own use (a dictation recording it transcribes).
    ///
    /// A blob larger than `max` is refused from its recorded size, before a
    /// byte of it is read into memory.
    pub async fn read_at_most(
        &self,
        id: &AttachmentId,
        max: u64,
    ) -> Result<(BlobInfo, Vec<u8>), BlobError> {
        let info = self.info(id).await?;
        if info.size > max {
            return Err(BlobError::TooLarge {
                size: info.size,
                max,
            });
        }
        let path = self.blob_path(id);
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
            .await
            .map_err(|error| BlobError::Io(std::io::Error::other(error)))??;
        Ok((info, bytes))
    }

    /// Deletes a committed blob now if nothing uses it: no thread references
    /// it and no send holds it. A dictation recording is gone once its text
    /// is back, instead of waiting for the sweep. Returns whether it went.
    pub async fn discard_if_unused(&self, id: &AttachmentId) -> Result<bool, BlobError> {
        let _removing = self.blob_lock(id).await;
        let mut transaction = self.pool.begin().await?;
        let deleted = sqlx::query(
            "DELETE FROM blobs WHERE id = ? AND refcount <= 0 \
             AND NOT EXISTS (SELECT 1 FROM blob_holds WHERE blob_id = ?) \
             AND NOT EXISTS (SELECT 1 FROM blob_thread_refs WHERE blob_id = ? AND refs > 0)",
        )
        .bind(id.as_str())
        .bind(id.as_str())
        .bind(id.as_str())
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            > 0;
        if deleted {
            sqlx::query("DELETE FROM blob_thread_refs WHERE blob_id = ?")
                .bind(id.as_str())
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        if deleted {
            let _ = std::fs::remove_file(self.blob_path(id));
            let _ = std::fs::remove_file(self.thumbnail_path(id));
        }
        Ok(deleted)
    }

    /// A stream id no upload or download of this daemon uses.
    pub fn next_stream_id(&self) -> u32 {
        self.next_stream.fetch_add(1, Ordering::SeqCst)
    }

    /// Metadata and bytes, read in one go. A connection streams them with
    /// [`Self::open_download`] instead.
    pub async fn download(
        &self,
        id: &AttachmentId,
        range: Option<BlobRange>,
        thumbnail: bool,
    ) -> Result<(BlobDownload, Vec<u8>), BlobError> {
        let (download, source) = self.open_download(id, range, thumbnail).await?;
        let len = usize::try_from(download.size).unwrap_or(usize::MAX);
        let bytes = tokio::task::spawn_blocking(move || source.open()?.next_chunk(len))
            .await
            .map_err(|error| BlobError::Io(std::io::Error::other(error)))??;
        Ok((download, bytes))
    }

    /// Metadata for a `GetBlob` response, and where its bytes are read from.
    /// Reads none of them yet.
    pub async fn open_download(
        &self,
        id: &AttachmentId,
        range: Option<BlobRange>,
        thumbnail: bool,
    ) -> Result<(BlobDownload, BlobSource), BlobError> {
        let info = self.info(id).await?;
        if thumbnail && !info.has_thumbnail {
            return Err(BlobError::NotFound(format!(
                "thumbnail for {}",
                id.as_str()
            )));
        }
        let path = if thumbnail {
            self.thumbnail_path(id)
        } else {
            self.blob_path(id)
        };
        let offset = range.map(|range| range.offset).unwrap_or(0);
        let length = range.and_then(|range| range.length);
        let whole = tokio::fs::metadata(&path).await?.len();
        let size = range_len(whole, offset, length).ok_or_else(|| {
            BlobError::NotFound(format!("byte offset {offset} in {}", id.as_str()))
        })?;
        let stream_id = self.next_stream.fetch_add(1, Ordering::SeqCst);
        Ok((
            BlobDownload {
                id: id.clone(),
                name: info.name,
                mime: if thumbnail {
                    "image/png".to_owned()
                } else {
                    info.mime
                },
                size,
                offset,
                stream_id,
                thumbnail,
            },
            BlobSource {
                path,
                whole,
                offset,
                size,
            },
        ))
    }

    /// Increments a blob's refcount and records which thread uses it.
    pub async fn retain(&self, thread_id: &ThreadId, id: &AttachmentId) -> Result<(), BlobError> {
        let updated = sqlx::query("UPDATE blobs SET refcount = refcount + 1 WHERE id = ?")
            .bind(id.as_str())
            .execute(&self.pool)
            .await?;
        if updated.rows_affected() == 0 {
            return Err(BlobError::NotFound(id.to_string()));
        }
        sqlx::query(
            "INSERT INTO blob_thread_refs (blob_id, thread_id, refs) VALUES (?, ?, 1)
             ON CONFLICT(blob_id, thread_id) DO UPDATE SET refs = refs + 1",
        )
        .bind(id.as_str())
        .bind(thread_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Releases a thread's refcount and its claim on `id`.
    ///
    /// The counterpart of [`Self::retain`] for a caller that has to undo a
    /// partial adoption. Releasing an id the thread never retained, or the same
    /// id twice, changes nothing.
    pub async fn release(&self, thread_id: &ThreadId, id: &AttachmentId) -> Result<(), BlobError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE blob_thread_refs SET refs = refs - 1
             WHERE blob_id = ? AND thread_id = ? AND refs > 0",
        )
        .bind(id.as_str())
        .bind(thread_id.as_str())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() > 0 {
            sqlx::query(
                "DELETE FROM blob_thread_refs WHERE blob_id = ? AND thread_id = ? AND refs <= 0",
            )
            .bind(id.as_str())
            .bind(thread_id.as_str())
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE blobs SET refcount = refcount - 1 WHERE id = ? AND refcount > 0")
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// How many retains the store currently holds for one blob.
    ///
    /// Tests use it to prove a failed adoption left nothing behind.
    #[cfg(test)]
    pub(crate) async fn refcount(&self, id: &AttachmentId) -> Result<i64, BlobError> {
        let row = sqlx::query("SELECT refcount FROM blobs WHERE id = ?")
            .bind(id.as_str())
            .fetch_one(&self.pool)
            .await?;
        row.try_get("refcount").map_err(BlobError::from)
    }

    /// Deletes unreferenced blobs older than the grace window.
    ///
    /// Returns the number of blobs removed. Pending uploads that were never
    /// committed are swept on the same schedule.
    pub async fn gc(&self) -> Result<usize, BlobError> {
        let cutoff = Utc::now()
            - chrono::Duration::from_std(self.grace).unwrap_or_else(|_| chrono::Duration::zero());
        let cutoff_text = cutoff.to_rfc3339();

        let mut removed = 0;
        for id in self.gc_candidates(&cutoff_text).await? {
            if self.sweep_blob(&id, &cutoff_text).await? {
                removed += 1;
            }
        }

        // In-memory uploads that lost their client before committing, and
        // committed ones past the grace (ADR-123): a committed session is
        // kept only so a retried commit answers the same blob, which a client
        // does within moments, not for the life of the daemon.
        let stale: Vec<String> = {
            let book = self.book();
            book.by_id
                .iter()
                .filter(|(_, session)| session.created_at < cutoff)
                .map(|(id, _)| id.to_owned())
                .collect()
        };
        for upload_id in stale {
            let _ = self.remove_upload(&upload_id);
        }

        // A crash can leave a `.part` file with no session; sweep those too.
        if let Ok(entries) = std::fs::read_dir(self.root.join("pending")) {
            for entry in entries.flatten() {
                let path = entry.path();
                let stale = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .map(|modified| {
                        modified
                            < std::time::SystemTime::now()
                                .checked_sub(self.grace)
                                .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
                    })
                    .unwrap_or(false);
                if stale {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        Ok(removed)
    }

    /// Blobs the sweep may delete: unreferenced and committed before
    /// `cutoff`. Only a candidate list; [`Self::sweep_blob`] decides again.
    async fn gc_candidates(&self, cutoff: &str) -> Result<Vec<AttachmentId>, BlobError> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM blobs WHERE refcount <= 0 AND created_at < ? ORDER BY created_at",
        )
        .bind(cutoff)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids.into_iter().map(AttachmentId::new).collect())
    }

    /// Deletes one swept blob if it is still unused, and its file only when
    /// the row went.
    ///
    /// The check and the delete are one statement in one transaction, so a
    /// message that takes the blob after [`Self::gc_candidates`] listed it, or
    /// a re-upload that refreshed its `created_at`, keeps it (t3code #7941).
    ///
    /// The row and the file go under the blob's lock, so a commit or an
    /// adoption of the same bytes either finishes first (and its fresh
    /// `created_at` keeps the blob) or starts after the file is gone (and
    /// writes it again).
    async fn sweep_blob(&self, id: &AttachmentId, cutoff: &str) -> Result<bool, BlobError> {
        let _removing = self.blob_lock(id).await;
        let mut transaction = self.pool.begin().await?;
        let deleted = sqlx::query(
            "DELETE FROM blobs WHERE id = ? AND refcount <= 0 AND created_at < ? \
             AND NOT EXISTS (SELECT 1 FROM blob_holds WHERE blob_id = ?) \
             AND NOT EXISTS (SELECT 1 FROM blob_thread_refs WHERE blob_id = ? AND refs > 0)",
        )
        .bind(id.as_str())
        .bind(cutoff)
        .bind(id.as_str())
        .bind(id.as_str())
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            > 0;
        if deleted {
            sqlx::query("DELETE FROM blob_thread_refs WHERE blob_id = ?")
                .bind(id.as_str())
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        if deleted {
            let _ = std::fs::remove_file(self.blob_path(id));
            let _ = std::fs::remove_file(self.thumbnail_path(id));
        }
        Ok(deleted)
    }

    /// The lock for one blob's file and row; see [`Self::blob_locks`].
    async fn blob_lock(&self, id: &AttachmentId) -> tokio::sync::MutexGuard<'_, ()> {
        lock_stripe(&self.blob_locks, id.as_str()).await
    }

    /// The lock for one thread's copies; see [`Self::thread_locks`].
    async fn thread_lock(&self, thread_id: &str) -> tokio::sync::MutexGuard<'_, ()> {
        lock_stripe(&self.thread_locks, thread_id).await
    }

    fn book(&self) -> std::sync::MutexGuard<'_, UploadBook> {
        self.uploads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn blob_path(&self, id: &AttachmentId) -> PathBuf {
        blob_path_in(&self.root, id)
    }

    fn thumbnail_path(&self, id: &AttachmentId) -> PathBuf {
        let blob_path = self.blob_path(id);
        thumbnail_beside(&blob_path)
    }

    /// Looks up the blobs and writes the per-thread copy for each, without
    /// taking a reference yet. The caller holds the thread's lock.
    ///
    /// Also returns the copies this call created, for a caller that then
    /// cannot take the references. A failure here removes them itself.
    async fn materialise(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
    ) -> Result<(Vec<Attachment>, Vec<PathBuf>), BlobError> {
        let mut created = Vec::new();
        match self.place_copies(thread_id, ids, &mut created).await {
            Ok(resolved) => Ok((resolved, created)),
            Err(error) => {
                self.discard_copies(thread_id, &created);
                Err(error)
            }
        }
    }

    /// Removes copies [`Self::materialise`] created, and the thread's folder
    /// when nothing else is in it.
    fn discard_copies(&self, thread_id: &ThreadId, created: &[PathBuf]) {
        for path in created {
            let _ = std::fs::remove_file(path);
        }
        let _ = std::fs::remove_dir(self.attachments_root.join(thread_id.as_str()));
    }

    async fn place_copies(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
        created: &mut Vec<PathBuf>,
    ) -> Result<Vec<Attachment>, BlobError> {
        let directory = self.attachments_root.join(thread_id.as_str());
        create_private_dir(&directory)?;

        let mut resolved = Vec::with_capacity(ids.len());
        for id in ids {
            let info = self.info(id).await?;
            let source = self.blob_path(id);
            if !source.is_file() {
                return Err(BlobError::NotFound(id.to_string()));
            }
            let file_name = format!("{}-{}", &id.as_str()[..8], info.name);
            let destination = directory.join(file_name);
            if !destination.exists() {
                created.push(destination.clone());
                // A copy, never a hard link: an agent that edits the file in
                // place would change the stored original under its hash, and
                // every other thread that uses it. Filesystems that can share
                // the blocks (APFS, Btrfs, XFS) do so for a copy.
                std::fs::copy(&source, &destination)?;
            }
            resolved.push(Attachment {
                id: id.clone(),
                name: info.name,
                mime: info.mime,
                size: info.size,
                local_path: destination.to_string_lossy().into_owned(),
            });
        }
        Ok(resolved)
    }

    /// Removes one thread's copy of a blob, if this store materialised it.
    fn remove_thread_copy(&self, thread_id: &str, id: &AttachmentId) {
        let prefix = format!("{}-", &id.as_str()[..8]);
        let directory = self.attachments_root.join(thread_id);
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Drops the references held under `holder`, freeing what they kept alive.
    ///
    /// Only references recorded as taken are released, so recovery after a
    /// crash can never decrement a reference an earlier message of the same
    /// thread still needs. The per-thread copy goes once nothing else in the
    /// thread references that blob.
    pub async fn release_holds(&self, holder: &str) -> Result<usize, BlobError> {
        let holds: Vec<(String, String)> =
            sqlx::query_as("SELECT blob_id, thread_id FROM blob_holds WHERE holder = ?")
                .bind(holder)
                .fetch_all(&self.pool)
                .await?;
        let mut released = 0;
        for (blob_id, thread_id) in holds {
            // Until the copy is gone too, so a send of the same file never
            // finds a copy this is about to remove.
            let _copies = self.thread_lock(&thread_id).await;
            let mut transaction = self.pool.begin().await?;
            // The delete is the claim: a concurrent release or confirm that
            // already took this hold must not decrement its reference twice.
            let claimed = sqlx::query("DELETE FROM blob_holds WHERE holder = ? AND blob_id = ?")
                .bind(holder)
                .bind(&blob_id)
                .execute(&mut *transaction)
                .await?;
            if claimed.rows_affected() == 0 {
                transaction.rollback().await?;
                continue;
            }
            sqlx::query("UPDATE blobs SET refcount = MAX(refcount - 1, 0) WHERE id = ?")
                .bind(&blob_id)
                .execute(&mut *transaction)
                .await?;
            let remaining = sqlx::query(
                "UPDATE blob_thread_refs SET refs = MAX(refs - 1, 0)
                 WHERE blob_id = ? AND thread_id = ?",
            )
            .bind(&blob_id)
            .bind(&thread_id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            let refs: i64 = if remaining == 0 {
                0
            } else {
                sqlx::query_scalar(
                    "SELECT refs FROM blob_thread_refs WHERE blob_id = ? AND thread_id = ?",
                )
                .bind(&blob_id)
                .bind(&thread_id)
                .fetch_optional(&mut *transaction)
                .await?
                .unwrap_or(0)
            };
            if refs <= 0 {
                sqlx::query("DELETE FROM blob_thread_refs WHERE blob_id = ? AND thread_id = ?")
                    .bind(&blob_id)
                    .bind(&thread_id)
                    .execute(&mut *transaction)
                    .await?;
            }
            transaction.commit().await?;
            if refs <= 0 {
                self.remove_thread_copy(&thread_id, &AttachmentId::new(blob_id));
                // Only goes when it is empty.
                let _ = std::fs::remove_dir(self.attachments_root.join(&thread_id));
            }
            released += 1;
        }
        Ok(released)
    }

    /// Takes one reference per id and records it under `holder`.
    ///
    /// One transaction takes every reference and records it, so a crash or a
    /// failure leaves either the whole hold or none of it, and a release gives
    /// back exactly what was taken. It starts with a write: a read first could
    /// not become a write once another connection had committed in between.
    async fn take_holds(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
        holder: &str,
    ) -> Result<(), BlobError> {
        let mut transaction = self.pool.begin().await?;
        for id in ids {
            let recorded = sqlx::query(
                "INSERT INTO blob_holds (holder, blob_id, thread_id) VALUES (?, ?, ?)
                 ON CONFLICT(holder, blob_id) DO NOTHING",
            )
            .bind(holder)
            .bind(id.as_str())
            .bind(thread_id.as_str())
            .execute(&mut *transaction)
            .await?;
            if recorded.rows_affected() == 0 {
                // The same file twice in one message, or a guest's retry whose
                // earlier release failed: the reference is already this
                // holder's.
                continue;
            }
            let updated = sqlx::query("UPDATE blobs SET refcount = refcount + 1 WHERE id = ?")
                .bind(id.as_str())
                .execute(&mut *transaction)
                .await?;
            if updated.rows_affected() == 0 {
                transaction.rollback().await?;
                return Err(BlobError::NotFound(id.to_string()));
            }
            sqlx::query(
                "INSERT INTO blob_thread_refs (blob_id, thread_id, refs) VALUES (?, ?, 1)
                 ON CONFLICT(blob_id, thread_id) DO UPDATE SET refs = refs + 1",
            )
            .bind(id.as_str())
            .bind(thread_id.as_str())
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Forgets `holder`'s holds without releasing them: the append committed,
    /// so the references now belong to the message they staged for.
    pub async fn confirm_holds(&self, holder: &str) -> Result<(), BlobError> {
        sqlx::query("DELETE FROM blob_holds WHERE holder = ?")
            .bind(holder)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl AttachmentResolver for BlobStore {
    async fn resolve(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
    ) -> Result<Vec<Attachment>, BlobError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let _copies = self.thread_lock(thread_id.as_str()).await;
        let (resolved, _) = self.materialise(thread_id, ids).await?;
        for id in ids {
            self.retain(thread_id, id).await?;
        }
        Ok(resolved)
    }

    async fn resolve_for(
        &self,
        thread_id: &ThreadId,
        ids: &[AttachmentId],
        holder: &str,
    ) -> Result<Vec<Attachment>, BlobError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let _copies = self.thread_lock(thread_id.as_str()).await;
        let (resolved, created) = self.materialise(thread_id, ids).await?;
        if let Err(error) = self.take_holds(thread_id, ids, holder).await {
            self.discard_copies(thread_id, &created);
            return Err(error);
        }
        Ok(resolved)
    }

    async fn confirm_hold(&self, holder: &str) -> Result<(), BlobError> {
        self.confirm_holds(holder).await
    }

    async fn release_hold(&self, holder: &str) -> Result<(), BlobError> {
        self.release_holds(holder).await.map(|_| ())
    }

    async fn release(&self, thread_id: &ThreadId, ids: &[AttachmentId]) -> Result<(), BlobError> {
        let _copies = self.thread_lock(thread_id.as_str()).await;
        let directory = self.attachments_root.join(thread_id.as_str());
        for id in ids {
            // The per-thread copy is named after the id's own prefix and the
            // blob's name; resolve it before the row can be released, and fall
            // back to the prefix when the blob itself is already gone.
            let name = self.info(id).await.ok().map(|info| info.name);
            BlobStore::release(self, thread_id, id).await?;
            let prefix: String = id.as_str().chars().take(8).collect();
            let prefix = format!("{prefix}-");
            match name {
                Some(name) => {
                    let _ = std::fs::remove_file(directory.join(format!("{prefix}{name}")));
                }
                None => {
                    if let Ok(entries) = std::fs::read_dir(&directory) {
                        for entry in entries.flatten() {
                            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                                let _ = std::fs::remove_file(entry.path());
                            }
                        }
                    }
                }
            }
        }
        // The directory only exists for this batch: a rollback leaves no empty
        // shell behind.
        let _ = std::fs::remove_dir(&directory);
        Ok(())
    }
}

/// Locks the stripe `key` falls in.
async fn lock_stripe<'a>(
    locks: &'a [tokio::sync::Mutex<()>],
    key: &str,
) -> tokio::sync::MutexGuard<'a, ()> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    let stripe = (hasher.finish() % locks.len() as u64) as usize;
    locks[stripe].lock().await
}

async fn take_thread_ref(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &ThreadId,
    id: &AttachmentId,
) -> Result<(), BlobError> {
    sqlx::query("UPDATE blobs SET refcount = refcount + 1 WHERE id = ?")
        .bind(id.as_str())
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "INSERT INTO blob_thread_refs (blob_id, thread_id, refs) VALUES (?, ?, 1)
         ON CONFLICT(blob_id, thread_id) DO UPDATE SET refs = refs + 1",
    )
    .bind(id.as_str())
    .bind(thread_id.as_str())
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn drop_thread_ref(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &ThreadId,
    id: &str,
) -> Result<(), BlobError> {
    let updated = sqlx::query(
        "UPDATE blob_thread_refs SET refs = refs - 1
         WHERE blob_id = ? AND thread_id = ? AND refs > 0",
    )
    .bind(id)
    .bind(thread_id.as_str())
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() > 0 {
        sqlx::query(
            "DELETE FROM blob_thread_refs WHERE blob_id = ? AND thread_id = ? AND refs <= 0",
        )
        .bind(id)
        .bind(thread_id.as_str())
        .execute(&mut **transaction)
        .await?;
        sqlx::query("UPDATE blobs SET refcount = refcount - 1 WHERE id = ? AND refcount > 0")
            .bind(id)
            .execute(&mut **transaction)
            .await?;
    }
    Ok(())
}

/// Starts the periodic garbage collector.
///
/// The task holds a weak reference so dropping the daemon stops it without a
/// separate shutdown channel.
pub fn spawn_gc(store: &Arc<BlobStore>, interval: Duration) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(store);
    let interval = if interval.is_zero() {
        Duration::from_secs(3600)
    } else {
        interval
    };
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let Some(store) = weak.upgrade() else {
                break;
            };
            match store.gc().await {
                Ok(0) => {}
                Ok(removed) => tracing::info!(removed, "swept unreferenced attachment blobs"),
                Err(error) => tracing::warn!(%error, "attachment GC failed"),
            }
        }
    })
}

#[derive(Clone)]
struct Snapshot {
    path: PathBuf,
    name: String,
    size: u64,
    received: u64,
    mime_hint: Option<String>,
}

fn row_to_info(row: &sqlx::sqlite::SqliteRow) -> Result<BlobInfo, BlobError> {
    let id: String = row.try_get("id")?;
    let created_at: String = row.try_get("created_at")?;
    let created_at = DateTime::parse_from_rfc3339(&created_at)
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let size: i64 = row.try_get("size")?;
    let has_thumbnail: i64 = row.try_get("has_thumbnail")?;
    Ok(BlobInfo {
        id: AttachmentId::new(id),
        name: row.try_get("name")?,
        mime: row.try_get("mime")?,
        size: size.max(0) as u64,
        created_at,
        has_thumbnail: has_thumbnail != 0,
    })
}

/// Where blob `id` lives under the store's `root`: sharded by its first two
/// hex characters.
fn blob_path_in(root: &Path, id: &AttachmentId) -> PathBuf {
    let value = id.as_str();
    let (prefix, rest) = value.split_at(2);
    root.join(prefix).join(rest)
}

fn new_upload_id() -> String {
    let uuid = ThreadId::new_uuid_v7();
    let suffix = uuid
        .as_str()
        .strip_prefix("th_")
        .unwrap_or_else(|| uuid.as_str());
    format!("up_{suffix}")
}

fn is_blake3_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Sanitizes a display name without ever treating it as a path.
///
/// Separators and Windows-reserved characters are replaced, leading dots are
/// stripped (so `.`/`..` and hidden-file tricks cannot survive), control
/// characters are dropped and the result is bounded. The returned name is safe
/// to join under a directory.
pub fn sanitize_name(raw: &str) -> Result<String, BlobError> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    if base.is_empty() {
        return Err(BlobError::InvalidName);
    }
    let mut cleaned = String::with_capacity(base.len().min(MAX_NAME_LEN));
    for character in base.chars() {
        if character.is_control() {
            continue;
        }
        let character = match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        };
        cleaned.push(character);
    }
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(BlobError::InvalidName);
    }
    Ok(truncate_name(cleaned, MAX_NAME_LEN))
}

fn truncate_name(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_owned();
    }
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .filter(|extension| extension.len() <= 16)
        .unwrap_or_default();
    let keep = max.saturating_sub(extension.len()).max(1);
    let stem: String = name.chars().take(keep).collect();
    let stem = stem.trim_end_matches(['.', ' ']);
    format!("{stem}{extension}")
}

/// How much of an upload's beginning the type sniffer sees. Signatures sit
/// in the first few hundred bytes; office files are zip archives whose
/// telling entry names come a little later, so this leaves room.
const SNIFF_BYTES: u64 = 256 * 1024;

/// How many bytes a range of a `size`-byte blob holds: `length`, or fewer when
/// the blob ends first. `None` when `offset` is past the end.
fn range_len(size: u64, offset: u64, length: Option<u64>) -> Option<u64> {
    let available = size.checked_sub(offset)?;
    Some(length.map_or(available, |length| length.min(available)))
}

/// The bytes one `GetBlob` asked for, not read yet. It holds no file open, so
/// many downloads can wait for their turn.
#[derive(Debug)]
pub struct BlobSource {
    path: PathBuf,
    /// Size of the whole file when the reply was put together.
    whole: u64,
    offset: u64,
    size: u64,
}

impl BlobSource {
    /// Opens the file at the first asked-for byte. A file of another size than
    /// the reply was made from is an error. A replacement thumbnail can have
    /// a different length even though the original is immutable.
    pub fn open(&self) -> std::io::Result<BlobReader> {
        let mut file = std::fs::File::open(&self.path)?;
        if file.metadata()?.len() != self.whole {
            return Err(std::io::Error::other("the blob changed size"));
        }
        file.seek(SeekFrom::Start(self.offset))?;
        Ok(BlobReader {
            reader: file,
            left: self.size,
        })
    }
}

/// Reads a [`BlobSource`] in pieces, and nothing past its end.
#[derive(Debug)]
pub struct BlobReader<R = std::fs::File> {
    reader: R,
    left: u64,
}

impl<R: Read> BlobReader<R> {
    /// The next piece, at most `len` bytes; empty once everything was read. A
    /// file that ends before the promised size is an error.
    pub fn next_chunk(&mut self, len: usize) -> std::io::Result<Vec<u8>> {
        let want = self.left.min(len as u64);
        let mut bytes = Vec::with_capacity(want as usize);
        (&mut self.reader).take(want).read_to_end(&mut bytes)?;
        if (bytes.len() as u64) < want {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= want;
        Ok(bytes)
    }
}

/// The BLAKE3 hash of everything `reader` holds, and its first `head` bytes,
/// read in pieces.
fn hash_with_head<R: Read>(reader: R, head: u64) -> std::io::Result<(String, Vec<u8>)> {
    let mut hasher = blake3::Hasher::new();
    let mut reader = std::io::BufReader::new(reader);
    let mut start = Vec::new();
    (&mut reader).take(head).read_to_end(&mut start)?;
    hasher.update(&start);
    hasher.update_reader(reader)?;
    Ok((hasher.finalize().to_hex().to_string(), start))
}

/// Checks a finished upload against its declared hash, returning the blob's
/// id, type and length. Runs on the blocking pool and reads the file in
/// pieces.
fn verify_upload(
    snapshot: &Snapshot,
    declared_blake3: &str,
) -> Result<(AttachmentId, String, u64), BlobError> {
    let source = std::fs::File::open(&snapshot.path)?;
    let length = source.metadata()?.len();
    let (digest, head) = hash_with_head(source, SNIFF_BYTES)?;
    if digest != declared_blake3 {
        return Err(BlobError::HashMismatch);
    }
    let id = AttachmentId::new(digest);
    let mime = sniff_mime(&head, snapshot.mime_hint.as_deref(), &snapshot.name)?;
    Ok((id, mime, length))
}

/// Puts a verified upload's bytes in the store, unless an intact copy is
/// already there. The caller holds the blob's lock.
///
/// Runs on the blocking pool. The pending file stays until the commit is
/// recorded, so a commit that fails after this can be retried; the copy is
/// written in `pending/`, flushed to disk and moved into place, and the move
/// is flushed too (ADR-223), so a blob file is never half written. A blob
/// file of the wrong length (left by a crash before that rule) counts as
/// missing and is replaced, so later uploads of the same bytes repair it
/// instead of reusing it.
fn place_upload(
    root: &Path,
    id: &AttachmentId,
    source: &Path,
    length: u64,
) -> Result<(), BlobError> {
    let blob_path = blob_path_in(root, id);
    let intact = std::fs::metadata(&blob_path).is_ok_and(|meta| meta.len() == length);
    if !intact {
        let parent = blob_path
            .parent()
            .ok_or_else(|| std::io::Error::other("a blob path has no folder"))?;
        create_private_dir(parent)?;
        // Staged in `pending/` (same disk), whose sweep removes what a crash
        // leaves behind.
        let staged = root
            .join("pending")
            .join(format!("{}.place.part", new_upload_id()));
        let placed = std::fs::copy(source, &staged)
            // Opened to write: Windows refuses to sync a read-only handle.
            .and_then(|_| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&staged)?
                    .sync_all()
            })
            .and_then(|()| std::fs::rename(&staged, &blob_path));
        if let Err(error) = placed {
            let _ = std::fs::remove_file(&staged);
            return Err(error.into());
        }
        sync_dir(parent)?;
    }
    Ok(())
}

fn new_lock_stripes() -> Box<[tokio::sync::Mutex<()>]> {
    (0..BLOB_LOCK_STRIPES)
        .map(|_| tokio::sync::Mutex::new(()))
        .collect()
}

/// Makes a folder's own entries durable (a rename into it).
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Makes a folder's own entries durable where the platform supports it.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

fn sniff_mime(bytes: &[u8], hint: Option<&str>, name: &str) -> Result<String, BlobError> {
    let hinted = hint.unwrap_or_default().trim().to_ascii_lowercase();
    let by_extension = image_mime_from_name(name);
    let declared_image = hinted.starts_with("image/") || by_extension.is_some();
    let detected = infer::get(bytes).map(|kind| kind.mime_type().to_owned());

    // `infer` knows no SVG (an XML prolog reads as `text/xml`). A client only
    // ever draws one through `<img>`, where its scripts never run (ADR-128).
    let named_svg = Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
    if (hinted == "image/svg+xml" || named_svg) && crate::message_images::looks_like_svg(bytes) {
        return Ok("image/svg+xml".to_owned());
    }
    if declared_image {
        return match detected {
            Some(mime) if mime.starts_with("image/") => Ok(mime),
            _ => Err(BlobError::InvalidImage),
        };
    }
    Ok(detected
        .filter(|mime| !mime.is_empty())
        .or_else(|| (!hinted.is_empty()).then_some(hinted))
        .unwrap_or_else(|| "application/octet-stream".to_owned()))
}

fn image_mime_from_name(name: &str) -> Option<&'static str> {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Thumbnails decoded at once on this machine, whichever connection or guest
/// asked: a burst of large images takes turns instead of all decoding at once,
/// and holds at most this many times what [`image_decode`] allows one.
static THUMBNAIL_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Writes the 256 px thumbnail beside a stored image, on the blocking pool,
/// and returns whether it did. An image over the size limits, or one the
/// decoder can't read, gets none; the blob itself is unaffected.
async fn make_thumbnail(blob_path: PathBuf) -> bool {
    let Ok(_permit) = THUMBNAIL_PERMITS.acquire().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || write_thumbnail(&blob_path))
        .await
        .unwrap_or(false)
}

fn write_thumbnail(blob_path: &Path) -> bool {
    let Some(image) = image_decode::decode(blob_path) else {
        return false;
    };
    let mut thumbnail = image.pixels.thumbnail(256, 256);
    thumbnail.apply_orientation(image.orientation);
    let path = thumbnail_beside(blob_path);
    // Regeneration can race a download. Keep the previous image readable
    // until the entire replacement is ready, including for same-size PNGs.
    let Some(dir) = path.parent() else {
        return false;
    };
    let Ok(mut temp) = tempfile::NamedTempFile::new_in(dir) else {
        return false;
    };
    if thumbnail
        .write_to(temp.as_file_mut(), image::ImageFormat::Png)
        .is_err()
    {
        return false;
    }
    temp.persist(path).is_ok()
}

fn thumbnail_beside(blob_path: &Path) -> PathBuf {
    blob_path.with_file_name(format!(
        "{}.thumb.png",
        blob_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("blob")
    ))
}

fn create_private_dir(path: &Path) -> Result<(), BlobError> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(
            dir.path().join("blobs"),
            dir.path().join("attachments"),
            1024,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        for (name, value) in rein_core::WAL_STORE_PRAGMAS {
            let found = rein_core::read_pragma(&store.pool, name).await.unwrap();
            assert_eq!(
                found, value,
                "{name}: WAL, NORMAL, full checkpoint syncs, a capped log"
            );
        }
    }

    #[test]
    fn names_cannot_escape_their_directory() {
        assert_eq!(sanitize_name("../../etc/passwd").unwrap(), "passwd");
        assert_eq!(
            sanitize_name("C:\\Users\\a\\report.csv").unwrap(),
            "report.csv"
        );
        assert_eq!(
            sanitize_name("..").unwrap_err().to_string(),
            "the attachment name is not usable"
        );
        assert_eq!(
            sanitize_name("  ").unwrap_err().to_string(),
            "the attachment name is not usable"
        );
        assert_eq!(sanitize_name("a\u{0}b.txt").unwrap(), "ab.txt");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let name = format!("{}.png", "x".repeat(300));
        let sanitized = sanitize_name(&name).unwrap();
        assert!(sanitized.len() <= MAX_NAME_LEN);
        assert!(sanitized.ends_with(".png"));
    }

    #[test]
    fn image_claims_are_checked_against_the_bytes() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        assert_eq!(
            sniff_mime(&png, Some("image/png"), "x.png").unwrap(),
            "image/png"
        );
        assert!(matches!(
            sniff_mime(b"not an image", Some("image/png"), "x.png"),
            Err(BlobError::InvalidImage)
        ));
        assert!(matches!(
            sniff_mime(b"not an image", None, "x.png"),
            Err(BlobError::InvalidImage)
        ));
    }

    #[test]
    fn an_svg_is_known_by_its_markup() {
        let plain: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        let prolog: &[u8] = b"<?xml version=\"1.0\"?>\n<!-- logo -->\n<svg></svg>";
        for bytes in [plain, prolog] {
            for hint in [Some("image/svg+xml"), None] {
                assert_eq!(
                    sniff_mime(bytes, hint, "logo.svg").unwrap(),
                    "image/svg+xml"
                );
            }
        }
        assert!(matches!(
            sniff_mime(b"not markup", Some("image/svg+xml"), "logo.svg"),
            Err(BlobError::InvalidImage)
        ));
        // Another name does not get to be an image by holding one's markup.
        assert!(matches!(
            sniff_mime(plain, Some("image/png"), "x.png"),
            Err(BlobError::InvalidImage)
        ));
    }

    /// A reader that counts the bytes it hands out.
    struct Counting<R> {
        inner: R,
        read: u64,
    }

    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let count = self.inner.read(buf)?;
            self.read += count as u64;
            Ok(count)
        }
    }

    #[test]
    fn a_range_stops_at_the_end_of_the_blob() {
        assert_eq!(range_len(100, 0, None), Some(100));
        assert_eq!(range_len(100, 40, None), Some(60));
        assert_eq!(range_len(100, 40, Some(16)), Some(16));
        assert_eq!(range_len(100, 97, Some(100)), Some(3));
        assert_eq!(range_len(100, 40, Some(0)), Some(0));
        assert_eq!(range_len(100, 100, None), Some(0));
        assert_eq!(range_len(100, 101, None), None);
    }

    #[test]
    fn a_blob_that_changed_size_since_its_reply_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.thumb.png");
        std::fs::write(&path, b"half").unwrap();
        let source = BlobSource {
            path: path.clone(),
            whole: 4,
            offset: 1,
            size: 3,
        };
        assert_eq!(source.open().unwrap().next_chunk(64).unwrap(), b"alf");
        std::fs::write(&path, b"half and the rest").unwrap();
        assert!(
            source.open().is_err(),
            "a part is never passed off as whole"
        );
    }

    #[test]
    fn a_blob_is_read_in_pieces_and_never_past_its_range() {
        let blob: Vec<u8> = (0..1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        let mut reader = BlobReader {
            reader: Counting {
                inner: blob.as_slice(),
                read: 0,
            },
            left: 100_000,
        };
        let first = reader.next_chunk(64 * 1024).unwrap();
        assert_eq!(first, blob[..64 * 1024]);
        assert_eq!(reader.reader.read, 64 * 1024, "one piece at a time");
        let rest = reader.next_chunk(64 * 1024).unwrap();
        assert_eq!(rest, blob[64 * 1024..100_000]);
        assert_eq!(reader.reader.read, 100_000);
        assert!(reader.next_chunk(64 * 1024).unwrap().is_empty());

        let mut cut = BlobReader {
            reader: &blob[..10],
            left: 11,
        };
        assert_eq!(
            cut.next_chunk(64).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof,
            "a file shorter than promised is never passed off as whole"
        );
    }

    #[test]
    fn an_upload_is_hashed_in_pieces_and_only_its_head_is_kept() {
        let bytes: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i * 7) as u8).collect();
        let (digest, head) = hash_with_head(bytes.as_slice(), SNIFF_BYTES).unwrap();
        assert_eq!(digest, blake3::hash(&bytes).to_hex().to_string());
        assert_eq!(head, bytes[..SNIFF_BYTES as usize]);

        let small = b"tiny";
        let (digest, head) = hash_with_head(small.as_slice(), SNIFF_BYTES).unwrap();
        assert_eq!(digest, blake3::hash(small).to_hex().to_string());
        assert_eq!(head, small);
    }

    #[tokio::test]
    async fn a_committed_upload_serves_ranges_and_leaves_no_staging_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(
            dir.path().join("blobs"),
            dir.path().join("attachments"),
            8 << 20,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let bytes: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
        let upload = store
            .begin_upload(UploadOwner::Local, "data.bin", bytes.len() as u64, None)
            .unwrap();
        for (seq, chunk) in bytes.chunks(UPLOAD_CHUNK_SIZE as usize).enumerate() {
            store
                .append_chunk(UploadOwner::Local, upload.stream_id, seq as u64, chunk)
                .unwrap();
        }
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let info = store
            .commit_upload(UploadOwner::Local, &upload.upload_id, &digest)
            .await
            .unwrap();
        assert_eq!(info.size, bytes.len() as u64);
        assert_eq!(std::fs::read(store.blob_path(&info.id)).unwrap(), bytes);
        let pending: Vec<_> = std::fs::read_dir(dir.path().join("blobs").join("pending"))
            .unwrap()
            .collect();
        assert!(
            pending.is_empty(),
            "the upload and its staged copy are gone"
        );

        let range = BlobRange {
            offset: 500_000,
            length: Some(10),
        };
        let (download, slice) = store.download(&info.id, Some(range), false).await.unwrap();
        assert_eq!(slice, bytes[500_000..500_010]);
        assert_eq!(download.size, 10);
        assert_eq!(download.offset, 500_000);
        let past = BlobRange {
            offset: bytes.len() as u64 + 1,
            length: Some(1),
        };
        assert!(matches!(
            store.download(&info.id, Some(past), false).await,
            Err(BlobError::NotFound(_))
        ));

        let wrong = store
            .begin_upload(UploadOwner::Local, "other.bin", 3, None)
            .unwrap();
        store
            .append_chunk(UploadOwner::Local, wrong.stream_id, 0, b"xyz")
            .unwrap();
        assert!(matches!(
            store
                .commit_upload(UploadOwner::Local, &wrong.upload_id, &digest)
                .await,
            Err(BlobError::HashMismatch)
        ));
    }

    #[tokio::test]
    async fn a_blob_file_of_the_wrong_length_is_replaced_on_the_next_upload() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(
            dir.path().join("blobs"),
            dir.path().join("attachments"),
            8 << 20,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 241) as u8).collect();
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let upload_once = |name: &'static str| {
            let upload = store
                .begin_upload(UploadOwner::Local, name, bytes.len() as u64, None)
                .unwrap();
            for (seq, chunk) in bytes.chunks(UPLOAD_CHUNK_SIZE as usize).enumerate() {
                store
                    .append_chunk(UploadOwner::Local, upload.stream_id, seq as u64, chunk)
                    .unwrap();
            }
            upload.upload_id
        };

        let first = upload_once("a.bin");
        let info = store
            .commit_upload(UploadOwner::Local, &first, &digest)
            .await
            .unwrap();
        // What a power cut before the flush rule could leave: a short file at
        // the content's own path.
        std::fs::write(store.blob_path(&info.id), &bytes[..1000]).unwrap();

        let second = upload_once("b.bin");
        let again = store
            .commit_upload(UploadOwner::Local, &second, &digest)
            .await
            .unwrap();
        assert_eq!(again.id, info.id);
        assert_eq!(
            std::fs::read(store.blob_path(&info.id)).unwrap(),
            bytes,
            "the damaged copy was replaced, not reused"
        );
    }

    #[test]
    fn plain_text_falls_back_to_the_hint() {
        assert_eq!(
            sniff_mime(b"hello", Some("text/plain"), "notes.txt").unwrap(),
            "text/plain"
        );
        assert_eq!(
            sniff_mime(b"hello", None, "notes").unwrap(),
            "application/octet-stream"
        );
    }

    /// Commits a blob row and its file directly, as an upload would.
    async fn committed(store: &BlobStore, id: &AttachmentId) -> PathBuf {
        sqlx::query(
            "INSERT INTO blobs (id, name, mime, size, created_at, refcount) \
             VALUES (?, 'r.webm', 'audio/webm', 3, ?, 0)",
        )
        .bind(id.as_str())
        .bind(Utc::now().to_rfc3339())
        .execute(&store.pool)
        .await
        .unwrap();
        let path = store.blob_path(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"abc").unwrap();
        path
    }

    #[tokio::test]
    async fn the_sweep_forgets_committed_uploads_past_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(
            dir.path().join("blobs"),
            dir.path().join("attachments"),
            1 << 20,
            Duration::ZERO,
        )
        .await
        .unwrap();
        let bytes = b"shot";
        let upload = store
            .begin_upload(UploadOwner::Local, "shot.txt", bytes.len() as u64, None)
            .unwrap();
        store
            .append_chunk(UploadOwner::Local, upload.stream_id, 0, bytes)
            .unwrap();
        store
            .commit_upload(
                UploadOwner::Local,
                &upload.upload_id,
                blake3::hash(bytes).to_hex().as_str(),
            )
            .await
            .unwrap();
        assert_eq!(
            store.book().by_id.len(),
            1,
            "a retried commit still answers"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        store.gc().await.unwrap();
        let book = store.book();
        assert!(book.by_id.is_empty(), "the committed session is gone");
        assert!(book.by_stream.is_empty());
    }

    #[tokio::test]
    async fn discard_if_unused_keeps_a_blob_that_a_thread_or_a_send_still_uses() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(
            dir.path().join("blobs"),
            dir.path().join("attachments"),
            1 << 20,
            Duration::ZERO,
        )
        .await
        .unwrap();
        let thread = ThreadId::new("th_discard");

        // A message in a thread references it: kept until released.
        let retained = AttachmentId::new("ab".to_owned() + &"1".repeat(62));
        let path = committed(&store, &retained).await;
        store.retain(&thread, &retained).await.unwrap();
        assert!(!store.discard_if_unused(&retained).await.unwrap());
        assert!(path.exists());
        store.release(&thread, &retained).await.unwrap();
        assert!(store.discard_if_unused(&retained).await.unwrap());
        assert!(!path.exists());

        // A send holds it before its append confirms: kept while held.
        let held = AttachmentId::new("cd".to_owned() + &"2".repeat(62));
        let path = committed(&store, &held).await;
        sqlx::query("INSERT INTO blob_holds (holder, blob_id, thread_id) VALUES ('send-1', ?, ?)")
            .bind(held.as_str())
            .bind(thread.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(!store.discard_if_unused(&held).await.unwrap());
        assert!(path.exists());
        sqlx::query("DELETE FROM blob_holds WHERE holder = 'send-1'")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.discard_if_unused(&held).await.unwrap());
        assert!(!path.exists());

        // A positive refcount alone keeps it too.
        let counted = AttachmentId::new("ef".to_owned() + &"3".repeat(62));
        let path = committed(&store, &counted).await;
        sqlx::query("UPDATE blobs SET refcount = 1 WHERE id = ?")
            .bind(counted.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(!store.discard_if_unused(&counted).await.unwrap());
        assert!(path.exists());
    }

    /// The files in a thread's attachment folder; none when it has no folder.
    fn copies(dir: &Path, thread: &ThreadId) -> usize {
        std::fs::read_dir(dir.join("attachments").join(thread.as_str()))
            .map_or(0, |entries| entries.count())
    }

    async fn hold_rows(store: &BlobStore) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM blob_holds")
            .fetch_one(&store.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_released_hold_leaves_the_same_file_to_the_other_messages_using_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        let thread = ThreadId::new("th_holds");
        let id = upload(&store, "notes.txt", b"shared notes").await.id;
        // The same file twice in one message is one reference.
        let ids = [id.clone(), id.clone()];

        // Alone in the thread, a refused send takes everything with it.
        let refused = new_send_holder();
        store.resolve_for(&thread, &ids, &refused).await.unwrap();
        assert_eq!(store.refcount(&id).await.unwrap(), 1);
        assert_eq!(copies(dir.path(), &thread), 1);
        store.release_holds(&refused).await.unwrap();
        assert_eq!(store.refcount(&id).await.unwrap(), 0);
        assert!(!dir.path().join("attachments/th_holds").exists());

        // Next to an accepted message, it takes only its own reference, and
        // a second release takes nothing.
        let accepted = new_send_holder();
        let refused = new_send_holder();
        let kept = store.resolve_for(&thread, &ids, &accepted).await.unwrap();
        store.resolve_for(&thread, &ids, &refused).await.unwrap();
        store.confirm_holds(&accepted).await.unwrap();
        store.release_holds(&refused).await.unwrap();
        store.release_holds(&refused).await.unwrap();
        store.release_holds(&accepted).await.unwrap();
        assert_eq!(store.refcount(&id).await.unwrap(), 1);
        assert!(Path::new(&kept[0].local_path).is_file());
        assert_eq!(hold_rows(&store).await, 0);
    }

    #[tokio::test]
    async fn a_failed_resolve_takes_no_reference_and_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        let thread = ThreadId::new("th_partial");
        let good = upload(&store, "notes.txt", b"here").await.id;
        let missing = AttachmentId::new("ab".to_owned() + &"5".repeat(62));

        let failed = store
            .resolve_for(&thread, &[good.clone(), missing], &new_send_holder())
            .await;
        assert!(matches!(failed, Err(BlobError::NotFound(_))));
        assert_eq!(store.refcount(&good).await.unwrap(), 0);
        assert_eq!(copies(dir.path(), &thread), 0);
        assert_eq!(hold_rows(&store).await, 0);
    }

    /// An agent may edit the file it was given in place. The stored original is
    /// other threads' too, so theirs must stay as it was sent.
    #[tokio::test]
    async fn an_agent_editing_its_copy_leaves_the_original_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        let id = upload(&store, "table.csv", b"a,b\n1,2\n").await.id;
        let mut paths = Vec::new();
        for thread in ["th_one", "th_two"] {
            let copy = store
                .resolve_for(
                    &ThreadId::new(thread),
                    std::slice::from_ref(&id),
                    &new_send_holder(),
                )
                .await
                .unwrap();
            paths.push(copy[0].local_path.clone());
        }
        // Truncated and written again, as an editor or a script does.
        std::fs::write(&paths[0], b"gone").unwrap();
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"a,b\n1,2\n");
        assert_eq!(std::fs::read(store.blob_path(&id)).unwrap(), b"a,b\n1,2\n");
    }

    #[tokio::test]
    async fn a_restart_keeps_the_files_of_a_send_it_cannot_judge() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        let thread = ThreadId::new("th_restart");
        let id = upload(&store, "notes.txt", b"maybe sent").await.id;
        let ids = [id.clone()];
        store
            .resolve_for(&thread, &ids, &new_send_holder())
            .await
            .unwrap();
        store
            .resolve_for(&thread, &ids, "item_guest_1")
            .await
            .unwrap();
        drop(store);

        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        assert_eq!(hold_rows(&store).await, 1, "the guest's hold is its own");
        assert_eq!(store.refcount(&id).await.unwrap(), 2);
        store.release_holds("item_guest_1").await.unwrap();
        assert_eq!(store.refcount(&id).await.unwrap(), 1);
        assert_eq!(copies(dir.path(), &thread), 1);
    }

    /// Uploads `bytes` as `name` and commits it.
    async fn upload(store: &BlobStore, name: &str, bytes: &[u8]) -> BlobInfo {
        let upload = store
            .begin_upload(UploadOwner::Local, name, bytes.len() as u64, None)
            .unwrap();
        for (seq, chunk) in bytes.chunks(UPLOAD_CHUNK_SIZE as usize).enumerate() {
            store
                .append_chunk(UploadOwner::Local, upload.stream_id, seq as u64, chunk)
                .unwrap();
        }
        store
            .commit_upload(
                UploadOwner::Local,
                &upload.upload_id,
                blake3::hash(bytes).to_hex().as_str(),
            )
            .await
            .unwrap()
    }

    async fn store_with_grace(dir: &Path, grace: Duration) -> BlobStore {
        BlobStore::open(dir.join("blobs"), dir.join("attachments"), 8 << 20, grace)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn re_uploading_old_bytes_gives_the_blob_a_fresh_grace_window() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(24 * 3600)).await;
        let bytes = b"a file attached two days ago, in a thread since deleted";
        let first = upload(&store, "notes.txt", bytes).await;
        // Two days old and unreferenced: what the sweep would take.
        let old = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        sqlx::query("UPDATE blobs SET created_at = ? WHERE id = ?")
            .bind(&old)
            .bind(first.id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();

        // The person attaches the same file again today.
        let again = upload(&store, "notes.txt", bytes).await;
        assert_eq!(again.id, first.id);
        assert_eq!(store.gc().await.unwrap(), 0, "a fresh commit is not swept");
        assert!(store.blob_path(&again.id).is_file());
        store.info(&again.id).await.unwrap();
    }

    #[tokio::test]
    async fn the_sweep_keeps_a_blob_a_message_takes_after_it_was_listed() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::ZERO).await;
        let thread = ThreadId::new("th_race");
        let id = AttachmentId::new("ab".to_owned() + &"4".repeat(62));
        let path = committed(&store, &id).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let cutoff = Utc::now().to_rfc3339();

        let candidates = store.gc_candidates(&cutoff).await.unwrap();
        assert_eq!(candidates, vec![id.clone()]);
        // A message attaches it between the listing and the delete.
        store.retain(&thread, &id).await.unwrap();
        assert!(!store.sweep_blob(&id, &cutoff).await.unwrap());
        assert!(path.is_file(), "the file stays with its row");
        assert_eq!(store.refcount(&id).await.unwrap(), 1);

        // A send's hold keeps it the same way.
        store.release(&thread, &id).await.unwrap();
        sqlx::query("INSERT INTO blob_holds (holder, blob_id, thread_id) VALUES ('send-1', ?, ?)")
            .bind(id.as_str())
            .bind(thread.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(!store.sweep_blob(&id, &cutoff).await.unwrap());
        assert!(path.is_file());

        sqlx::query("DELETE FROM blob_holds")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.sweep_blob(&id, &cutoff).await.unwrap());
        assert!(!path.exists());
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn regenerating_a_thumbnail_leaves_an_open_reader_on_the_original_image() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("blob");
        let path = thumbnail_beside(&original);
        let previous = png(32, 32);
        std::fs::write(&path, &previous).unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();
        std::fs::write(&original, png(300, 200)).unwrap();
        let replaced = write_thumbnail(&original);
        let mut held = Vec::new();
        reader.read_to_end(&mut held).unwrap();
        assert_eq!(held, previous);
        drop(reader);
        if cfg!(windows) && !replaced {
            // Windows can refuse replacement while another handle is open.
            assert_eq!(std::fs::read(&path).unwrap(), previous);
            assert!(write_thumbnail(&original));
        } else {
            assert!(replaced);
        }
        assert_ne!(std::fs::read(path).unwrap(), previous);
    }

    #[tokio::test]
    async fn an_image_over_the_size_limits_gets_no_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;

        let small = upload(&store, "small.png", &png(300, 200)).await;
        assert!(small.has_thumbnail);
        assert!(store.thumbnail_path(&small.id).is_file());

        // A few kilobytes on disk, but wider than any thumbnail is made from:
        // refused from the header, before its pixels are decoded.
        let wide = upload(&store, "wide.png", &png(image_decode::MAX_SIDE + 1, 1)).await;
        assert_eq!(wide.mime, "image/png");
        assert!(!wide.has_thumbnail);
        assert!(!store.thumbnail_path(&wide.id).exists());
        assert!(
            store.blob_path(&wide.id).is_file(),
            "the image itself is kept"
        );
    }

    /// Makes a committed blob two days old, as the sweep would find it.
    async fn age_two_days(store: &BlobStore, id: &AttachmentId) {
        let old = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        sqlx::query("UPDATE blobs SET created_at = ? WHERE id = ?")
            .bind(&old)
            .bind(id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
    }

    /// Runs the sweep while `writer` waits for a thumbnail with every
    /// thumbnail place taken, then lets the thumbnail go on. Returns what the
    /// writer returned and how many blobs the sweep removed.
    async fn sweep_while_waiting_for_a_thumbnail<T>(
        store: &BlobStore,
        writer: impl std::future::Future<Output = T>,
    ) -> (T, usize) {
        let held = THUMBNAIL_PERMITS.acquire_many(2).await.unwrap();
        let sweep = async {
            // The writer has placed its bytes and is waiting for a thumbnail.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let gc = store.gc();
            tokio::pin!(gc);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut gc)
                    .await
                    .is_err(),
                "the sweep waits for the blob's writer"
            );
            drop(held);
            gc.await.unwrap()
        };
        tokio::join!(writer, sweep)
    }

    #[tokio::test]
    async fn a_sweep_during_a_re_upload_leaves_a_blob_that_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(24 * 3600)).await;
        let bytes = png(64, 48);
        let first = upload(&store, "photo.png", &bytes).await;
        age_two_days(&store, &first.id).await;

        let (again, removed) =
            sweep_while_waiting_for_a_thumbnail(&store, upload(&store, "photo.png", &bytes)).await;
        assert_eq!(again.id, first.id);
        assert_eq!(removed, 0, "the re-upload refreshed the blob first");
        let (download, body) = store.download(&again.id, None, false).await.unwrap();
        assert_eq!(download.size, bytes.len() as u64);
        assert_eq!(body, bytes);
        assert!(again.has_thumbnail);
        store.download(&again.id, None, true).await.unwrap();
    }

    #[tokio::test]
    async fn a_sweep_during_an_image_adoption_leaves_a_blob_that_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(24 * 3600)).await;
        let bytes = png(40, 30);
        let first = upload(&store, "shown.png", &bytes).await;
        age_two_days(&store, &first.id).await;

        let thread = ThreadId::new("th_adopt_race");
        let adopt = store.adopt_message_image(
            &thread,
            "/work/shown.png",
            "shown.png",
            "image/png",
            bytes.clone(),
            1,
        );
        let (adopted, removed) = sweep_while_waiting_for_a_thumbnail(&store, adopt).await;
        let adopted = adopted.unwrap();
        assert_eq!(adopted.id, first.id);
        assert_eq!(removed, 0);
        let (_, body) = store.download(&adopted.id, None, false).await.unwrap();
        assert_eq!(body, bytes);
        assert_eq!(store.refcount(&adopted.id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_sweep_that_wins_the_race_is_followed_by_a_fresh_copy() {
        // The sweep removes the old blob first; the re-upload that comes
        // after it writes the bytes again rather than trusting the old file.
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(24 * 3600)).await;
        let bytes = b"an old file, swept just before it is attached again".to_vec();
        let first = upload(&store, "old.txt", &bytes).await;
        age_two_days(&store, &first.id).await;
        assert_eq!(store.gc().await.unwrap(), 1);
        assert!(!store.blob_path(&first.id).exists());
        let again = upload(&store, "old.txt", &bytes).await;
        let (_, body) = store.download(&again.id, None, false).await.unwrap();
        assert_eq!(body, bytes);
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        })
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
        out.into_inner()
    }

    #[tokio::test]
    async fn a_jpeg_gets_a_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_grace(dir.path(), Duration::from_secs(60)).await;
        let photo = upload(&store, "photo.jpg", &jpeg(320, 240)).await;
        assert_eq!(photo.mime, "image/jpeg");
        assert!(photo.has_thumbnail);
    }

    #[tokio::test]
    async fn blob_paths_are_sharded_by_the_first_two_hex_characters() {
        let store = BlobStore {
            root: PathBuf::from("/data/blobs"),
            attachments_root: PathBuf::from("/data/attachments"),
            max_bytes: 1,
            grace: Duration::ZERO,
            pool: SqlitePoolOptions::new()
                .connect_lazy("sqlite::memory:")
                .unwrap(),
            uploads: Mutex::new(UploadBook::default()),
            next_stream: AtomicU32::new(1),
            blob_locks: new_lock_stripes(),
            thread_locks: new_lock_stripes(),
        };
        let id = AttachmentId::new("ab".to_owned() + &"c".repeat(62));
        assert_eq!(
            store.blob_path(&id),
            PathBuf::from("/data/blobs/ab/").join("c".repeat(62))
        );
    }
}
