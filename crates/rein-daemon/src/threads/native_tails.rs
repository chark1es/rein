//! The harness's own subagents' transcripts, read from the harness's own
//! record on this computer (ADR-156), and served only as scrubbed copies once
//! their thread family had a secret (ADR-157).
//!
//! The manager keeps the open files, so one tail serves both a client's reads
//! and the copies made while the subagent runs. A copy is made when the
//! subagent's update is journaled, while the family's mask is live, not when
//! someone first opens the transcript: a step nobody read before a secret
//! file expired or a 1Password process ended is still shown, from the copy
//! scrubbed while that value was masked.

use std::path::PathBuf;

use rein_harness::native_transcript::{TranscriptLookup, TranscriptTail};

use super::*;

/// How many open transcripts are kept.
const MAX_TAILS: usize = 32;

/// A transcript by its thread and the harness's task id.
type TailKey = (ThreadId, String);

type Tail = Arc<std::sync::Mutex<TranscriptTail>>;

/// The open transcripts, and the copies being made from them.
#[derive(Default)]
pub(super) struct NativeTails {
    /// Where each harness keeps its conversations on this computer.
    homes: std::sync::OnceLock<HashMap<HarnessKind, PathBuf>>,
    /// Transcripts open in a client or being copied, read on from where the
    /// last read stopped: a running subagent's view costs only its new lines,
    /// and the file is found once.
    open: std::sync::Mutex<HashMap<TailKey, Tail>>,
    /// Transcripts a copy is being made of now, and whether another update
    /// came during it: at most one copy runs per transcript, and the last
    /// update is always copied.
    copying: std::sync::Mutex<HashMap<TailKey, bool>>,
    /// How many copies have finished, for tests to wait on.
    copies_made: AtomicU64,
}

/// Why a harness subagent's transcript could not be read.
#[derive(Debug)]
pub enum NativeTranscriptError {
    /// The thread does not exist here.
    NoThread(ThreadId),
    /// The thread's journal records no such subagent.
    NotRecorded {
        /// The thread asked about.
        thread_id: ThreadId,
        /// The harness's task id it does not record.
        task_id: String,
    },
    /// Reading the file failed.
    Failed(String),
}

impl ThreadManager {
    /// Names the folders each harness keeps its conversations in on this
    /// computer, where its subagents' transcripts are read (ADR-156). Called
    /// once by daemon assembly. Without them every transcript is "not found",
    /// and no copies are made.
    pub fn set_harness_homes(&self, homes: impl IntoIterator<Item = (HarnessKind, PathBuf)>) {
        let _ = self
            .inner
            .native_tails
            .homes
            .set(homes.into_iter().collect());
    }

    /// How many transcript copies have finished since this manager opened,
    /// whether or not they found a file. Lets a test wait for the copy an
    /// update starts without reading the transcript itself.
    #[doc(hidden)]
    pub fn native_copies_made(&self) -> u64 {
        self.inner.native_tails.copies_made.load(Ordering::Acquire)
    }

    /// A harness subagent's transcript as it may be shown (ADR-157): only
    /// changes after `after` when that is a cursor of the file, and scrubbed
    /// by [`Self::scrubbed_native_transcript`].
    ///
    /// Only a subagent the thread's journal records is read, and the
    /// harness, session, start and folder come from that record and the
    /// thread, never from the caller: a client can only read what the thread
    /// ran.
    pub async fn native_transcript(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
        after: Option<u64>,
    ) -> Result<rein_protocol::NativeSubagentTranscript, NativeTranscriptError> {
        let not_found = || rein_harness::native_transcript::not_found(task_id);
        let Some(tail) = self.inner.native_tail(thread_id, task_id).await? else {
            return Ok(not_found());
        };
        match self
            .inner
            .read_native_tail(thread_id, task_id, tail, after)
            .await
        {
            Ok(Some((transcript, touched))) => Ok(self
                .scrubbed_native_transcript(thread_id, transcript, &touched)
                .await),
            Ok(None) => Ok(not_found()),
            Err(error) => Err(NativeTranscriptError::Failed(error)),
        }
    }
}

impl Inner {
    /// The open transcript of `task_id` on `thread_id`, opened now when it
    /// is not yet. `None` when this computer keeps no record of it (yet):
    /// it is looked for again on the next read.
    async fn native_tail(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
    ) -> Result<Option<Tail>, NativeTranscriptError> {
        let key = (thread_id.clone(), task_id.to_owned());
        let (harness, workspace) = {
            let handle = self
                .handle(thread_id)
                .await
                .map_err(|_| NativeTranscriptError::NoThread(thread_id.clone()))?;
            let record = handle.lock().await;
            (record.meta.harness, record.meta.workspace_path.clone())
        };
        if let Some(tail) = self.native_tails.open().get(&key).cloned() {
            return Ok(Some(tail));
        }
        let record = self
            .journal
            .read_native_subagent_updates(thread_id)
            .await
            .map_err(|error| NativeTranscriptError::Failed(error.to_string()))?
            .into_iter()
            .filter_map(|wire| match wire.event {
                Event::NativeSubagentUpdated { subagent, .. } if subagent.task_id == task_id => {
                    Some(subagent)
                }
                _ => None,
            })
            .last()
            .ok_or_else(|| NativeTranscriptError::NotRecorded {
                thread_id: thread_id.clone(),
                task_id: task_id.to_owned(),
            })?;
        let harness = record.harness.unwrap_or(harness);
        let Some(home) = self
            .native_tails
            .homes
            .get()
            .and_then(|homes| homes.get(&harness))
            .cloned()
        else {
            return Ok(None);
        };
        let workspace = PathBuf::from(workspace);
        let opened = tokio::task::spawn_blocking(move || {
            TranscriptTail::open(
                &home,
                &TranscriptLookup {
                    harness,
                    task_id: &record.task_id,
                    session_id: record.session_id.as_deref(),
                    workspace: Some(&workspace),
                    started_at: Some(record.started_at),
                },
            )
        })
        .await
        .map_err(|error| NativeTranscriptError::Failed(error.to_string()))?;
        let Some(opened) = opened else {
            return Ok(None);
        };
        let mut open = self.native_tails.open();
        if open.len() >= MAX_TAILS
            && !open.contains_key(&key)
            && let Some(oldest) = open.keys().next().cloned()
        {
            open.remove(&oldest);
        }
        Ok(Some(Arc::clone(open.entry(key).or_insert_with(|| {
            Arc::new(std::sync::Mutex::new(opened))
        }))))
    }

    /// Reads on in `tail` and answers a client that last read up to
    /// `after`, with the offset of the line that last changed each entry.
    /// `None` when the file is gone: it is looked for afresh next time.
    async fn read_native_tail(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
        tail: Tail,
        after: Option<u64>,
    ) -> Result<Option<(rein_protocol::NativeSubagentTranscript, Vec<u64>)>, String> {
        let read = tokio::task::spawn_blocking(move || {
            let mut tail = tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tail.advance().map(|()| tail.answer_touched(after))
        })
        .await
        .map_err(|error| format!("reading the transcript failed: {error}"))?;
        match read {
            Ok(answer) => Ok(Some(answer)),
            Err(error) => {
                tracing::warn!(%error, "could not read a subagent's transcript");
                self.native_tails
                    .open()
                    .remove(&(thread_id.clone(), task_id.to_owned()));
                Ok(None)
            }
        }
    }

    /// Copies the transcripts of `task_ids` on `thread_id` while their
    /// family's mask is live (ADR-157): each entry is scrubbed now and the
    /// copy kept, so it can be shown after the mask is gone without anyone
    /// having read it before. Nothing is done when nothing is masked, or
    /// this computer keeps no record of the harness's subagents.
    pub(super) fn copy_native_transcripts(
        self: &Arc<Self>,
        record: &ThreadRecord,
        task_ids: Vec<String>,
    ) {
        if task_ids.is_empty() || self.native_tails.homes.get().is_none() {
            return;
        }
        let Some(redactor) = self.redactor.get() else {
            return;
        };
        let scope = self.family_root(
            &record.meta.thread_id,
            record.meta.parent_thread_id.as_ref(),
        );
        if !redactor.masks(&scope) {
            return;
        }
        let thread_id = record.meta.thread_id.clone();
        for task_id in task_ids {
            let key = (thread_id.clone(), task_id);
            {
                let mut copying = self.native_tails.copying();
                if let Some(again) = copying.get_mut(&key) {
                    // One is running: it copies once more when it ends.
                    *again = true;
                    continue;
                }
                copying.insert(key.clone(), false);
            }
            let inner = Arc::clone(self);
            tokio::spawn(async move {
                loop {
                    inner.copy_native_transcript(&key.0, &key.1).await;
                    inner
                        .native_tails
                        .copies_made
                        .fetch_add(1, Ordering::AcqRel);
                    let mut copying = inner.native_tails.copying();
                    match copying.get_mut(&key) {
                        Some(again) if *again => *again = false,
                        _ => {
                            copying.remove(&key);
                            break;
                        }
                    }
                }
            });
        }
    }

    /// One copy of a transcript: read it all and let the scrubbing keep a
    /// copy of each entry it can make clean now.
    async fn copy_native_transcript(self: &Arc<Self>, thread_id: &ThreadId, task_id: &str) {
        let tail = match self.native_tail(thread_id, task_id).await {
            Ok(Some(tail)) => tail,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(?error, "no transcript to copy yet");
                return;
            }
        };
        if let Ok(Some((transcript, touched))) =
            self.read_native_tail(thread_id, task_id, tail, None).await
        {
            self.scrubbed_native_transcript(thread_id, transcript, &touched)
                .await;
        }
    }
}

impl NativeTails {
    fn open(&self) -> std::sync::MutexGuard<'_, HashMap<TailKey, Tail>> {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn copying(&self) -> std::sync::MutexGuard<'_, HashMap<TailKey, bool>> {
        self.copying
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
