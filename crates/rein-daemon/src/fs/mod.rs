//! Filesystem and git service for IDE mode.
//!
//! The daemon owns all file access (ADR-001). This module is the only place
//! that touches a user's working tree, and it is deliberately paranoid:
//!
//! - a request names a **workspace root** the daemon has authorised (a thread
//!   workspace, or an explicit `REIN_WORKSPACE_ROOTS` entry), never an absolute
//!   target path;
//! - every path is relative, normalised, canonicalised and then re-checked
//!   against that root, so `..`, absolute paths and symlinks that point outside
//!   the workspace are rejected;
//! - reads have a size limit and refuse binary files with a hint instead of
//!   handing the editor mojibake;
//! - writes are optimistic: the client sends the etag it edited, and a mismatch
//!   returns the current bytes so the UI can ask instead of clobbering;
//! - deletes are reversible (a trash directory under the daemon data dir);
//! - every mutating call is appended to `audit.jsonl` with the device that
//!   asked for it.
//!
//! LSP, debuggers and extensions are explicitly out of scope (ADR-013): this is
//! "look at and lightly edit the file the agent touched".

mod branches;
mod checkpoint;
mod download;
mod find;
pub mod git;
pub mod git_diff;
mod guard;
pub(crate) mod heads;
pub mod line_count;
pub mod paths;
pub mod search;
pub mod snapshots;
pub(crate) mod startup;
pub mod text;
pub mod trash;
pub mod watcher;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use rein_protocol::{
    DiffAgainst, DiffBaseline, FileEntry, FileEntryKind, FsBranchList, FsCreateKind,
    FsDeleteResult, FsDiff, FsDiffCommitList, FsDiffFiles, FsFileContent, FsListing, FsOmitted,
    FsSearchBatch, FsTurnChanges, FsWriteConflict, FsWriteResult, ProtoError, ProtoErrorCode,
    ThreadId, TurnId,
};
use tokio::sync::mpsc;

pub use download::{Download, MAX_DOWNLOAD_BYTES};
pub use find::FoundFiles;
pub use paths::{
    FRAME_HEADROOM_BYTES, FsError, MAX_ENTRIES, MAX_INLINE_BYTES, MAX_READ_BYTES,
    MAX_RESPONSE_BYTES, MAX_WRITE_BYTES, ResolveMode, normalize_relative, relative_of,
    resolve_for_diff, resolve_inside,
};
pub use snapshots::{SnapshotEntry, SnapshotStore};
pub use watcher::{FsChange, WatcherHub};

use crate::coalesce::Coalescer;

/// Runs blocking filesystem work off the async workers.
async fn blocking<T, F>(work: F) -> Result<T, FsError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, FsError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| FsError::Io(format!("filesystem task failed: {error}")))?
}

use search::SearchOptions;

/// One authorisation rule: a canonical workspace root the daemon may serve.
#[derive(Clone, Debug)]
struct Root {
    canonical: PathBuf,
}

/// Both the authorized spelling and the open directory identify a cached
/// result. A replacement at the same path must start with an empty cache.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PickerRoot {
    path: PathBuf,
    identity: Arc<same_file::Handle>,
}

impl PickerRoot {
    fn check(&self) -> Result<(), FsError> {
        if self.path.canonicalize().ok().as_ref() != Some(&self.path)
            || &Self::open(self.path.clone())? != self
        {
            return Err(FsError::Conflict(
                "The workspace changed. Search again.".into(),
            ));
        }
        Ok(())
    }

    fn open(path: PathBuf) -> Result<Self, FsError> {
        let identity =
            Arc::new(same_file::Handle::from_path(&path).map_err(|e| FsError::Io(e.to_string()))?);
        Ok(Self { path, identity })
    }
}

static PICKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);
static WALKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Cancellation or a client deadline must not admit more blocking work
/// while the previous syscall is still in the kernel.
async fn picker_job<T: Send + 'static>(
    pool: &'static tokio::sync::Semaphore,
    work: impl FnOnce() -> Result<T, FsError> + Send + 'static,
) -> Result<T, FsError> {
    let slot = pool
        .try_acquire()
        .map_err(|_| FsError::Io("Too many searches in progress. Try again.".into()))?;
    blocking(crate::server::checked_worker(move || {
        let _slot = slot;
        check_permission()?;
        work()
    }))
    .await
}

/// The daemon's filesystem + git service.
pub struct FsService {
    data_dir: PathBuf,
    roots: RwLock<Vec<Root>>,
    watcher: WatcherHub,
    snapshots: SnapshotStore,
    trash: trash::TrashStore,
    audit_lock: Mutex<()>,
    search_seq: AtomicU64,
    heads: heads::Heads,
    pub(crate) git_changes: tokio::sync::broadcast::Sender<(u64, String)>,
    /// One `git status` per repository at a time for folder listings, shared
    /// by every listing it covers (ADR-125). Exact: a listing never gets
    /// badges from a status that began before it arrived.
    statuses: Arc<Coalescer<PathBuf, Arc<git::StatusMap>>>,
    /// The file lists names are looked up in (ADR-256).
    files: Arc<find::FileLists>,
    picker_expiry: std::sync::Once,
    /// Bounded snapshots shared by queries on one checkout.
    branch_lists: branches::Snapshots,
    /// One walk per workspace at a time for them. `None` is a walk that
    /// failed, which answers nobody after it.
    file_walks: Arc<Coalescer<PickerRoot, Option<Arc<find::FileList>>>>,
}

pub(crate) struct PendingBadges {
    entries: Vec<(String, bool)>,
    status: tokio::task::JoinHandle<Arc<git::StatusMap>>,
}

fn badge(
    map: &git::StatusMap,
    path: &str,
    directory: bool,
) -> Option<rein_protocol::GitFileStatus> {
    if directory {
        map.for_directory(path)
    } else {
        map.for_path(path)
    }
}

impl PendingBadges {
    pub(crate) async fn finish(self) -> Vec<(String, rein_protocol::GitFileStatus)> {
        let map = self.status.await.unwrap_or_default();
        self.entries
            .into_iter()
            .filter_map(|(path, dir)| badge(&map, &path, dir).map(|status| (path, status)))
            .collect()
    }
}

/// How long a folder listing waits for its git status badges. Past it the
/// listing is sent without badges; the status still finishes (within
/// [`git::STATUS_TIMEOUT`]) and serves the listings that arrived before it began.
pub const LIST_STATUS_WAIT: Duration = Duration::from_secs(3);

impl FsService {
    /// Opens the service under the daemon data directory.
    pub fn new(data_dir: impl Into<PathBuf>) -> Result<Self, FsError> {
        let data_dir = data_dir.into();
        let snapshots = SnapshotStore::new(&data_dir)?;
        let trash = trash::TrashStore::new(&data_dir)?;
        let watcher = WatcherHub::new()?;
        Ok(Self {
            data_dir,
            roots: RwLock::new(Vec::new()),
            watcher,
            snapshots,
            trash,
            audit_lock: Mutex::new(()),
            search_seq: AtomicU64::new(0),
            heads: Default::default(),
            git_changes: tokio::sync::broadcast::channel(64).0,
            statuses: Arc::new(Coalescer::new(Duration::ZERO, 64)),
            files: Arc::default(),
            picker_expiry: std::sync::Once::new(),
            branch_lists: branches::snapshots(),
            // The kept lists hold the answers; this only joins callers.
            file_walks: Arc::new(Coalescer::new(Duration::ZERO, 1)),
        })
    }

    /// Authorises one workspace root.
    ///
    /// The root is canonicalised once; later requests go through
    /// [`FsService::workspace`], which canonicalises their input and compares it
    /// against this list.
    pub fn allow_root(&self, path: impl AsRef<Path>) -> Result<PathBuf, FsError> {
        let canonical = Self::check_root(path.as_ref())?;
        self.register_root(canonical.clone());
        Ok(canonical)
    }

    /// The same for a folder that a request chose as a project: it still has to be
    /// the folder that was checked, and the request still has to be allowed.
    pub(crate) fn allow_project(&self, path: &Path) -> Result<PathBuf, FsError> {
        let canonical = Self::check_root(path)?;
        let mut roots = self
            .roots
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if crate::service::strip_verbatim_prefix(canonical.clone()) != path {
            return Err(FsError::Conflict("The project folder changed.".into()));
        }
        check_permission()?;
        Self::add_root(&mut roots, canonical.clone());
        Ok(canonical)
    }

    fn check_root(path: &Path) -> Result<PathBuf, FsError> {
        let canonical = path
            .canonicalize()
            .map_err(|error| FsError::NotFound(format!("workspace root: {error}")))?;
        if !canonical.is_dir() {
            return Err(FsError::Invalid(format!(
                "{} is not a directory",
                canonical.display()
            )));
        }
        Ok(canonical)
    }

    fn register_root(&self, canonical: PathBuf) {
        let mut roots = self
            .roots
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::add_root(&mut roots, canonical);
    }

    fn add_root(roots: &mut Vec<Root>, canonical: PathBuf) {
        if !roots.iter().any(|root| root.canonical == canonical) {
            roots.push(Root { canonical });
        }
    }

    /// Authorises every root named in `REIN_WORKSPACE_ROOTS` (`:`-separated).
    ///
    /// Empty entries are ignored. A missing directory is logged and skipped so
    /// one stale configuration value cannot stop the daemon from booting.
    pub fn allow_configured_roots(&self) {
        let Ok(value) = std::env::var("REIN_WORKSPACE_ROOTS") else {
            return;
        };
        for entry in value.split(':') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            if let Err(error) = self.allow_root(entry) {
                tracing::warn!(root = entry, %error, "ignoring unusable workspace root");
            }
        }
    }

    /// Every canonical workspace root this daemon will serve.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|root| root.canonical.clone())
            .collect()
    }

    /// Snapshot store used by the thread manager's turn recorder.
    pub fn snapshots(&self) -> std::sync::Arc<SnapshotStore> {
        // The store is cheap to clone and share; keep one instance alive for the
        // service's lifetime by leaking a reference-counted handle.
        std::sync::Arc::new(self.snapshots.clone())
    }

    /// Resolves a workspace string to a canonical, authorised root.
    pub fn workspace(&self, raw: &str) -> Result<PathBuf, FsError> {
        let canonical = Path::new(raw)
            .canonicalize()
            .map_err(|error| FsError::NotFound(format!("workspace {raw:?}: {error}")))?;
        let allowed = self
            .roots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|root| canonical == root.canonical);
        if !allowed {
            return Err(FsError::Forbidden(format!(
                "{} is not an authorised workspace root",
                canonical.display()
            )));
        }
        Ok(canonical)
    }

    // ------------------------------------------------------------------
    // Directories and files
    // ------------------------------------------------------------------

    /// Lists one directory, respecting `.gitignore` and annotating git status.
    ///
    /// Blocking: waits for the git status inline. The daemon's own requests
    /// use [`Self::list_async`].
    pub fn list(&self, workspace: &str, rel: &str) -> Result<FsListing, FsError> {
        let root = self.workspace(workspace)?;
        let statuses = git::status_map(&root);
        self.list_in(&root, rel, &statuses)
    }

    /// Start both reads together. An older client gets one answer after its
    /// usual wait. Newer clients can paint the directory before Git finishes.
    pub(crate) async fn list_async(
        self: &Arc<Self>,
        workspace: String,
        rel: String,
        later: bool,
    ) -> Result<(FsListing, Option<PendingBadges>), FsError> {
        let this = Arc::clone(self);
        let root = blocking(move || this.workspace(&workspace)).await?;
        let key = root.clone();
        let statuses = self.statuses.clone();
        let status = tokio::spawn(async move {
            statuses
                .get_within(
                    key.clone(),
                    (!later).then_some(LIST_STATUS_WAIT),
                    move || {
                        let root = key.clone();
                        async move {
                            tokio::task::spawn_blocking(
                                crate::git_actions::reads::admitted(true, move || {
                                    Arc::new(git::status_map(&root))
                                })
                                .await,
                            )
                            .await
                            .unwrap_or_default()
                        }
                    },
                )
                .await
                .unwrap_or_default()
        });
        let this = Arc::clone(self);
        let mut listing =
            blocking(move || this.list_in(&root, &rel, &git::StatusMap::default())).await?;
        if later {
            let entries = listing
                .entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.kind == FileEntryKind::Directory))
                .collect();
            Ok((listing, Some(PendingBadges { entries, status })))
        } else {
            let map = status.await.unwrap_or_default();
            for entry in &mut listing.entries {
                entry.git_status = badge(&map, &entry.path, entry.kind == FileEntryKind::Directory);
            }
            Ok((listing, None))
        }
    }

    fn list_in(
        &self,
        root: &Path,
        rel: &str,
        statuses: &git::StatusMap,
    ) -> Result<FsListing, FsError> {
        let root = root.to_path_buf();
        let dir = resolve_inside(&root, rel, ResolveMode::Existing)?;
        if !dir.is_dir() {
            return Err(FsError::Invalid(format!("{rel:?} is not a directory")));
        }
        let walker = ignore::WalkBuilder::new(&dir)
            .max_depth(Some(1))
            .hidden(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .parents(true)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build();

        let mut entries = Vec::new();
        let mut truncated = false;
        for item in walker {
            let Ok(item) = item else { continue };
            if item.depth() == 0 {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                truncated = true;
                break;
            }
            let Some(entry) = entry_for(&root, &item) else {
                continue;
            };
            entries.push(entry);
        }

        entries.sort_by(|left, right| {
            let left_dir = left.kind == FileEntryKind::Directory;
            let right_dir = right.kind == FileEntryKind::Directory;
            right_dir
                .cmp(&left_dir)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.name.cmp(&right.name))
        });

        // Directory badges aggregate the deepest status under them so a
        // collapsed folder still shows that something inside it is dirty.
        for entry in &mut entries {
            entry.git_status = badge(
                statuses,
                &entry.path,
                entry.kind == FileEntryKind::Directory,
            );
        }

        Ok(FsListing {
            workspace: root.display().to_string(),
            path: relative_of(&root, &dir),
            entries,
            truncated,
        })
    }

    /// Reads one file with size, binary and encoding detection.
    ///
    /// This is the editor's read on the plain loopback connection, which has
    /// no transport frame limit: the documented 2 MiB editor limit is the only
    /// bound.
    pub fn read(&self, workspace: &str, rel: &str) -> Result<FsFileContent, FsError> {
        self.read_with(workspace, rel, false, None, None)
    }

    /// Reads one file, optionally including the raw bytes as base64.
    ///
    /// The HTML preview asks for the bytes so it can inline a relative image
    /// or font as a `data:` URL. Text reads keep the previous shape, with
    /// `max_bytes` as an optional preview-sized cap instead of the editor's
    /// full read limit.
    ///
    /// `frame_limit` is the transport frame bound for this session, when the
    /// transport has one (the Noise link does; the plain loopback WebSocket
    /// does not). A payload whose serialized size would exceed it comes back
    /// typed instead of closing the session. A preview read (`max_bytes` set)
    /// keeps the same check even on loopback: its cap is chosen for a secure
    /// frame, and the response shape should not depend on which transport
    /// happened to answer.
    pub fn read_with(
        &self,
        workspace: &str,
        rel: &str,
        bytes_base64: bool,
        max_bytes: Option<u64>,
        frame_limit: Option<usize>,
    ) -> Result<FsFileContent, FsError> {
        let enforce_frame = frame_limit.is_some() || max_bytes.is_some();
        let frame_limit = frame_limit.unwrap_or(MAX_RESPONSE_BYTES);
        let root = self.workspace(workspace)?;
        let path = resolve_inside(&root, rel, ResolveMode::Existing)?;
        if !path.is_file() {
            return Err(FsError::Invalid(format!("{rel:?} is not a file")));
        }
        let metadata = fs::metadata(&path).map_err(|error| FsError::Io(error.to_string()))?;
        let modified_at = metadata.modified().ok().map(to_utc);
        let rel_path = relative_of(&root, &path);

        // Both payload kinds are read with a hard bound: `cap + 1` bytes is
        // enough to tell an over-limit file from a file that fits, and a file
        // that grows while it is being read can never exceed the cap. Metadata
        // is only used for the message, never to decide how much to read.
        let text_cap = max_bytes.map_or(MAX_READ_BYTES, |requested| requested.min(MAX_READ_BYTES));
        // A cap below the editor's own limit is a preview read: its payload is
        // optional, so a file that does not fit comes back as a typed omission
        // instead of the editor's "too large" shape.
        let preview_read = text_cap < MAX_READ_BYTES;
        let cap = if bytes_base64 {
            MAX_INLINE_BYTES
        } else {
            text_cap
        };
        let (bytes, opened) = read_bounded(&path, cap)?;
        if self.workspace(workspace)? != root
            || resolve_inside(&root, rel, ResolveMode::Existing)? != path
            || same_file::Handle::from_path(&path).ok().as_ref() != Some(&opened)
        {
            return Err(FsError::Conflict(
                "The file changed while it was being read. Open it again.".into(),
            ));
        }
        // The size the response reports is the number of bytes the read
        // actually delivered, not the metadata sampled before it: a file that
        // shrank in between must not be described by its stale size.
        let delivered_size = bytes.len() as u64;
        // `read_bounded` always stops at `cap + 1`, so an omitted payload can
        // only promise "at least this many bytes".

        if bytes_base64 && delivered_size > cap {
            return Ok(FsFileContent {
                path: rel_path,
                content: None,
                etag: None,
                encoding: "unknown".into(),
                size_bytes: delivered_size,
                binary: false,
                truncated: false,
                bytes_base64: None,
                bytes_omitted: Some(FsOmitted::TooLarge),
                content_omitted: None,
                modified_at,
                hint: Some(format!(
                    "This asset is at least {}; the preview embeds assets up to {}, so it was skipped.",
                    kibibytes(delivered_size),
                    kibibytes(MAX_INLINE_BYTES)
                )),
            });
        }

        if !bytes_base64 && delivered_size > cap {
            return Ok(FsFileContent {
                path: rel_path,
                content: None,
                etag: None,
                encoding: "unknown".into(),
                size_bytes: delivered_size,
                binary: false,
                truncated: !preview_read,
                bytes_base64: None,
                bytes_omitted: None,
                content_omitted: Some(FsOmitted::TooLarge),
                modified_at,
                hint: Some(if preview_read {
                    format!(
                        "This file is at least {}; a preview reads at most {} of text so one response fits a transport frame.",
                        kibibytes(delivered_size),
                        kibibytes(text_cap)
                    )
                } else {
                    format!(
                        "This file is at least {}; the editor refuses files over {}. Open it in a terminal instead.",
                        kibibytes(delivered_size),
                        kibibytes(MAX_READ_BYTES)
                    )
                }),
            });
        }

        let etag = text::etag(&bytes);
        let raw = bytes_base64.then(|| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        });
        let decoded = text::decode(&bytes);
        let has_text = decoded.is_some();
        let encoding = match &decoded {
            Some(text) => text.encoding.to_owned(),
            None => "binary".to_owned(),
        };
        if bytes_base64 {
            // The preview asked for the raw bytes. It does not also need the
            // decoded text, and sending both could push a text asset such as
            // an SVG past one secure-transport frame. The per-response cap
            // already keeps an ordinary asset inside one frame; the measured
            // check only runs where a frame limit exists.
            let file = FsFileContent {
                path: rel_path,
                content: None,
                etag: Some(etag),
                encoding,
                size_bytes: delivered_size,
                binary: !has_text,
                truncated: false,
                bytes_base64: raw,
                bytes_omitted: None,
                content_omitted: None,
                modified_at,
                hint: None,
            };
            return Ok(if !enforce_frame || file_fits_frame(&file, frame_limit) {
                file
            } else {
                omit_file_payload(file)
            });
        }
        match decoded {
            Some(decoded) => {
                let file = FsFileContent {
                    path: rel_path,
                    content: Some(decoded.text),
                    etag: Some(etag),
                    encoding: decoded.encoding.into(),
                    size_bytes: delivered_size,
                    binary: false,
                    truncated: false,
                    bytes_base64: None,
                    bytes_omitted: None,
                    content_omitted: None,
                    modified_at,
                    hint: None,
                };
                // JSON escaping of quotes, backslashes, newlines and control
                // characters can make the serialized response much larger than
                // the file on disk. A secure transport closes the whole
                // session on an oversized frame, so a payload that would not
                // fit comes back typed instead. Editor reads on the plain
                // loopback connection have no frame limit and keep the whole
                // 2 MiB the editor documents.
                Ok(if !enforce_frame || file_fits_frame(&file, frame_limit) {
                    file
                } else {
                    FsFileContent {
                        content: None,
                        content_omitted: Some(FsOmitted::TooLarge),
                        truncated: !preview_read,
                        hint: Some(frame_hint(file.size_bytes)),
                        ..file
                    }
                })
            }
            None => Ok(FsFileContent {
                path: rel_path,
                content: None,
                etag: Some(etag),
                encoding: "binary".into(),
                size_bytes: delivered_size,
                binary: true,
                truncated: false,
                bytes_base64: None,
                bytes_omitted: None,
                content_omitted: None,
                modified_at,
                hint: Some(
                    "This looks like a binary file. rein does not edit binaries; use a terminal or your IDE."
                        .into(),
                ),
            }),
        }
    }

    fn revert_base(
        &self,
        root: &Path,
        rel: &str,
        against: &DiffAgainst,
    ) -> Result<Option<Vec<u8>>, FsError> {
        guard::direct(root, rel)?;
        let unavailable = || {
            FsError::Conflict(
                "The pre-turn checkpoint is unavailable for this file. Check the file manually."
                    .into(),
            )
        };
        let DiffAgainst::AgentTurn { thread_id, turn_id } = against else {
            return Err(unavailable());
        };
        let entry = self
            .snapshots
            .review_entries(root, thread_id, turn_id)
            .into_iter()
            .find(|entry| entry.path == rel)
            .ok_or_else(unavailable)?;
        // Only the checkpoint can prove absence (the one fact that allows a
        // delete). Restorable bytes may also come from a pre-turn first
        // observation: the write is etag-guarded and puts back the diff's text.
        if entry.proves_absence() {
            return Ok(None);
        }
        if !entry.restorable() {
            return Err(unavailable());
        }
        let (Some(blob), Some(etag)) = (entry.blob, entry.etag) else {
            return Err(unavailable());
        };
        self.snapshots
            .read_blob(&blob)
            .filter(|bytes| text::etag(bytes) == etag)
            .map(Some)
            .ok_or_else(unavailable)
    }

    /// Writes one file when `base_etag` still matches the bytes on disk.
    ///
    /// A mismatch is not an error: the result carries a conflict payload with
    /// the current content so the client can offer keep-mine / take-theirs.
    pub fn write(
        &self,
        workspace: &str,
        rel: &str,
        content: &str,
        base_etag: Option<&str>,
        device: Option<&str>,
    ) -> Result<FsWriteResult, FsError> {
        self.write_checked(workspace, rel, content, base_etag, device, None)
    }

    /// Applies the optional Revert guards before changing a reviewed path.
    pub fn write_checked(
        &self,
        workspace: &str,
        rel: &str,
        content: &str,
        base_etag: Option<&str>,
        device: Option<&str>,
        revert: Option<&DiffAgainst>,
    ) -> Result<FsWriteResult, FsError> {
        let root = self.workspace(workspace)?;
        if content.len() > MAX_WRITE_BYTES {
            return Err(FsError::TooLarge(format!(
                "refusing to write {} bytes; the limit is {} MiB",
                content.len(),
                MAX_WRITE_BYTES / 1_048_576
            )));
        }

        let target = if revert.is_some() {
            guard::direct(&root, rel)?;
            let direct = root.join(normalize_relative(rel)?);
            let resolved = resolve_inside(&root, rel, ResolveMode::Create)?;
            if checkpoint::identity(&relative_of(&root, &direct))
                != checkpoint::identity(&relative_of(&root, &resolved))
            {
                return Err(FsError::Conflict(
                    "The path was redirected. Check its target.".into(),
                ));
            }
            direct
        } else {
            resolve_inside(&root, rel, ResolveMode::Create)?
        };
        let rel_path = relative_of(&root, &target);
        if let Some(against) = revert {
            let bytes = self
                .revert_base(&root, rel, against)?
                .ok_or_else(|| FsError::Conflict("No checkpoint file to restore.".into()))?;
            if text::decode(&bytes).is_none_or(|decoded| decoded.text != content) {
                return Err(FsError::Conflict(
                    "The requested text differs from the checkpoint.".into(),
                ));
            }
            let changed = || FsError::Conflict("The file changed. Reload and try again.".into());
            let version = base_etag
                .map(|expected| {
                    guard::FileVersion::hash(&target, expected, || {}).ok_or_else(changed)
                })
                .transpose()?;
            atomic_write(&target, &bytes, base_etag.is_none(), || {
                guard::direct(&root, rel)?;
                if version.is_some_and(|version| !version.matches(&target)) {
                    return Err(changed());
                }
                Ok(())
            })?;
            return self.written(&root, &target, rel_path, &bytes, device);
        }
        let existing = match fs::read(&target) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(FsError::Io(error.to_string())),
        };
        let current_etag = existing.as_deref().map(text::etag);
        let current_encoding = existing
            .as_deref()
            .and_then(text::decode)
            .map(|decoded| decoded.encoding.to_owned());

        if let Some(expected) = base_etag {
            let actual = current_etag.clone();
            if actual.as_deref() != Some(expected) {
                if let Some(bytes) = existing {
                    let decoded = text::decode(&bytes);
                    let _ = self.audit(device, "write-conflict", &root, &rel_path, "conflict");
                    return Ok(FsWriteResult {
                        path: rel_path,
                        etag: current_etag.unwrap_or_default(),
                        size_bytes: bytes.len() as u64,
                        modified_at: fs::metadata(&target)
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                            .map(to_utc),
                        conflict: Some(FsWriteConflict {
                            expected_etag: base_etag.map(str::to_owned),
                            current_etag: Some(text::etag(&bytes)),
                            current_content: decoded.as_ref().map(|text| text.text.clone()),
                            current_encoding: decoded
                                .map(|text| text.encoding.to_owned())
                                .unwrap_or_else(|| "binary".into()),
                        }),
                    });
                }
                // The file the edit was based on is gone (deleted or moved
                // mid-edit). Recreating it silently would resurrect a file
                // someone removed on purpose, so report a conflict with no
                // current etag; the client can retry as a create.
                let _ = self.audit(device, "write-conflict", &root, &rel_path, "deleted");
                return Ok(FsWriteResult {
                    path: rel_path,
                    etag: String::new(),
                    size_bytes: 0,
                    modified_at: None,
                    conflict: Some(FsWriteConflict {
                        expected_etag: base_etag.map(str::to_owned),
                        current_etag: None,
                        current_content: None,
                        current_encoding: "utf-8".into(),
                    }),
                });
            }
        } else if current_etag.is_some() {
            // The caller asked to create a new file and it already exists.
            let bytes = existing.unwrap_or_default();
            let decoded = text::decode(&bytes);
            let _ = self.audit(device, "write-conflict", &root, &rel_path, "conflict");
            return Ok(FsWriteResult {
                path: rel_path,
                etag: text::etag(&bytes),
                size_bytes: bytes.len() as u64,
                modified_at: None,
                conflict: Some(FsWriteConflict {
                    expected_etag: None,
                    current_etag: Some(text::etag(&bytes)),
                    current_content: decoded.as_ref().map(|text| text.text.clone()),
                    current_encoding: decoded
                        .map(|text| text.encoding.to_owned())
                        .unwrap_or_else(|| "binary".into()),
                }),
            });
        }

        let encoding = current_encoding.as_deref().unwrap_or("utf-8");
        let bytes = text::encode(content, encoding);
        atomic_write(&target, &bytes, base_etag.is_none(), || Ok(()))?;
        self.written(&root, &target, rel_path, &bytes, device)
    }

    fn written(
        &self,
        root: &Path,
        target: &Path,
        rel_path: String,
        bytes: &[u8],
        device: Option<&str>,
    ) -> Result<FsWriteResult, FsError> {
        let etag = text::etag(bytes);
        let metadata = fs::metadata(target).map_err(|error| FsError::Io(error.to_string()))?;
        let _ = self.audit(device, "write", root, &rel_path, "ok");
        Ok(FsWriteResult {
            path: rel_path,
            etag,
            size_bytes: metadata.len(),
            modified_at: metadata.modified().ok().map(to_utc),
            conflict: None,
        })
    }

    /// Creates an empty file or a directory.
    pub fn create(
        &self,
        workspace: &str,
        rel: &str,
        kind: FsCreateKind,
        device: Option<&str>,
    ) -> Result<FileEntry, FsError> {
        let root = self.workspace(workspace)?;
        let target = resolve_inside(&root, rel, ResolveMode::Create)?;
        if target.exists() {
            return Err(FsError::Conflict(format!("{rel:?} already exists")));
        }
        check_permission()?;
        match kind {
            FsCreateKind::File => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|error| FsError::Io(error.to_string()))?;
                }
                check_permission()?;
                fs::File::create_new(&target).map_err(|error| FsError::Io(error.to_string()))?;
            }
            FsCreateKind::Directory => {
                fs::create_dir_all(&target).map_err(|error| FsError::Io(error.to_string()))?;
            }
        }
        let rel_path = relative_of(&root, &target);
        let _ = self.audit(device, "create", &root, &rel_path, "ok");
        entry_at(&root, &target).ok_or_else(|| FsError::Io("created entry vanished".into()))
    }

    /// Moves a path inside the workspace.
    pub fn rename(
        &self,
        workspace: &str,
        from: &str,
        to: &str,
        device: Option<&str>,
    ) -> Result<FileEntry, FsError> {
        let root = self.workspace(workspace)?;
        let source = resolve_inside(&root, from, ResolveMode::Existing)?;
        let target = resolve_inside(&root, to, ResolveMode::Create)?;
        if target.exists() {
            return Err(FsError::Conflict(format!("{to:?} already exists")));
        }
        check_permission()?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| FsError::Io(error.to_string()))?;
        }
        check_permission()?;
        fs::rename(&source, &target).map_err(|error| FsError::Io(error.to_string()))?;
        let rel_path = relative_of(&root, &target);
        let _ = self.audit(device, "rename", &root, &rel_path, "ok");
        entry_at(&root, &target).ok_or_else(|| FsError::Io("renamed entry vanished".into()))
    }

    /// Moves a path into the daemon's trash directory.
    ///
    /// With `base_etag`, the path must still be a file holding exactly the
    /// bytes the caller saw; anything else is a `Conflict` and nothing moves.
    /// A revert uses this so it never trashes edits made after the review
    /// was shown (an earlier turn's, a later turn's or the person's own).
    pub fn delete(
        &self,
        workspace: &str,
        rel: &str,
        base_etag: Option<&str>,
        device: Option<&str>,
    ) -> Result<FsDeleteResult, FsError> {
        self.delete_checked(workspace, rel, base_etag, device, None)
    }

    /// Applies the optional Revert guards before changing a reviewed path.
    pub fn delete_checked(
        &self,
        workspace: &str,
        rel: &str,
        base_etag: Option<&str>,
        device: Option<&str>,
        revert: Option<&DiffAgainst>,
    ) -> Result<FsDeleteResult, FsError> {
        let root = self.workspace(workspace)?;
        if base_etag.is_some()
            && let Err(error) = guard::direct(&root, rel)
        {
            let _ = self.audit(device, "delete-conflict", &root, rel, "symlink");
            return Err(error);
        }
        if let Some(against) = revert
            && (base_etag.is_none() || self.revert_base(&root, rel, against)?.is_some())
        {
            return Err(FsError::Conflict(
                "This checkpoint does not authorize deletion.".into(),
            ));
        }
        let resolved = resolve_inside(&root, rel, ResolveMode::Existing)?;
        let target = if base_etag.is_some() {
            let direct = root.join(normalize_relative(rel)?);
            if checkpoint::identity(&relative_of(&root, &direct))
                != checkpoint::identity(&relative_of(&root, &resolved))
            {
                return Err(FsError::Conflict(
                    "The path was redirected. Check its target.".into(),
                ));
            }
            direct
        } else {
            resolved
        };
        if target == root {
            return Err(FsError::Forbidden(
                "cannot delete the workspace root".into(),
            ));
        }
        let version = base_etag
            .map(|expected| {
                guard::FileVersion::hash(&target, expected, || {}).ok_or_else(|| {
                    let _ = self.audit(device, "delete-conflict", &root, rel, "conflict");
                    FsError::Conflict(format!(
                        "{rel:?} changed after it was shown. Reload and try again."
                    ))
                })
            })
            .transpose()?;
        let result = self.trash.move_checked(&root, &target, version.as_ref())?;
        let _ = self.audit(device, "delete", &root, &result.path, "trashed");
        Ok(result)
    }

    /// Restores a path previously moved by [`FsService::delete`].
    pub fn restore(
        &self,
        workspace: &str,
        trash_id: &str,
        device: Option<&str>,
    ) -> Result<String, FsError> {
        let root = self.workspace(workspace)?;
        let path = self.trash.restore(&root, trash_id)?;
        let _ = self.audit(device, "restore", &root, &path, "ok");
        Ok(path)
    }

    /// Starts a streamed workspace search.
    pub fn search(
        &self,
        workspace: &str,
        query: &str,
        regex: bool,
        case_sensitive: bool,
        glob: Option<&str>,
        max_results: Option<u32>,
    ) -> Result<(String, mpsc::Receiver<FsSearchBatch>), FsError> {
        self.search_named(
            self.next_search_id(),
            workspace,
            query,
            regex,
            case_sensitive,
            glob,
            max_results,
        )
    }

    pub(crate) fn next_search_id(&self) -> String {
        let id = self.search_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("search-{id}")
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search_named(
        &self,
        search_id: String,
        workspace: &str,
        query: &str,
        regex: bool,
        case_sensitive: bool,
        glob: Option<&str>,
        max_results: Option<u32>,
    ) -> Result<(String, mpsc::Receiver<FsSearchBatch>), FsError> {
        let root = self.workspace(workspace)?;
        // Spaces around the query are part of what is looked for.
        if query.trim().is_empty() {
            return Err(FsError::Invalid("search query is empty".into()));
        }
        let options = SearchOptions {
            workspace: root,
            query: query.to_owned(),
            regex,
            case_sensitive,
            glob: glob.map(str::to_owned),
            max_results: max_results
                .map(|value| value.clamp(1, 5_000) as usize)
                .unwrap_or(1_000),
        };
        let rx = search::spawn(&search_id, options)?;
        Ok((search_id, rx))
    }

    /// The files of a workspace whose path matches `query`, best first.
    pub async fn find_files(
        self: &Arc<Self>,
        workspace: String,
        query: String,
        limit: u32,
    ) -> Result<FoundFiles, FsError> {
        self.find_page(workspace, query, limit, false)
            .await
            .map(|(found, _)| found)
    }

    // One timer per service that has served a picker, without keeping
    // the service (or any one workspace) alive while it sleeps.
    fn start_picker_expiry(self: &Arc<Self>) {
        self.picker_expiry.call_once(|| {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let Some(service) = weak.upgrade() else {
                        break;
                    };
                    let now = tokio::time::Instant::now().into_std();
                    service.files.expire(now);
                    service.file_walks.expire(now);
                    service.branch_lists.expire(now);
                }
            });
        });
    }

    async fn picker_root(self: &Arc<Self>, workspace: String) -> Result<PickerRoot, FsError> {
        self.start_picker_expiry();
        let this = self.clone();
        picker_job(&PICKERS, move || {
            PickerRoot::open(this.workspace(&workspace)?)
        })
        .await
    }

    async fn check_picker(
        self: &Arc<Self>,
        workspace: String,
        root: &PickerRoot,
    ) -> Result<(), FsError> {
        if &self.picker_root(workspace).await? != root {
            return Err(FsError::Conflict(
                "The workspace changed. Search again.".into(),
            ));
        }
        check_permission()
    }

    pub(crate) async fn find_page(
        self: &Arc<Self>,
        workspace: String,
        query: String,
        limit: u32,
        progressive: bool,
    ) -> Result<(FoundFiles, bool), FsError> {
        let root = self.picker_root(workspace.clone()).await?;
        let (list, scanning) = match self.files.get(&root) {
            Some(list) => (list, false),
            None => self.walk_files(root.clone(), progressive).await?,
        };
        check_permission()?;
        let (interest, waiting) = tokio::sync::oneshot::channel::<()>();
        let found = picker_job(&PICKERS, move || {
            Ok(list.find_while(&query, limit as usize, || !interest.is_closed()))
        })
        .await?;
        drop(waiting);
        self.check_picker(workspace, &root).await?;
        Ok((found, scanning))
    }

    /// A timed-out waiter leaves the shared walk running. Late arrivals
    /// recheck the completed list before starting another filesystem walk.
    async fn walk_files(
        self: &Arc<Self>,
        root: PickerRoot,
        progressive: bool,
    ) -> Result<(Arc<find::FileList>, bool), FsError> {
        let this = Arc::clone(self);
        let target = root.clone();
        let permission = crate::server::current_permission();
        let wait = progressive.then_some(Duration::from_millis(75));
        let result = self
            .file_walks
            .get_within(root.clone(), wait, move || {
                let this = this.clone();
                let root = target.clone();
                let permission = permission.clone();
                async move {
                    if let Some(list) = this.files.get(&root) {
                        return Some(list);
                    }
                    let deadline = std::time::Instant::now() + Duration::from_secs(60);
                    let walk = picker_job(&WALKS, move || {
                        let active = || {
                            std::time::Instant::now() < deadline
                                && permission.as_ref().is_none_or(|p| p.check().is_ok())
                        };
                        if !active() || root.check().is_err() {
                            return Ok(None);
                        }
                        Ok(this.files.walk(&root, this.watcher.subscribe(), active))
                    });
                    tokio::time::timeout_at(deadline.into(), walk)
                        .await
                        .ok()?
                        .ok()?
                }
            })
            .await;
        match result {
            Some(Some(list)) => Ok((list, false)),
            None if progressive => Ok((self.files.preview(&root), true)),
            _ => Err(FsError::Io(
                "The workspace's files could not be listed.".into(),
            )),
        }
    }

    /// Opens one file to be sent as it is, up to [`MAX_DOWNLOAD_BYTES`].
    ///
    /// The path is resolved exactly as [`Self::read`] resolves it.
    pub fn open_download(&self, workspace: &str, rel: &str) -> Result<Download, FsError> {
        let root = self.workspace(workspace)?;
        let path = resolve_inside(&root, rel, ResolveMode::Existing)?;
        if !path.is_file() {
            return Err(FsError::Invalid(format!("{rel:?} is not a file")));
        }
        Download::open(&path, MAX_DOWNLOAD_BYTES)
    }

    // ------------------------------------------------------------------
    // Git diffs and agent-turn snapshots
    // ------------------------------------------------------------------

    /// Compares one file against `HEAD`, one turn, a branch's merge base or one commit.
    pub fn diff(
        &self,
        workspace: &str,
        rel: &str,
        against: &DiffAgainst,
    ) -> Result<FsDiff, FsError> {
        let root = self.workspace(workspace)?;
        // A diff reads the file, so it crosses the same boundary as `read`:
        // canonicalise the target and refuse anything that escapes the root.
        // The target may be gone — a deletion is exactly what a diff must show
        // — so resolve the way `create` does: canonicalise the nearest existing
        // ancestor and append the missing parts. The leaf is special: a dangling
        // or escaping symlink is not followed (reading it would fail or leave
        // the workspace), so it reads as `after: None`, never as an error.
        let relative = normalize_relative(rel)?;
        let rel_path = relative_of(&root, &root.join(&relative));
        let path = resolve_for_diff(&root, rel)?;

        match against {
            DiffAgainst::Head => {
                // The working-tree side is bounded exactly like an editor read:
                // an oversized file is reported as too large instead of being
                // loaded.
                let working = working_git_side(&root, &rel_path, path.as_deref())?;
                let mut too_large = working.too_large;
                // `HEAD:./path` is relative to the workspace, which can be a
                // subdirectory of the repository; go through the repository
                // path so the blob is size-checked before it is read.
                // A rename staged with `git mv` has no blob under its new
                // name at `HEAD`; follow it, as the branch and commit reviews
                // do, so the file reads as moved rather than newly added. The
                // working tree is asked first; when the file was rewritten
                // past git's similarity threshold after the move, the index
                // still records the rename, so it is asked next.
                let earlier = match git::repository_root(&root) {
                    Some(repo) => match git_diff::head(&repo)? {
                        Some(head) => {
                            let repo_rel = git_diff::repo_path(&root, &repo, &rel_path);
                            let blob = git_diff::blob_at(&repo, &head, &repo_rel)?;
                            earlier_side(
                                &root,
                                &repo,
                                &head,
                                &[&[&head], &["--cached", &head]],
                                &repo_rel,
                                blob,
                                &mut too_large,
                            )?
                        }
                        None => EarlierSide::absent(),
                    },
                    None if !git::may_have_repo(&root) => EarlierSide::absent(),
                    None => {
                        return Err(FsError::Io(
                            "could not determine the repository root".into(),
                        ));
                    }
                };
                let before = earlier.bytes;
                let before_text = before.as_deref().and_then(text::decode);
                let binary = working.binary
                    || before
                        .as_deref()
                        .map(|bytes| text::decode(bytes).is_none())
                        .unwrap_or(false);
                Ok(FsDiff {
                    path: rel_path,
                    against: against.clone(),
                    label: "HEAD".into(),
                    before: before_text.map(|decoded| decoded.text),
                    after: working.after,
                    after_etag: working.etag,
                    binary,
                    too_large,
                    note: if too_large {
                        Some("This file is too large to diff.".into())
                    } else if earlier.baseline == DiffBaseline::Absent {
                        Some("No HEAD version: the file is new or not tracked by git.".into())
                    } else {
                        None
                    },
                    old_path: earlier.old_path,
                    baseline: Some(earlier.baseline),
                })
            }
            DiffAgainst::AgentTurn { thread_id, turn_id } => {
                let working = working_side(path.as_deref());
                let entry = self
                    .snapshots
                    .review_entries(&root, thread_id, turn_id)
                    .into_iter()
                    .find(|entry| entry.path == rel_path);
                // A missing snapshot is not an addition: the turn may have
                // found the file in any state, so the baseline is unknown.
                let (before, note, baseline) = match entry {
                    Some(entry) if entry.existed => {
                        let bytes = entry
                            .blob
                            .as_deref()
                            .and_then(|blob| self.snapshots.read_blob(blob));
                        match bytes {
                            // The checkpoint's bytes, or a first observation
                            // of a file untouched since the turn opened.
                            Some(bytes) if entry.restorable() => {
                                (Some(bytes), None, DiffBaseline::Present)
                            }
                            Some(bytes) => (
                                Some(bytes),
                                Some("Only a tool observation is available.".into()),
                                DiffBaseline::Unavailable,
                            ),
                            None => (
                                None,
                                Some(
                                    "The pre-turn snapshot of this file could not be read.".into(),
                                ),
                                DiffBaseline::Unavailable,
                            ),
                        }
                    }
                    Some(entry) if entry.proves_absence() => (
                        None,
                        Some("The file did not exist when this turn started.".into()),
                        DiffBaseline::Absent,
                    ),
                    _ => (
                        None,
                        Some("No reliable pre-turn checkpoint for this file.".into()),
                        DiffBaseline::Unavailable,
                    ),
                };
                let before_text = before.as_deref().and_then(text::decode);
                let binary = working.binary
                    || before
                        .as_deref()
                        .map(|bytes| text::decode(bytes).is_none())
                        .unwrap_or(false);
                Ok(FsDiff {
                    path: rel_path,
                    against: against.clone(),
                    label: format!("Turn {}", short_turn(turn_id.as_str())),
                    before: before_text.map(|decoded| decoded.text),
                    after: working.after,
                    after_etag: working.etag,
                    binary,
                    too_large: working.too_large,
                    note: if working.too_large {
                        Some("This file is too large to diff.".into())
                    } else {
                        note
                    },
                    old_path: None,
                    baseline: Some(baseline),
                })
            }
            DiffAgainst::Base { base } => {
                let working = working_git_side(&root, &rel_path, path.as_deref())?;
                let repo = git::repository_root(&root).ok_or_else(|| {
                    FsError::NotFound("This workspace is not a git repository.".into())
                })?;
                let info = git_diff::resolve_base_in_repo(&repo, base.as_deref())?;
                let repo_rel = git_diff::repo_path(&root, &repo, &rel_path);
                let mut too_large = working.too_large;
                let earlier = earlier_side(
                    &root,
                    &repo,
                    &info.merge_base,
                    &[&[&info.merge_base[..]]],
                    &repo_rel,
                    git_diff::blob_at(&repo, &info.merge_base, &repo_rel)?,
                    &mut too_large,
                )?;
                let before = earlier.bytes;
                let before_text = before.as_deref().and_then(text::decode);
                let binary = working.binary
                    || before
                        .as_deref()
                        .map(|bytes| text::decode(bytes).is_none())
                        .unwrap_or(false);
                let note = if too_large {
                    Some("This file is too large to diff.".into())
                } else if earlier.baseline == DiffBaseline::Absent {
                    Some("No base version: the file is new since the merge base.".into())
                } else if !working.present {
                    Some("This file was deleted since the merge base.".into())
                } else {
                    None
                };
                Ok(FsDiff {
                    path: rel_path,
                    against: against.clone(),
                    label: format!("vs {}", info.name),
                    before: before_text.map(|decoded| decoded.text),
                    after: working.after,
                    after_etag: working.etag,
                    binary,
                    too_large,
                    note,
                    old_path: earlier.old_path,
                    baseline: Some(earlier.baseline),
                })
            }
            DiffAgainst::Commit { sha } => {
                let repo = git::repository_root(&root).ok_or_else(|| {
                    FsError::NotFound("This workspace is not a git repository.".into())
                })?;
                let (full, short, parent) = git_diff::commit_range(&repo, sha)?;
                let repo_rel = git_diff::repo_path(&root, &repo, &rel_path);
                let [old, new] =
                    git_diff::blobs(&repo, [(&parent, &repo_rel), (&full, &repo_rel)])?;
                // A commit review shows the commit's own blobs. The working
                // tree may be any size; it is not part of this answer.
                let mut too_large = false;
                let earlier = earlier_side(
                    &root,
                    &repo,
                    &parent,
                    &[&[&parent[..], &full[..]]],
                    &repo_rel,
                    old,
                    &mut too_large,
                )?;
                let before = earlier.bytes;
                let committed = match new {
                    git_diff::Blob::Bytes(bytes) => Some(bytes),
                    git_diff::Blob::TooLarge => {
                        too_large = true;
                        None
                    }
                    git_diff::Blob::Missing => None,
                };
                let before_text = before.as_deref().and_then(text::decode);
                let after_text = committed.as_deref().and_then(text::decode);
                let binary = before
                    .as_deref()
                    .map(|bytes| text::decode(bytes).is_none())
                    .unwrap_or(false)
                    || committed
                        .as_deref()
                        .map(|bytes| text::decode(bytes).is_none())
                        .unwrap_or(false);
                let root_commit = parent == git_diff::EMPTY_TREE;
                let note = if too_large {
                    Some("This file is too large to diff.".into())
                } else if earlier.baseline == DiffBaseline::Absent && committed.is_none() {
                    Some("This commit does not change this path.".into())
                } else if earlier.baseline == DiffBaseline::Absent && root_commit {
                    Some("The root commit adds this file.".into())
                } else if earlier.baseline == DiffBaseline::Absent {
                    Some("Added by this commit.".into())
                } else if committed.is_none() {
                    Some("Deleted by this commit.".into())
                } else {
                    None
                };
                Ok(FsDiff {
                    path: rel_path,
                    against: against.clone(),
                    label: format!("Commit {short}"),
                    before: before_text.map(|decoded| decoded.text),
                    after: after_text.map(|decoded| decoded.text),
                    after_etag: None,
                    binary,
                    too_large,
                    note,
                    old_path: earlier.old_path,
                    baseline: Some(earlier.baseline),
                })
            }
        }
    }

    /// Lists the files a branch or commit range changed.
    pub fn diff_files(
        &self,
        workspace: &str,
        against: &DiffAgainst,
    ) -> Result<FsDiffFiles, FsError> {
        let root = self.workspace(workspace)?;
        match against {
            DiffAgainst::Base { base } => {
                let (info, range) = git_diff::branch_files(&root, base.as_deref())?;
                let note = range
                    .files
                    .is_empty()
                    .then(|| "No changes against this base.".into());
                Ok(FsDiffFiles {
                    against: against.clone(),
                    label: format!("vs {}", info.name),
                    base: Some(info.name),
                    merge_base: Some(info.merge_base),
                    files: range.files,
                    truncated: range.truncated,
                    note,
                })
            }
            DiffAgainst::Commit { sha } => {
                let (short, range) = git_diff::commit_files(&root, sha)?;
                let note = range
                    .files
                    .is_empty()
                    .then(|| "This commit changed no files.".into());
                Ok(FsDiffFiles {
                    against: against.clone(),
                    label: format!("Commit {short}"),
                    base: None,
                    merge_base: None,
                    files: range.files,
                    truncated: range.truncated,
                    note,
                })
            }
            DiffAgainst::Head | DiffAgainst::AgentTurn { .. } => Err(FsError::Unsupported(
                "A file list is only available for a branch or a commit.".into(),
            )),
        }
    }

    /// Lists the newest commits between a base's merge base and `HEAD`.
    pub fn diff_commits(
        &self,
        workspace: &str,
        base: Option<&str>,
    ) -> Result<FsDiffCommitList, FsError> {
        let root = self.workspace(workspace)?;
        git_diff::commits(&root, base)
    }

    /// Lists the branches a diff can be compared against.
    pub fn branches(&self, workspace: &str) -> Result<FsBranchList, FsError> {
        let root = self.workspace(workspace)?;
        git_diff::branches(&root)
    }

    /// Lists the files one turn touched with added/removed line counts.
    pub fn turn_changes(
        &self,
        workspace: &str,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Result<FsTurnChanges, FsError> {
        let root = self.workspace(workspace)?;
        Ok(self.snapshots.turn_changes(&root, thread_id, turn_id))
    }

    // ------------------------------------------------------------------
    // Watching and audit
    // ------------------------------------------------------------------

    /// Subscribes to filesystem changes.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<FsChange> {
        self.watcher.subscribe()
    }

    /// Ensures a recursive watcher is running for the workspace, and returns
    /// the lease that keeps it running (ADR-123).
    pub fn watch(&self, workspace: &str) -> Result<(PathBuf, watcher::WatchLease), FsError> {
        let root = self.workspace(workspace)?;
        let lease = self.watcher.ensure(&root)?;
        Ok((root, lease))
    }

    /// How many workspace roots are being watched right now.
    pub fn watched_roots(&self) -> usize {
        self.watcher.watched_roots()
    }

    /// Appends one line to the daemon's audit log.
    fn audit(
        &self,
        device: Option<&str>,
        action: &str,
        workspace: &Path,
        path: &str,
        outcome: &str,
    ) -> std::io::Result<()> {
        let _guard = self
            .audit_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = serde_json::json!({
            "at": Utc::now(),
            "device": device.unwrap_or("local"),
            "action": action,
            "workspace": workspace.display().to_string(),
            "path": path,
            "outcome": outcome,
        });
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.data_dir.join("audit.jsonl"))?;
        writeln!(file, "{entry}")
    }
}

/// Maps a service failure to the wire error, with a user-facing hint.
impl FsError {
    /// Converts to the protocol error code and a hint the UI can render.
    pub fn into_proto(self) -> ProtoError {
        let code = match self {
            Self::Forbidden(_) => ProtoErrorCode::Forbidden,
            Self::NotFound(_) => ProtoErrorCode::NotFound,
            Self::Conflict(_) => ProtoErrorCode::Conflict,
            Self::Invalid(_) | Self::TooLarge(_) | Self::Binary(_) => {
                ProtoErrorCode::InvalidRequest
            }
            Self::Unsupported(_) => ProtoErrorCode::Unsupported,
            Self::Io(_) => ProtoErrorCode::Internal,
        };
        ProtoError::plain(code, self.to_string())
    }
}

fn entry_for(root: &Path, item: &ignore::DirEntry) -> Option<FileEntry> {
    let path = item.path();
    let file_type = item.file_type()?;
    let metadata = fs::symlink_metadata(path).ok();
    let kind = if file_type.is_symlink() {
        FileEntryKind::Symlink
    } else if file_type.is_dir() {
        FileEntryKind::Directory
    } else {
        FileEntryKind::File
    };
    Some(FileEntry {
        name: item.file_name().to_string_lossy().into_owned(),
        path: relative_of(root, path),
        kind,
        size_bytes: metadata.as_ref().map(|meta| meta.len()).unwrap_or(0),
        modified_at: metadata
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .map(to_utc),
        git_status: None,
    })
}

fn entry_at(root: &Path, path: &Path) -> Option<FileEntry> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        FileEntryKind::Symlink
    } else if file_type.is_dir() {
        FileEntryKind::Directory
    } else {
        FileEntryKind::File
    };
    Some(FileEntry {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| relative_of(root, path)),
        path: relative_of(root, path),
        kind,
        size_bytes: metadata.len(),
        modified_at: metadata.modified().ok().map(to_utc),
        git_status: None,
    })
}

/// Reads at most `cap + 1` bytes, so callers can tell an over-limit file from
/// one that fits without ever loading more than the cap into memory.
fn read_bounded(path: &Path, cap: u64) -> Result<(Vec<u8>, same_file::Handle), FsError> {
    use std::io::Read as _;

    let file = fs::File::open(path).map_err(|error| FsError::Io(error.to_string()))?;
    let handle =
        same_file::Handle::from_file(file).map_err(|error| FsError::Io(error.to_string()))?;
    let mut bytes = Vec::new();
    handle
        .as_file()
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| FsError::Io(error.to_string()))?;
    Ok((bytes, handle))
}

/// Bytes the response envelope around one file payload adds at most.
///
/// This covers the field names, punctuation, flags and numbers of
/// [`FsFileContent`] plus the `ResponseBody::FsFile` wrapper and the response
/// frame around it (ids, the tag and its braces), with room to spare. Every
/// string field is measured exactly; the reserved part never carries payload.
const FILE_RESPONSE_ENVELOPE_BYTES: usize = 1024;

/// Exact byte length of a string as `serde_json` writes it inside quotes.
///
/// serde_json escapes `"`, `\`, the five short control escapes and every other
/// control character as `\u00XX`; it leaves `/`, DEL and non-ASCII text in
/// their UTF-8 form. Measuring this way avoids serializing the whole response
/// twice, once to decide whether it fits and once to send it.
fn json_string_len(text: &str) -> usize {
    text.chars()
        .map(|ch| match ch {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            ch if (ch as u32) < 0x20 => 6,
            ch => ch.len_utf8(),
        })
        .sum()
}

/// Upper bound on the serialized size of one file payload.
fn file_wire_len(file: &FsFileContent) -> usize {
    let mut len = FILE_RESPONSE_ENVELOPE_BYTES + json_string_len(&file.path);
    len += json_string_len(&file.encoding);
    for text in [
        file.etag.as_deref(),
        file.content.as_deref(),
        file.hint.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        len += json_string_len(text);
    }
    len += file.bytes_base64.as_ref().map_or(0, String::len);
    len
}

/// Whether one file read fits inside `limit` bytes of one transport frame.
///
/// Measures the payload's serialized size, escaping included: a text read can
/// be much larger on the wire than on disk when it is full of quotes,
/// backslashes, newlines or control characters. No serialization is needed, so
/// a response is only ever serialized once, when it is sent.
pub fn file_fits_frame(file: &FsFileContent, limit: usize) -> bool {
    file_wire_len(file) <= limit
}

/// Whether one file read fits inside one secure-transport frame.
pub fn file_fits_one_frame(file: &FsFileContent) -> bool {
    file_fits_frame(file, MAX_RESPONSE_BYTES)
}

/// The typed result for a payload the transport could not carry in one frame.
///
/// Keeps the metadata (path, etag, encoding, size, modification time) and
/// replaces the payload with [`FsOmitted::TooLarge`], because the transport
/// closes the whole paired session on a `FrameTooLarge` frame. A read with no
/// payload is returned unchanged.
pub fn omit_file_payload(file: FsFileContent) -> FsFileContent {
    if file.bytes_base64.is_some() {
        return FsFileContent {
            bytes_base64: None,
            bytes_omitted: Some(FsOmitted::TooLarge),
            hint: Some(format!(
                "This asset is at least {}; the preview embeds assets up to {}.",
                kibibytes(file.size_bytes),
                kibibytes(MAX_INLINE_BYTES)
            )),
            ..file
        };
    }
    if file.content.is_some() {
        return FsFileContent {
            content: None,
            content_omitted: Some(FsOmitted::TooLarge),
            truncated: true,
            hint: Some(frame_hint(file.size_bytes)),
            ..file
        };
    }
    file
}

/// The hint for a text payload that does not fit one transport frame.
fn frame_hint(size: u64) -> String {
    format!(
        "This file is {}; escaping its text for the wire needs more than the {} one transport frame allows. Open it in a terminal or split the report.",
        kibibytes(size),
        kibibytes(rein_transport::DEFAULT_MAX_FRAME_BYTES as u64)
    )
}

/// Formats a byte count in the unit the limit beside it uses, so the two
/// numbers can be compared at a glance.
fn kibibytes(bytes: u64) -> String {
    format!("{} KiB", bytes.div_ceil(1024))
}

fn check_permission() -> Result<(), FsError> {
    crate::server::check_effect().map_err(|e| FsError::Forbidden(e.message))
}

fn atomic_write(
    target: &Path,
    bytes: &[u8],
    create_only: bool,
    check: impl FnOnce() -> Result<(), FsError>,
) -> Result<(), FsError> {
    let parent = target
        .parent()
        .ok_or_else(|| FsError::Invalid("file has no parent directory".into()))?;
    let io = |error: std::io::Error| FsError::Io(error.to_string());
    check_permission()?;
    fs::create_dir_all(parent).map_err(io)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
    temp.write_all(bytes).map_err(io)?;
    #[cfg(unix)]
    if !create_only {
        let permissions = fs::metadata(target).map_err(io)?.permissions();
        temp.as_file().set_permissions(permissions).map_err(io)?;
    }
    check()?;
    check_permission()?;
    if create_only {
        // Something appeared at the path since it was shown as missing: the
        // same conflict as an etag mismatch, never a raw OS error.
        temp.persist_noclobber(target).map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                FsError::Conflict("The file changed. Reload and try again.".into())
            } else {
                io(error.error)
            }
        })?;
    } else {
        temp.persist(target).map_err(|error| io(error.error))?;
    }
    Ok(())
}

fn to_utc(value: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(value)
}

fn short_turn(value: &str) -> String {
    // A UUIDv7 starts with a timestamp that only ticks over about once a
    // minute, so the first characters are shared by turns a moment apart. The
    // trailing characters are random, so two quick turns still read apart.
    let id = value.strip_prefix("turn_").unwrap_or(value);
    let skip = id.chars().count().saturating_sub(8);
    id.chars().skip(skip).collect()
}

/// The working-tree side of a diff, read within the same bound as an editor.
struct WorkingSide {
    /// The file is over the read cap and was not loaded.
    too_large: bool,
    /// A readable file exists at the path.
    present: bool,
    /// Decoded text, or `None` when the file is missing, oversized or binary.
    after: Option<String>,
    etag: Option<String>,
    /// The bytes are not text.
    binary: bool,
}

fn working_git_side(root: &Path, rel: &str, path: Option<&Path>) -> Result<WorkingSide, FsError> {
    let working = working_side(path);
    if !working.present
        && let Some(path) = path
        && let Some(after) = git_diff::working_gitlink(root, rel, path)?
    {
        return Ok(WorkingSide {
            too_large: false,
            present: true,
            after: Some(after),
            etag: None,
            binary: false,
        });
    }
    Ok(working)
}

fn working_side(path: Option<&Path>) -> WorkingSide {
    let too_large = path
        .and_then(|path| fs::metadata(path).ok())
        .map(|meta| meta.len() > MAX_READ_BYTES)
        .unwrap_or(false);
    if too_large {
        return WorkingSide {
            too_large,
            present: true,
            after: None,
            etag: None,
            binary: false,
        };
    }
    let bytes = path.and_then(|path| fs::read(path).ok());
    let present = bytes.is_some();
    let after = bytes
        .as_deref()
        .and_then(text::decode)
        .map(|found| found.text);
    WorkingSide {
        too_large: false,
        present,
        binary: present && after.is_none(),
        after,
        etag: bytes.as_deref().map(text::etag),
    }
}

/// The earlier side of one file in a comparison: its bytes, the path it was
/// renamed from, and whether it existed at all.
struct EarlierSide {
    bytes: Option<Vec<u8>>,
    /// Workspace-relative, and only for a rename inside the workspace.
    old_path: Option<String>,
    baseline: DiffBaseline,
}

impl EarlierSide {
    fn absent() -> Self {
        Self {
            bytes: None,
            old_path: None,
            baseline: DiffBaseline::Absent,
        }
    }
}

/// Reads a path from a tree, following a detected rename.
///
/// A renamed file has no blob under its new name at the base, so the review
/// would otherwise look like the file was newly added. When git reports the
/// rename in one of `ranges` (asked in order), the old path supplies the real
/// base content. The rename rule is the file list's
/// (`git_diff::bounded_rename`): an old path outside the workspace is not
/// followed, so the file reads as added and nothing outside is read.
fn earlier_side(
    workspace: &Path,
    repo: &Path,
    rev: &str,
    ranges: &[&[&str]],
    repo_rel: &str,
    blob: git_diff::Blob,
    too_large: &mut bool,
) -> Result<EarlierSide, FsError> {
    let present = |blob: git_diff::Blob, too_large: &mut bool, old_path: Option<String>| match blob
    {
        git_diff::Blob::Bytes(bytes) => Some(EarlierSide {
            bytes: Some(bytes),
            old_path,
            baseline: DiffBaseline::Present,
        }),
        git_diff::Blob::TooLarge => {
            *too_large = true;
            Some(EarlierSide {
                bytes: None,
                old_path,
                baseline: DiffBaseline::Present,
            })
        }
        git_diff::Blob::Missing => None,
    };
    if let Some(side) = present(blob, too_large, None) {
        return Ok(side);
    }
    for range in ranges {
        let Some(old) = git_diff::renamed_from_range(repo, range, repo_rel)? else {
            continue;
        };
        let Some(shown) = git_diff::bounded_rename(workspace, repo, &old) else {
            return Ok(EarlierSide::absent());
        };
        if let Some(side) = present(git_diff::blob_at(repo, rev, &old)?, too_large, Some(shown)) {
            return Ok(side);
        }
    }
    Ok(EarlierSide::absent())
}

/// The first component of `rel` under `root` that is a symlink (or, on
/// Windows, a junction), as a workspace-relative path; `None` when the path
/// names its target directly.
fn first_symlink(root: &Path, rel: &str) -> Result<Option<String>, FsError> {
    let relative = normalize_relative(rel)?;
    let mut walked = root.to_path_buf();
    for component in relative.components() {
        walked.push(component);
        let is_link = match fs::symlink_metadata(&walked) {
            Ok(meta) => guard::linked(&meta),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(FsError::Io(error.to_string())),
        };
        if is_link {
            return Ok(Some(relative_of(root, &walked)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_identifies_the_original_bytes_even_when_decoding_strips_the_bom() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = FsService::new(data.path()).unwrap();
        let workspace = service
            .allow_root(folder.path())
            .unwrap()
            .display()
            .to_string();
        let file = folder.path().join("note");
        let bytes = b"\xef\xbb\xbfhello";
        fs::write(&file, bytes).unwrap();
        let read = || {
            service
                .diff(&workspace, "note", &DiffAgainst::Head)
                .unwrap()
        };
        let diff = read();
        assert_eq!(diff.after.as_deref(), Some("hello"));
        assert_eq!(diff.after_etag, Some(text::etag(bytes)));
        fs::remove_file(file).unwrap();
        assert_eq!(read().after_etag, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_replaced_folder_has_no_previous_results() {
        let data = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("root");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("old"), "ok").unwrap();
        let service = Arc::new(FsService::new(data.path()).unwrap());
        let workspace = service.allow_root(&path).unwrap().display().to_string();
        let first = service.picker_root(workspace.clone()).await.unwrap();
        assert_eq!(
            service
                .find_files(workspace.clone(), String::new(), 10)
                .await
                .unwrap()
                .paths,
            ["old"]
        );
        std::fs::rename(&path, parent.path().join("moved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(
            service
                .check_picker(workspace.clone(), &first)
                .await
                .is_err()
        );
        assert!(
            service
                .find_files(workspace, String::new(), 10)
                .await
                .unwrap()
                .paths
                .is_empty()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn idle_pickers_release_the_directory_without_another_request() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = Arc::new(FsService::new(data.path()).unwrap());
        let root = PickerRoot::open(folder.path().canonicalize().unwrap()).unwrap();
        let handle = Arc::downgrade(&root.identity);
        service.start_picker_expiry();
        let list = service
            .files
            .walk(&root, service.watcher.subscribe(), || true)
            .unwrap();
        service
            .file_walks
            .get(root.clone(), move || std::future::ready(Some(list.clone())))
            .await
            .unwrap();
        let _ = service
            .branch_lists
            .get(root.clone(), || {
                std::future::ready(Err(FsError::Invalid("no refs".into())))
            })
            .await;
        drop(root);
        assert!(handle.upgrade().is_some());
        tokio::time::advance(Duration::from_secs(120)).await;
        tokio::task::yield_now().await;
        assert!(handle.upgrade().is_none());
    }

    #[tokio::test]
    async fn progressive_readers_join_an_in_progress_walk_then_see_the_completed_list() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = Arc::new(FsService::new(data.path()).unwrap());
        let path = service.allow_root(folder.path()).unwrap();
        let workspace = path.display().to_string();
        let root = PickerRoot::open(path).unwrap();
        let walk = service.clone();
        let paused = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let started = paused.clone();
        let finish = resume.clone();
        let task = tokio::spawn(async move {
            let files = walk.files.clone();
            let changes = walk.watcher.subscribe();
            walk.file_walks
                .get(root.clone(), move || {
                    let (started, finish, files, root, changes) = (
                        started.clone(),
                        finish.clone(),
                        files.clone(),
                        root.clone(),
                        changes.resubscribe(),
                    );
                    async move {
                        started.notify_one();
                        finish.notified().await;
                        files.walk(&root, changes, || true)
                    }
                })
                .await
        });
        paused.notified().await;
        let search = || service.find_page(workspace.clone(), "late".into(), 10, true);
        let (a, b) = tokio::join!(search(), search());
        assert!(a.unwrap().1 && b.unwrap().1);
        std::fs::write(folder.path().join("late.txt"), "ok").unwrap();
        resume.notify_one();
        task.await.unwrap().unwrap();
        let (answer, scanning) = search().await.unwrap();
        assert!(!scanning);
        assert_eq!(answer.paths, ["late.txt"]);
    }

    #[tokio::test]
    async fn only_an_opted_in_listing_separates_its_badges() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(folder.path())
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(folder.path().join("new.txt"), "new").unwrap();
        let fs = Arc::new(FsService::new(data.path()).unwrap());
        let root = fs.allow_root(folder.path()).unwrap().display().to_string();
        let (first, pending) = fs
            .list_async(root.clone(), String::new(), true)
            .await
            .unwrap();
        assert!(first.entries[0].git_status.is_none());
        let badges = pending.unwrap().finish().await;
        assert_eq!(
            badges,
            vec![(
                "new.txt".to_owned(),
                rein_protocol::GitFileStatus::Untracked
            )]
        );
        let (legacy, later) = fs.list_async(root, String::new(), false).await.unwrap();
        assert!(later.is_none());
        assert_eq!(legacy.entries[0].git_status, Some(badges[0].1));
    }

    #[test]
    fn relative_paths_use_forward_slashes() {
        let root = Path::new("/repo");
        assert_eq!(
            relative_of(root, &root.join("src").join("main.rs")),
            "src/main.rs"
        );
        assert_eq!(relative_of(root, root), "");
    }

    #[test]
    fn turn_labels_stay_apart_for_turns_a_moment_parted() {
        // UUIDv7 ids created within the same timestamp step share a prefix.
        let first = "0192f0c1-2345-7abc-8def-0123456789ab";
        let second = "0192f0c1-9876-7abc-8def-fedcba987654";
        assert_eq!(&first[..8], &second[..8]);
        assert_ne!(short_turn(first), short_turn(second));
        assert_eq!(short_turn("turn_test"), "test");
    }
}
