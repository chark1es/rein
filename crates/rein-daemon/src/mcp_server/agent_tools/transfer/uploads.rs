//! Files an agent sends with a message, staged in small parts.
//!
//! The bytes always arrive in the call: no tool here takes a path, so an agent
//! cannot make the daemon read a file for it. The parts go through the blob
//! store's own upload session, and nothing is attached to a thread until
//! `attachment_send`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use rein_protocol::{AttachmentId, ThreadId};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{Redactor, delivery, manager_error, structured, title_of, with_hint};
use crate::blobs::{BlobError, BlobStore, UploadOwner};
use crate::threads::agent_delivery::AgentMessage;
use crate::threads::{SendMode, ThreadManager};

/// Largest file one upload carries.
pub(super) const MAX_UPLOAD_BYTES: u64 = 8 * 1024 * 1024;
/// Largest part of a file in one call.
pub(super) const MAX_CHUNK_BYTES: usize = 256 * 1024;
/// Longest base64 text of one part, with room for line breaks.
pub(super) const MAX_ENCODED_CHUNK: usize = 360 * 1024;
/// Files on one message.
pub(super) const MAX_PER_MESSAGE: usize = 8;
/// Longest message text, in characters.
pub(super) const MAX_TEXT_CHARS: usize = 100_000;
/// Unsent uploads one thread may hold, and their declared bytes together.
const MAX_OPEN: usize = 8;
const MAX_OPEN_BYTES: u64 = 32 * 1024 * 1024;
/// Unsent uploads all threads may hold together.
const MAX_OPEN_ALL: usize = 64;
/// How long an upload, or the answer of a sent one, is kept.
const UPLOAD_TTL: Duration = Duration::from_secs(60 * 60);
/// The blob store knows device owners only. Which thread owns an upload is
/// checked here, against the calling session's own thread.
const OWNER: UploadOwner = UploadOwner::Local;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BeginArgs {
    name: String,
    size: u64,
    mime: Option<String>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChunkArgs {
    upload_id: String,
    seq: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SendArgs {
    pub(super) thread_id: String,
    text: String,
    upload_ids: Vec<String>,
    #[serde(default)]
    after_stop: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DiscardArgs {
    upload_id: String,
}

/// The parts taken so far. Locked for the length of one call.
struct Progress {
    stream_id: u32,
    received: u64,
    next_seq: u64,
    sha256: Sha256,
    blake3: blake3::Hasher,
    // Set before requesting delivery and kept across cancellation.
    delivery: Option<String>,
}

struct Slot {
    owner: ThreadId,
    opened: Instant,
    size: u64,
    expected_sha256: Option<String>,
    progress: Arc<tokio::sync::Mutex<Progress>>,
    /// Where it went and what that call answered.
    sent: Option<(ThreadId, Value)>,
}

/// Every upload the attachment tools hold.
#[derive(Default)]
pub(super) struct Uploads {
    blobs: OnceLock<Arc<BlobStore>>,
    slots: Mutex<HashMap<String, Slot>>,
}

fn blob_error(error: BlobError) -> ToolError {
    let error = error.into_proto();
    ToolError::tool(with_hint(error.message, error.hint))
}

/// The same answer for an unknown upload and another thread's.
fn unknown(upload_id: &str) -> ToolError {
    ToolError::tool(format!(
        "this thread has no upload {upload_id}; it may have expired, so begin it again"
    ))
}

fn busy(upload_id: &str) -> ToolError {
    ToolError::tool(format!(
        "upload {upload_id} is in use by another call; wait for that call to end"
    ))
}

impl Uploads {
    pub(super) fn attach(&self, blobs: Arc<BlobStore>) {
        let _ = self.blobs.set(blobs);
    }

    fn store(&self) -> Result<&Arc<BlobStore>, ToolError> {
        self.blobs
            .get()
            .ok_or_else(|| ToolError::tool("attachment uploads are not available on this computer"))
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn begin(
        &self,
        owner: &ThreadId,
        args: BeginArgs,
    ) -> Result<CallToolResult, ToolError> {
        let store = self.store()?;
        let max = MAX_UPLOAD_BYTES.min(store.max_bytes());
        if args.size == 0 || args.size > max {
            return Err(ToolError::invalid(format!("`size` is 1 to {max} bytes")));
        }
        if args.name.chars().count() > 255 {
            return Err(ToolError::invalid("`name` is at most 255 characters"));
        }
        if args.mime.as_ref().is_some_and(|mime| mime.len() > 127) {
            return Err(ToolError::invalid("`mime` is at most 127 characters"));
        }
        let expected_sha256 = args
            .sha256
            .map(|digest| {
                let digest = digest.trim().to_ascii_lowercase();
                if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    Ok(digest)
                } else {
                    Err(ToolError::invalid("`sha256` is 64 hex digits"))
                }
            })
            .transpose()?;

        // Held to the insert, so parallel calls cannot pass the limits
        // together.
        let mut slots = self.slots();
        drop_expired(&mut slots, store, Instant::now());
        let open: Vec<&Slot> = slots.values().filter(|slot| slot.sent.is_none()).collect();
        let mine: Vec<u64> = open
            .iter()
            .filter(|slot| &slot.owner == owner)
            .map(|slot| slot.size)
            .collect();
        if mine.len() >= MAX_OPEN || mine.iter().sum::<u64>() + args.size > MAX_OPEN_BYTES {
            return Err(ToolError::tool(format!(
                "this thread already holds its share of unsent uploads ({MAX_OPEN} files, {} MiB); send or discard some first",
                MAX_OPEN_BYTES / (1024 * 1024)
            )));
        }
        if open.len() >= MAX_OPEN_ALL {
            return Err(ToolError::tool(
                "too many uploads are open on this computer; try again later",
            ));
        }
        let ticket = store
            .begin_upload(OWNER, &args.name, args.size, args.mime)
            .map_err(blob_error)?;
        slots.insert(
            ticket.upload_id.clone(),
            Slot {
                owner: owner.clone(),
                opened: Instant::now(),
                size: args.size,
                expected_sha256,
                progress: Arc::new(tokio::sync::Mutex::new(Progress {
                    stream_id: ticket.stream_id,
                    received: 0,
                    next_seq: 0,
                    delivery: None,
                    sha256: Sha256::new(),
                    blake3: blake3::Hasher::new(),
                })),
                sent: None,
            },
        );
        drop(slots);
        Ok(structured(
            format!(
                "Upload {} is ready. Send {} bytes in parts of at most {MAX_CHUNK_BYTES}, from seq 0.",
                ticket.upload_id, args.size
            ),
            json!({
                "upload_id": ticket.upload_id,
                "size": args.size,
                "max_chunk_bytes": MAX_CHUNK_BYTES,
                "next_seq": 0,
                "expires_in_seconds": UPLOAD_TTL.as_secs(),
            }),
        ))
    }

    /// The upload's parts, when `owner` holds it and has not sent it.
    fn unsent(
        &self,
        owner: &ThreadId,
        upload_id: &str,
    ) -> Result<(Arc<tokio::sync::Mutex<Progress>>, u64), ToolError> {
        let mut slots = self.slots();
        drop_expired(&mut slots, self.store()?, Instant::now());
        let slot = slots
            .get(upload_id)
            .filter(|slot| &slot.owner == owner)
            .ok_or_else(|| unknown(upload_id))?;
        if slot.sent.is_some() {
            return Err(ToolError::tool(format!(
                "upload {upload_id} was already sent"
            )));
        }
        Ok((Arc::clone(&slot.progress), slot.size))
    }

    pub(super) fn chunk(
        &self,
        owner: &ThreadId,
        args: ChunkArgs,
    ) -> Result<CallToolResult, ToolError> {
        let store = self.store()?;
        let too_large = || ToolError::invalid(format!("a part is at most {MAX_CHUNK_BYTES} bytes"));
        if args.data.len() > MAX_ENCODED_CHUNK {
            return Err(too_large());
        }
        let (progress, size) = self.unsent(owner, &args.upload_id)?;
        // `base64` wraps its lines.
        let encoded: String = args.data.split_ascii_whitespace().collect();
        let bytes = BASE64
            .decode(encoded)
            .map_err(|error| ToolError::invalid(format!("`data` is not base64: {error}")))?;
        if bytes.is_empty() {
            return Err(ToolError::invalid("`data` is empty"));
        }
        if bytes.len() > MAX_CHUNK_BYTES {
            return Err(too_large());
        }
        let mut progress = progress.try_lock().map_err(|_| busy(&args.upload_id))?;
        let state = store
            .append_chunk(OWNER, progress.stream_id, args.seq, &bytes)
            .map_err(|error| match error {
                BlobError::ChunkSequence { expected, .. } => ToolError::tool(format!(
                    "part {} came too early; send seq {expected} next",
                    args.seq
                )),
                other => blob_error(other),
            })?;
        // The store ignores a part it already has, so only a new one counts
        // toward the digests.
        let duplicate = state.received_bytes == progress.received;
        if !duplicate {
            progress.sha256.update(&bytes);
            progress.blake3.update(&bytes);
            progress.received = state.received_bytes;
            progress.next_seq = args.seq + 1;
        }
        let complete = progress.received == size;
        Ok(structured(
            if complete {
                format!("All {size} bytes are here. Send it with attachment_send.")
            } else {
                format!(
                    "{} of {size} bytes. Next is seq {}.",
                    progress.received, progress.next_seq
                )
            },
            json!({
                "upload_id": args.upload_id,
                "received_bytes": progress.received,
                "size": size,
                "next_seq": progress.next_seq,
                "duplicate": duplicate,
                "complete": complete,
            }),
        ))
    }

    pub(super) async fn send(
        &self,
        manager: &ThreadManager,
        redactor: &Redactor,
        owner: &ThreadId,
        target: &ThreadId,
        args: SendArgs,
    ) -> Result<CallToolResult, ToolError> {
        let store = self.store()?;
        if args.text.trim().is_empty() || args.text.chars().count() > MAX_TEXT_CHARS {
            return Err(ToolError::invalid(format!(
                "`text` is 1 to {MAX_TEXT_CHARS} characters"
            )));
        }
        let mut upload_ids: Vec<String> = Vec::new();
        for id in args.upload_ids {
            if !upload_ids.contains(&id) {
                upload_ids.push(id);
            }
        }
        if upload_ids.is_empty() || upload_ids.len() > MAX_PER_MESSAGE {
            return Err(ToolError::invalid(format!(
                "`upload_ids` holds 1 to {MAX_PER_MESSAGE} uploads"
            )));
        }

        drop_expired(&mut self.slots(), store, Instant::now());
        // Every upload stays locked to the end, so no other call can change,
        // send or discard one meanwhile. A dropped call unlocks them.
        let mut held = Vec::with_capacity(upload_ids.len());
        for id in &upload_ids {
            let progress = self
                .slots()
                .get(id)
                .filter(|slot| &slot.owner == owner)
                .map(|slot| Arc::clone(&slot.progress))
                .ok_or_else(|| unknown(id))?;
            held.push(progress.try_lock_owned().map_err(|_| busy(id))?);
        }

        // Read after the locks: a call that just ended may have sent them.
        // A receipt describes the whole delivery. Bind every upload to it,
        // including if the caller disappears before we store the answer.
        let mut ids = upload_ids.clone();
        ids.sort_unstable();
        let identity = serde_json::to_vec(&(owner, target, &args.text, ids))
            .map_err(|_| ToolError::tool("could not identify the attachment message"))?;
        let message_id = format!("attach:{}", blake3::hash(&identity).to_hex());
        if held.iter().any(|progress| {
            progress
                .delivery
                .as_ref()
                .is_some_and(|id| id != &message_id)
        }) {
            return Err(ToolError::tool(
                "an upload belongs to another message; retry the same text, thread and files, or upload again",
            ));
        }
        {
            let slots = self.slots();
            let mut answers = Vec::new();
            for (id, progress) in upload_ids.iter().zip(&held) {
                let slot = slots.get(id).ok_or_else(|| unknown(id))?;
                if let Some(sent) = &slot.sent {
                    answers.push(sent.clone());
                    continue;
                }
                if progress.received != slot.size {
                    return Err(ToolError::tool(format!(
                        "upload {id} has {} of {} bytes; send seq {} next",
                        progress.received, slot.size, progress.next_seq
                    )));
                }
                let actual = hex::encode(progress.sha256.clone().finalize());
                if slot
                    .expected_sha256
                    .as_ref()
                    .is_some_and(|sha| sha != &actual)
                {
                    return Err(ToolError::tool(format!(
                        "upload {id} does not match its sha256 (the bytes hash to {actual}); discard it and upload it again"
                    )));
                }
            }
            if let Some((sent_to, answer)) = answers.first() {
                if answers.len() == upload_ids.len()
                    && sent_to == target
                    && answers.iter().all(|(_, other)| other == answer)
                {
                    let mut answer = answer.clone();
                    answer["already_sent"] = json!(true);
                    return Ok(structured(
                        "These files were already sent; nothing was sent again.",
                        answer,
                    ));
                }
                return Err(ToolError::tool(
                    "one of these uploads was already sent in another message; upload that file again",
                ));
            }
        }

        let earlier = manager
            .client_message_receipt(target, &message_id)
            .await
            .map_err(manager_error)?;
        // Before the files are committed: a refused call leaves the uploads as
        // they are, for a send the person agrees to.
        if earlier.is_none() {
            manager
                .check_agent_delivery(target, args.after_stop)
                .await
                .map_err(manager_error)?;
        }

        let mut attachments: Vec<AttachmentId> = Vec::with_capacity(upload_ids.len());
        let mut files = Vec::with_capacity(upload_ids.len());
        for (id, progress) in upload_ids.iter().zip(&held) {
            let digest = progress.blake3.finalize().to_hex();
            // A repeated commit answers the same blob.
            let blob = store
                .commit_upload(OWNER, id, digest.as_str())
                .await
                .map_err(blob_error)?;
            files.push(json!({
                "attachment_id": blob.id,
                "name": blob.name,
                "mime": blob.mime,
                "size": blob.size,
            }));
            if !attachments.contains(&blob.id) {
                attachments.push(blob.id);
            }
        }

        let accepted = match earlier {
            Some(accepted) => accepted,
            None => {
                let title = title_of(manager, redactor, owner).await?;
                for progress in &mut held {
                    progress.delivery = Some(message_id.clone());
                }
                // Keep each upload locked until its message and holds are
                // settled even if the MCP caller disconnects in the meantime.
                let manager = manager.clone();
                let owner = owner.clone();
                let target = target.clone();
                let (delivery, guards) = tokio::spawn(async move {
                    let delivery = manager
                        .deliver_agent_message(
                            &target,
                            AgentMessage {
                                from: &owner,
                                title: &title,
                                mark: None,
                                text: &args.text,
                                attachments,
                                mode: SendMode::Queue,
                                turn_id: None,
                                message_id: Some(&message_id),
                                after_stop: args.after_stop,
                            },
                        )
                        .await;
                    // A definite refusal frees the uploads for a different
                    // request. Leave uncertain deliveries bound to this one.
                    if matches!(
                        &delivery,
                        Err(crate::threads::ManagerError::Refused { .. }
                            | crate::threads::ManagerError::Conflict(_)
                            | crate::threads::ManagerError::InvalidRequest(_)
                            | crate::threads::ManagerError::NotFound(_)
                            | crate::threads::ManagerError::Unsupported(_))
                    ) {
                        for progress in &mut held {
                            progress.delivery = None;
                        }
                    }
                    (delivery, held)
                })
                .await
                .map_err(|_| {
                    ToolError::tool("the delivery outcome is unknown; retry this same message")
                })?;
                held = guards;
                delivery.map_err(manager_error)?
            }
        };
        let queued = accepted.queued_message_id.is_some();
        let answer = json!({
            "thread_id": target,
            "turn_id": (!queued).then_some(&accepted.turn_id),
            "queued_message_id": accepted.queued_message_id,
            "attachments": files,
        });
        let mut slots = self.slots();
        for id in &upload_ids {
            if let Some(slot) = slots.get_mut(id) {
                slot.sent = Some((target.clone(), answer.clone()));
            }
            // The blob is the thread's now; only the staging session goes.
            let _ = store.abort_upload(OWNER, id);
        }
        drop(slots);
        drop(held);
        Ok(structured(
            format!(
                "Sent {} file{} to {target}; {}.",
                files.len(),
                if files.len() == 1 { "" } else { "s" },
                delivery(&accepted)
            ),
            answer,
        ))
    }

    pub(super) fn discard(
        &self,
        owner: &ThreadId,
        args: DiscardArgs,
    ) -> Result<CallToolResult, ToolError> {
        let store = self.store()?;
        let (progress, _) = self.unsent(owner, &args.upload_id)?;
        let _held = progress.try_lock().map_err(|_| busy(&args.upload_id))?;
        // Again under the lock: a send may have ended in between.
        self.unsent(owner, &args.upload_id)?;
        self.slots().remove(&args.upload_id);
        // Already swept is as good as discarded. A blob a failed send
        // committed is left to the store's sweep: the same bytes may be a
        // draft of the person's own.
        let _ = store.abort_upload(OWNER, &args.upload_id);
        Ok(structured(
            format!("Discarded upload {}.", args.upload_id),
            json!({"upload_id": args.upload_id, "discarded": true}),
        ))
    }
}

/// Drops uploads past [`UPLOAD_TTL`] that no call is using.
fn drop_expired(slots: &mut HashMap<String, Slot>, store: &BlobStore, now: Instant) {
    slots.retain(|id, slot| {
        if now.duration_since(slot.opened) < UPLOAD_TTL || slot.progress.try_lock().is_err() {
            return true;
        }
        let _ = store.abort_upload(OWNER, id);
        false
    });
}

#[cfg(test)]
impl Uploads {
    /// Ages every upload past its lifetime, then sweeps.
    pub(super) fn expire_all(&self) {
        let store = Arc::clone(self.store().expect("a store"));
        drop_expired(
            &mut self.slots(),
            &store,
            Instant::now() + UPLOAD_TTL + Duration::from_secs(1),
        );
    }
}
