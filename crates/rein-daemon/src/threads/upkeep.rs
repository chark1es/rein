//! Keeping the journal quick to open and small on disk (ADR-263): the
//! background pass's own steps, the space a person can give back, and what a
//! start reads of a thread the last daemon left running.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use rein_core::StoreSpace;
use rein_protocol::{Event, JournalSpace, ThreadId, ToolCall, ToolCallStatus, TurnId};

use super::{COMPACTION_BATCHES, Inner, JournaledWaits, ManagerError, ThreadManager, ThreadRecord};
use crate::host_load::system::free_space;
use crate::journal::{JournalError, WireEvent};

/// Free space is offered back once it is this much and at least a quarter of
/// the file: SQLite writes new rows there first, so a little is no waste.
const WORTH_RECLAIMING: u64 = 512 * 1024 * 1024;

/// Disk space a rebuild leaves free beyond its two copies.
const RECLAIM_MARGIN: u64 = 256 * 1024 * 1024;

/// The one rebuild a daemon runs at a time, and how the last one ended.
#[derive(Default)]
pub(super) struct Reclaim {
    running: AtomicBool,
    failed: std::sync::Mutex<Option<String>>,
}

/// Whether two tool-call reports show the same thing: everything but their
/// times.
fn same_tool_call(left: &ToolCall, right: &ToolCall) -> bool {
    // Taken apart, so a new field has to be decided on here.
    let ToolCall {
        tool_call_id,
        name,
        status,
        summary,
        input,
        is_command,
        output,
        started_at: _,
        completed_at: _,
        stats,
        mcp_app,
    } = left;
    *tool_call_id == right.tool_call_id
        && *name == right.name
        && *status == right.status
        && *summary == right.summary
        && *input == right.input
        && *is_command == right.is_command
        && *output == right.output
        && *stats == right.stats
        && *mcp_app == right.mcp_app
}

/// The waits `events` (oldest first) raise and never resolve.
pub(super) fn open_waits<'a>(events: impl IntoIterator<Item = &'a WireEvent>) -> JournaledWaits {
    let mut open = JournaledWaits::default();
    for wire in events {
        match &wire.event {
            Event::SecretRequested { request, .. } => {
                if !open.cards.contains(&request.request_id) {
                    open.cards.push(request.request_id.clone());
                }
            }
            Event::SecretRequestResolved { request_id, .. } => {
                open.cards.retain(|open| open != request_id);
            }
            Event::ApprovalRequested { approval_id, .. } => {
                if !open.approvals.contains(approval_id) {
                    open.approvals.push(approval_id.clone());
                }
            }
            Event::ApprovalResolved { approval_id, .. } => {
                open.approvals.retain(|open| open != approval_id);
            }
            _ => {}
        }
    }
    open
}

/// The tool calls of `turn_id` whose last row in `events` still says running,
/// in the order they started (ADR-196).
pub(super) fn open_tool_calls<'a>(
    events: impl IntoIterator<Item = &'a WireEvent>,
    turn_id: &TurnId,
) -> Vec<ToolCall> {
    let mut open: Vec<ToolCall> = Vec::new();
    for wire in events {
        let Event::ToolCall {
            turn_id: owner,
            tool_call,
            ..
        } = &wire.event
        else {
            continue;
        };
        if owner != turn_id {
            continue;
        }
        open.retain(|call| call.tool_call_id != tool_call.tool_call_id);
        if tool_call.status == ToolCallStatus::Running {
            open.push(tool_call.clone());
        }
    }
    open
}

/// The newest turn a thread's journal saw start, with every row since: what a
/// restart needs of a thread that was working, read once from its end.
pub(super) struct NewestTurn {
    pub(super) turn_id: TurnId,
    pub(super) events: Vec<WireEvent>,
    /// Its own completion is among them.
    pub(super) ended: bool,
    /// So is a rewind, which may have removed it.
    rewound: bool,
}

impl NewestTurn {
    fn new(turn_id: TurnId, events: Vec<WireEvent>) -> Self {
        let ended = events.iter().any(|wire| {
            matches!(&wire.event, Event::TurnCompleted { turn_id: ended, .. } if *ended == turn_id)
        });
        let rewound = events
            .iter()
            .any(|wire| matches!(wire.event, Event::ThreadRewound { .. }));
        Self {
            turn_id,
            events,
            ended,
            rewound,
        }
    }

    /// Whether this is the turn the last daemon left running. Otherwise the
    /// whole transcript decides.
    pub(super) fn is_open(&self) -> bool {
        !self.ended && !self.rewound
    }
}

/// Whether enough of a file is free to be worth a rebuild.
fn worth_reclaiming(space: StoreSpace) -> bool {
    space.free_bytes >= WORTH_RECLAIMING && space.free_bytes.saturating_mul(4) >= space.file_bytes
}

/// Whether the disk has room to rebuild a file with `rows` bytes in use:
/// SQLite writes one copy to its temporary folder and one to the write-ahead
/// log beside the file. Each volume is `(id, free bytes)`; one that cannot be
/// read has no room.
fn has_room(rows: u64, data: Option<(u64, u64)>, temporary: Option<(u64, u64)>) -> bool {
    let (Some((data_id, data_free)), Some((temporary_id, temporary_free))) = (data, temporary)
    else {
        return false;
    };
    let copy = rows.saturating_add(RECLAIM_MARGIN);
    if data_id == temporary_id {
        return data_free >= copy.saturating_add(rows);
    }
    data_free >= copy && temporary_free >= copy
}

/// Where SQLite puts the temporary copy of a rebuild, by its own rules.
fn sqlite_temporary_dir() -> PathBuf {
    if cfg!(windows) {
        return std::env::temp_dir();
    }
    ["SQLITE_TMPDIR", "TMPDIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(["/var/tmp", "/usr/tmp", "/tmp"].map(PathBuf::from))
        .find(|dir| dir.is_dir())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn internal(error: JournalError) -> ManagerError {
    ManagerError::Internal(error.to_string())
}

impl Inner {
    /// Stores the lifecycle state of every thread whose log grew well past
    /// the last one, so the next start replays only what came after.
    pub(super) async fn store_lifecycle_states(&self) {
        let due = match self.journal.lifecycle_states_due().await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "could not look for thread states to store");
                return;
            }
        };
        for thread_id in due {
            if self.closed.load(Ordering::Relaxed) {
                return;
            }
            if self
                .quarantined
                .get()
                .is_some_and(|held| held.contains_key(&thread_id))
            {
                continue;
            }
            if let Err(error) = self.journal.store_lifecycle_state(&thread_id).await {
                tracing::warn!(%error, %thread_id, "could not store a thread's state");
            }
        }
    }

    /// Keep the gate only for the possible index build. Discovery runs on
    /// the reader and must not hold up a send.
    pub(super) async fn prepare_delta_compaction(&self) -> Result<(), JournalError> {
        let _index = self.index_build(0).await;
        self.journal.prepare_delta_compaction().await
    }

    /// Removes the rows finished tool calls replaced, below `through`.
    pub(super) async fn compact_tool_calls(&self, through: u64) {
        let mut removed = 0;
        for batch in 0..COMPACTION_BATCHES {
            if self.closed.load(Ordering::Relaxed) {
                break;
            }
            let _index = self.index_build(batch).await;
            match self.journal.compact_tool_calls(through).await {
                Ok(batch) => {
                    removed += batch.removed;
                    if !batch.more {
                        break;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "could not compact the journal's tool calls");
                    break;
                }
            }
        }
        if removed > 0 {
            tracing::debug!(
                removed,
                through,
                "compacted finished tool calls' older rows"
            );
        }
    }

    /// Keeps other writes out of the record locks ([`super::record_lock`])
    /// for a pass's first `batch`: on an older daemon's large journal it
    /// builds an index first, which holds the writer as a rebuild does.
    pub(super) async fn index_build(&self, batch: usize) -> Option<super::record_lock::GateClosed> {
        if batch > 0 {
            return None;
        }
        Some(self.write_gate.close().await)
    }

    /// The pass's last steps: the index message search needs for rewound
    /// threads, and the space the pass freed, a bounded amount at a time.
    pub(super) async fn finish_upkeep(&self) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        {
            let _index = self.index_build(0).await;
            if let Err(error) = self.journal.ensure_receipt_index().await {
                tracing::warn!(%error, "could not index send receipt expiry");
            }
            if let Err(error) = self.journal.ensure_rewind_index().await {
                tracing::warn!(%error, "could not index the journal's rewinds");
            }
        }
        for _ in 0..COMPACTION_BATCHES {
            if self.closed.load(Ordering::Relaxed) || self.reclaim.running.load(Ordering::SeqCst) {
                return;
            }
            match self.journal.backfill_event_headers().await {
                Ok(true) => tokio::task::yield_now().await,
                Ok(false) => break,
                Err(error) => {
                    tracing::warn!(%error, "could not backfill journal event headers");
                    break;
                }
            }
        }
        for _ in 0..COMPACTION_BATCHES {
            if self.closed.load(Ordering::Relaxed) || self.reclaim.running.load(Ordering::SeqCst) {
                return;
            }
            match self.journal.release_free_space().await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "could not give the journal's free space back");
                    return;
                }
            }
        }
    }

    /// Whether `call` is still running and says exactly what its last row does
    /// ([`same_tool_call`]), as that row was written: with the secrets of the
    /// thread's family taken out.
    pub(super) fn repeats_shown_call(&self, record: &ThreadRecord, call: &ToolCall) -> bool {
        if call.status != ToolCallStatus::Running {
            return false;
        }
        let Some(shown) = record
            .active
            .as_ref()
            .and_then(|active| active.tools.get(&call.tool_call_id))
        else {
            return false;
        };
        if let Some(redactor) = self.redactor.get() {
            let scope = self.family_root(
                &record.meta.thread_id,
                record.meta.parent_thread_id.as_ref(),
            );
            if redactor.masks(&scope) {
                let clean = redactor.redact_family_value(&scope, call.clone());
                return same_tool_call(shown, &clean);
            }
        }
        same_tool_call(shown, call)
    }

    /// The newest turn a thread saw start and everything after it, or `None`
    /// when there is none or it cannot be read.
    pub(super) async fn newest_turn(&self, thread_id: &ThreadId) -> Option<NewestTurn> {
        let read = async {
            let Some((seq, turn_id)) = self.journal.newest_turn_started(thread_id).await? else {
                return Ok(None);
            };
            let events = self
                .journal
                .read_wire_since(thread_id, seq.saturating_sub(1))
                .await?;
            Ok::<_, JournalError>(Some(NewestTurn::new(turn_id, events)))
        };
        read.await.unwrap_or_else(|error| {
            tracing::warn!(%error, %thread_id, "could not read the turn a restart interrupted");
            None
        })
    }

    /// The waits a thread's journal shows as still open: secret cards and
    /// approvals or questions, its own and its subagents' shown here, raised
    /// and never resolved (ADR-151). Every one of them waited in the old
    /// daemon's memory, so none can be answered after a restart.
    pub(super) async fn unresolved_waits(&self, thread_id: &ThreadId) -> JournaledWaits {
        const WAITS: [&str; 4] = [
            "secret_requested",
            "secret_request_resolved",
            "approval_requested",
            "approval_resolved",
        ];
        match self.journal.read_wire_of_types(thread_id, &WAITS).await {
            Ok(events) => open_waits(&events),
            Err(error) => {
                tracing::warn!(%error, "could not read a thread's open waits for a restart");
                JournaledWaits::default()
            }
        }
    }

    /// [`open_tool_calls`] over the whole thread, for a turn that is not its
    /// newest.
    pub(super) async fn journaled_open_tool_calls(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Vec<ToolCall> {
        match self
            .journal
            .read_wire_of_types(thread_id, &["tool_call"])
            .await
        {
            Ok(events) => open_tool_calls(&events, turn_id),
            Err(error) => {
                tracing::warn!(%error, "could not read a thread's tool calls for a restart");
                Vec::new()
            }
        }
    }

    /// The journal's file and space as a client reads them.
    async fn journal_space(&self) -> Result<(PathBuf, StoreSpace, JournalSpace), ManagerError> {
        let Some((path, space)) = self.journal.space().await.map_err(internal)? else {
            return Err(ManagerError::Unsupported(
                "this daemon keeps its thread history in memory".into(),
            ));
        };
        let reclaiming = self.reclaim.running.load(Ordering::SeqCst);
        let failed = self
            .reclaim
            .failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let view = JournalSpace {
            file_bytes: space.file_bytes,
            free_bytes: space.free_bytes,
            worth_reclaiming: !reclaiming && worth_reclaiming(space),
            reclaiming,
            failed,
        };
        Ok((path, space, view))
    }

    fn note_reclaim(&self, failed: Option<String>) {
        *self
            .reclaim
            .failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = failed;
    }
}

impl ThreadManager {
    /// How much space the thread history takes and how much of it is free
    /// (ADR-263).
    pub async fn journal_space(&self) -> Result<JournalSpace, ManagerError> {
        Ok(self.inner.journal_space().await?.2)
    }

    /// Starts rebuilding the thread history without its free space (ADR-263)
    /// and answers at once; [`Self::journal_space`] says when it is done.
    ///
    /// Every write waits while it runs, so it is refused while an agent works.
    /// A message sent meanwhile is recorded, and its turn starts, once it is
    /// done; it waits before any lock, so lists and reads go on
    /// ([`super::record_lock`]). SQLite does the rebuild as one transaction, so a crash or a full
    /// disk leaves the history as it was.
    pub async fn reclaim_journal_space(&self) -> Result<JournalSpace, ManagerError> {
        let (path, space, _) = self.inner.journal_space().await?;
        if self.agents_working().await {
            return Err(ManagerError::Refused {
                message: "An agent is working on this computer.".into(),
                hint: Some("Wait until it is done, then try again".into()),
            });
        }
        let rows = space.file_bytes.saturating_sub(space.free_bytes);
        if !has_room(
            rows,
            path.parent().and_then(free_space),
            free_space(&sqlite_temporary_dir()),
        ) {
            return Err(ManagerError::Refused {
                message: "There is not enough free disk space to rebuild the history file.".into(),
                hint: Some(format!(
                    "Free up about {} MB, then try again",
                    rows.saturating_mul(2).saturating_add(RECLAIM_MARGIN) / (1024 * 1024)
                )),
            });
        }
        if !self.inner.reclaim.running.swap(true, Ordering::SeqCst) {
            self.inner.note_reclaim(None);
            let manager = self.clone();
            tokio::spawn(async move {
                let inner = &manager.inner;
                let closed = inner.write_gate.close().await;
                // A turn may have started since the look above. From here on
                // none can: whoever starts one passes the gate first.
                if manager.agents_working().await {
                    drop(closed);
                    inner.note_reclaim(Some("an agent started working".into()));
                    inner.reclaim.running.store(false, Ordering::SeqCst);
                    return;
                }
                let started = std::time::Instant::now();
                match inner.journal.reclaim_space().await {
                    Ok(()) => tracing::info!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "rebuilt the event journal without its free space"
                    ),
                    Err(error) => {
                        tracing::warn!(%error, "could not rebuild the event journal; it is unchanged");
                        inner.note_reclaim(Some(error.to_string()));
                    }
                }
                drop(closed);
                inner.reclaim.running.store(false, Ordering::SeqCst);
            });
        }
        self.journal_space().await
    }

    /// Holds writes back as a running rebuild does, until the answer drops.
    #[cfg(test)]
    pub(crate) async fn hold_writes(&self) -> Box<dyn std::any::Any + Send> {
        Box::new(self.inner.write_gate.close().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn a_rebuild_is_offered_for_a_large_free_share_only() {
        let space = |file_bytes, free_bytes| StoreSpace {
            file_bytes,
            free_bytes,
        };
        assert!(worth_reclaiming(space(2 * GB, GB)));
        assert!(worth_reclaiming(space(2 * GB, GB / 2)));
        assert!(!worth_reclaiming(space(GB, GB / 2 - 1)), "too little");
        assert!(!worth_reclaiming(space(4 * GB, GB - 1)), "under a quarter");
        assert!(!worth_reclaiming(space(0, 0)));
    }

    #[test]
    fn a_rebuild_needs_room_for_both_copies() {
        let copy = GB + RECLAIM_MARGIN;
        // One disk holds the temporary copy and the log.
        assert!(has_room(GB, Some((1, copy + GB)), Some((1, copy + GB))));
        assert!(!has_room(
            GB,
            Some((1, copy + GB - 1)),
            Some((1, copy + GB - 1))
        ));
        // Two disks need one copy each.
        assert!(has_room(GB, Some((1, copy)), Some((2, copy))));
        assert!(!has_room(GB, Some((1, copy)), Some((2, copy - 1))));
        assert!(!has_room(GB, Some((1, copy - 1)), Some((2, copy))));
        // Room nobody could read is no room.
        assert!(!has_room(GB, None, Some((2, u64::MAX))));
        assert!(!has_room(GB, Some((1, u64::MAX)), None));
    }
}
