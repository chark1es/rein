//! A thread's compactions (ADR-245): the journaled record of each one, the
//! checkpoint built for it, and what the next message owes.
//!
//! - A harness compaction (Claude Code, Codex, OpenCode) is reported by the
//!   live session's pump ([`Inner::note_harness_compaction`]): `Running`, then
//!   one end. A completed one marks every in-band block the conversation held
//!   as possibly gone (DL-61), and its checkpoint is built in the background
//!   from the journal and git. With the Labs switch on, the next plain
//!   message carries it.
//! - A rein compaction is a fresh session that owes the thread's history
//!   (ADR-177: an overflow, a switch, a fork or rewind without a native copy,
//!   a move, an import, a lost conversation, or Compact now on a harness with
//!   no compaction of its own). [`Inner::prepare_fresh_compaction`] builds its
//!   record before the history is selected, so the handoff leaves room for
//!   the checkpoint that goes ahead of it, and the record is journaled once
//!   the message carrying it is accepted.

use std::collections::HashMap;

use rein_protocol::{
    CompactionCovers, CompactionOwner, CompactionRecord, CompactionStatus, CompactionTrigger,
    HarnessCommandKind, NativeSummary,
};

use super::*;
use crate::compaction::checkpoint::{self, HistoryRef};
use crate::compaction::{CompactionSettingsStore, FreshCompaction, new_id, render};
use crate::journal::WireEvent;

/// What a harness reported about one compaction.
#[derive(Clone, Debug)]
pub(super) struct HarnessCompaction {
    pub trigger: CompactionTrigger,
    pub phase: CompactionStatus,
    pub pre_tokens: Option<u64>,
    pub post_tokens: Option<u64>,
    pub native_summary: Option<NativeSummary>,
    pub error: Option<String>,
}

/// Which checkpoint a message carried, so its acceptance can be recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckpointMark {
    /// The record.
    pub id: String,
    /// A rein compaction's fresh session (journaled on acceptance), or a
    /// native compaction's owed checkpoint.
    pub fresh: bool,
}

fn recorded(record: &CompactionRecord) -> Event {
    Event::CompactionRecorded {
        thread_id: record.thread_id.clone(),
        turn_id: record.turn_id.clone(),
        record: Box::new(record.clone()),
    }
}

fn updated(record: &CompactionRecord) -> Event {
    Event::CompactionUpdated {
        thread_id: record.thread_id.clone(),
        turn_id: record.turn_id.clone(),
        record: Box::new(record.clone()),
    }
}

/// The records `events` still show, oldest first: the latest version of
/// each, without those a rewind cut away (one whose checkpoint reaches the
/// rewound message, DESIGN §5.7).
pub(crate) fn visible_records(events: &[WireEvent]) -> Vec<CompactionRecord> {
    let mut order: Vec<String> = Vec::new();
    let mut records: HashMap<String, (u64, CompactionRecord)> = HashMap::new();
    let mut messages: HashMap<&str, u64> = HashMap::new();
    for wire in events {
        match &wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        ..
                    },
                ..
            } => {
                messages.insert(item_id.as_str(), wire.seq);
            }
            Event::CompactionRecorded { record, .. } | Event::CompactionUpdated { record, .. } => {
                let first = match records.get(&record.id) {
                    Some((seq, _)) => *seq,
                    None => {
                        order.push(record.id.clone());
                        wire.seq
                    }
                };
                records.insert(record.id.clone(), (first, (**record).clone()));
            }
            Event::ThreadRewound { before_item_id, .. } => {
                if let Some(cut) = messages.get(before_item_id.as_str()).copied() {
                    records.retain(|_, (seq, record)| {
                        record.covers.map_or(*seq, |covers| covers.to_seq) < cut
                    });
                    order.retain(|id| records.contains_key(id));
                }
            }
            _ => {}
        }
    }
    order
        .into_iter()
        .filter_map(|id| records.remove(&id).map(|(_, record)| record))
        .collect()
}

/// What started the fresh session a rein compaction is for.
fn fresh_trigger(record: &ThreadRecord, recovered: bool) -> CompactionTrigger {
    if recovered {
        return CompactionTrigger::Overflow;
    }
    if let Some(trigger) = record.compaction.pending_trigger {
        return trigger;
    }
    if matches!(
        record.meta.pending_rewind,
        Some(rein_protocol::PendingRewind::Handoff)
    ) {
        return CompactionTrigger::Rewind;
    }
    match record.handoff_kind() {
        crate::handoff::HandoffKind::Moved => CompactionTrigger::Move,
        crate::handoff::HandoffKind::Forked => CompactionTrigger::Fork,
        _ if record.meta.switch_generation > 0 => CompactionTrigger::Switch,
        _ if record.meta.imported.is_some() => CompactionTrigger::Import,
        // Start them fresh, and anything else the person asked for.
        _ => CompactionTrigger::Manual,
    }
}

/// Whether a session of `harness` compacts in place when asked, from the
/// commands it advertised: Claude Code, Codex and OpenCode always do; an
/// ACP agent (Antigravity included) only when it lists `/compact`.
pub(super) fn compacts_natively(
    harness: HarnessKind,
    advertised: Option<&[rein_protocol::HarnessCommand]>,
) -> bool {
    match harness {
        HarnessKind::ClaudeCode | HarnessKind::Codex | HarnessKind::Opencode => true,
        HarnessKind::Acp | HarnessKind::Antigravity => advertised.is_some_and(|commands| {
            commands.iter().any(|command| {
                command.kind == HarnessCommandKind::Command && command.name == "compact"
            })
        }),
    }
}

/// The prompt Compact now sends a harness that compacts in place.
pub(super) fn compact_prompt(focus: Option<&str>) -> String {
    match focus.map(str::trim).filter(|focus| !focus.is_empty()) {
        Some(focus) => format!("/compact {focus}"),
        None => "/compact".to_owned(),
    }
}

impl Inner {
    /// Whether Settings → Labs → Compaction checkpoints is on.
    pub(super) fn checkpoints_on(&self) -> bool {
        self.compaction_settings
            .get()
            .is_some_and(|settings| settings.get().checkpoints)
    }

    fn compaction_redactor(&self) -> Option<&crate::mcp_server::Redactor> {
        self.redactor.get().map(Arc::as_ref)
    }

    /// A native summary as a record keeps it: redacted and bounded.
    fn kept_summary(&self, summary: NativeSummary) -> Option<NativeSummary> {
        let text = match self.compaction_redactor() {
            Some(redactor) => redactor.redact(&summary.text),
            None => rein_forge::redact(&summary.text),
        };
        let text = rein_protocol::compaction::cut_to_bytes(
            text.trim(),
            rein_protocol::NATIVE_SUMMARY_MAX_BYTES,
        );
        (!text.is_empty()).then(|| NativeSummary {
            source: summary.source,
            text: text.to_owned(),
        })
    }

    /// One harness compaction report from the live session (ADR-245).
    pub(super) fn note_harness_compaction(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        record: &mut ThreadRecord,
        report: HarnessCompaction,
        now: DateTime<Utc>,
        wire: &mut Vec<Event>,
    ) {
        let turn = record
            .active
            .as_ref()
            .map(|active| (active.turn_id.clone(), active.dispatch.original_text()));
        // A `/compact` rein sent because a prompt did not fit is an
        // overflow, whatever the harness calls it.
        let trigger = if record.compaction.overflow.is_some() {
            CompactionTrigger::Overflow
        } else {
            crate::compaction::harness_trigger(
                report.trigger,
                turn.as_ref().map(|(_, text)| text.as_str()),
            )
        };
        let fresh_record = |status| CompactionRecord {
            id: new_id(),
            thread_id: record.meta.thread_id.clone(),
            supersedes: record.compaction.last_id.clone(),
            owner: CompactionOwner::Harness,
            harness: record.meta.harness,
            trigger,
            status,
            turn_id: turn.as_ref().map(|(turn_id, _)| turn_id.clone()),
            pre_tokens: report.pre_tokens,
            post_tokens: None,
            covers: None,
            native_summary: None,
            checkpoint: None,
            error: None,
            started_at: now,
            ended_at: None,
        };
        if report.phase == CompactionStatus::Running {
            // A second start without an end replaces the first: the harness
            // never reports two at once.
            let started = fresh_record(CompactionStatus::Running);
            record.compaction.running = Some(started.clone());
            record.compaction.cut = false;
            wire.push(recorded(&started));
            return;
        }
        let (mut ended, seen) = match record.compaction.running.take() {
            Some(running) => (running, true),
            None => (fresh_record(report.phase), false),
        };
        ended.status = report.phase;
        if trigger != CompactionTrigger::Auto {
            ended.trigger = trigger;
        }
        ended.pre_tokens = report.pre_tokens.or(ended.pre_tokens);
        ended.post_tokens = report.post_tokens.or(ended.post_tokens);
        ended.native_summary = report
            .native_summary
            .and_then(|summary| self.kept_summary(summary));
        ended.error = report.error;
        ended.ended_at = Some(now);
        record.compaction.last_id = Some(ended.id.clone());
        let cut = std::mem::take(&mut record.compaction.cut);
        if ended.status == CompactionStatus::Completed {
            // Core and the index go again, Claude's record is its launch text
            // now, and an in-band block may be gone (DL-61): unless this
            // compaction's own context report already said so.
            if !cut {
                bundle::compacted(record, true);
            }
            if self.checkpoints_on() {
                record.compaction.owed = Some(ended.clone());
                // Named on the row too (saved with this record's append), so
                // a restart before the next plain message still owes it.
                record.meta.instructions.checkpoint_owed = Some(ended.id.clone());
            }
            let inner = Arc::clone(self);
            let handle = handle.clone();
            let building = ended.clone();
            tokio::spawn(async move {
                inner.finish_checkpoint(handle, building).await;
            });
        }
        wire.push(if seen {
            updated(&ended)
        } else {
            recorded(&ended)
        });
    }

    /// Builds a completed harness compaction's checkpoint and journals it.
    async fn finish_checkpoint(self: Arc<Self>, handle: ThreadHandle, mut built: CompactionRecord) {
        let Some((checkpoint, covers, supersedes)) =
            self.build_checkpoint(&handle, &built.id).await
        else {
            return;
        };
        built.checkpoint = Some(checkpoint);
        built.covers = Some(covers);
        if supersedes.is_some() {
            built.supersedes = supersedes;
        }
        let mut record = handle.lock().await;
        if record.closed {
            return;
        }
        if let Some(owed) = record.compaction.owed.as_mut()
            && owed.id == built.id
        {
            *owed = built.clone();
        }
        if let Err(error) = self
            .emit(&mut record, Vec::new(), vec![updated(&built)])
            .await
        {
            tracing::warn!(%error, thread = %record.meta.thread_id, "could not record a compaction's checkpoint");
        }
    }

    /// The checkpoint of the thread as its journal stands, with what it
    /// covers and the record it supersedes: this thread's latest visible
    /// one other than `this`, or for a fork's first, its source's latest.
    async fn build_checkpoint(
        &self,
        handle: &ThreadHandle,
        this: &str,
    ) -> Option<(rein_protocol::Checkpoint, CompactionCovers, Option<String>)> {
        let (thread_id, workspace, pr, parent) = {
            let record = handle.lock().await;
            (
                record.meta.thread_id.clone(),
                record.meta.workspace_path.clone(),
                record.pull_request.as_deref().cloned(),
                record
                    .meta
                    .forked_from
                    .as_ref()
                    .map(|forked| forked.thread_id.clone()),
            )
        };
        let events = match self.journal.read_wire_since(&thread_id, 0).await {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, thread = %thread_id, "could not read the journal for a checkpoint");
                return None;
            }
        };
        let history = match self.journaled_history(&thread_id).await {
            Ok(history) => history,
            Err(error) => {
                tracing::warn!(?error, thread = %thread_id, "could not read the history for a checkpoint");
                return None;
            }
        };
        let refs: Vec<HistoryRef> = history
            .iter()
            .enumerate()
            .map(|(index, entry)| HistoryRef {
                item_id: entry.item_id.clone(),
                turn_id: entry.turn_id.clone(),
                position: u32::try_from(index + 1).unwrap_or(u32::MAX),
            })
            .collect();
        let (mut checkpoint, covers) = checkpoint::build(&events, &refs, &workspace);
        checkpoint.workflow =
            crate::compaction::workflow(&workspace, crate::compaction::checkpoint_pr(pr.as_ref()))
                .await;
        let mut supersedes = visible_records(&events)
            .into_iter()
            .rev()
            .find(|record| record.id != this)
            .map(|record| record.id);
        if supersedes.is_none()
            && let Some(parent) = parent
            && let Ok(parent_events) = self.journal.read_wire_since(&parent, 0).await
        {
            supersedes = visible_records(&parent_events)
                .pop()
                .map(|record| record.id);
        }
        Some((checkpoint, covers, supersedes))
    }

    /// Prepares the rein compaction a fresh session that owes the thread's
    /// history starts from (ADR-245): its record and, with the switch on, the
    /// full checkpoint that goes ahead of the history. `turn` is the turn
    /// whose message will carry it, and whether that turn is an overflow
    /// retry. `announce` journals the record now (Compact now) instead of
    /// when the message is accepted.
    pub(super) async fn prepare_fresh_compaction(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        turn: Option<(&TurnId, bool)>,
        announce: bool,
    ) {
        {
            let record = handle.lock().await;
            if record.compaction.fresh.is_some() || !record.needs_history_handoff() {
                return;
            }
        }
        let id = new_id();
        let built = self.build_checkpoint(handle, &id).await;
        let mut record = handle.lock().await;
        if record.closed || record.compaction.fresh.is_some() || !record.needs_history_handoff() {
            return;
        }
        let now = self.now();
        let trigger = fresh_trigger(&record, turn.is_some_and(|(_, recovered)| recovered));
        let (checkpoint, covers, supersedes) = match built {
            Some((checkpoint, covers, supersedes)) => (Some(checkpoint), Some(covers), supersedes),
            None => (None, None, None),
        };
        let fresh = CompactionRecord {
            id,
            thread_id: record.meta.thread_id.clone(),
            supersedes: supersedes.or_else(|| record.compaction.last_id.clone()),
            owner: CompactionOwner::Rein,
            harness: record.meta.harness,
            trigger,
            status: CompactionStatus::Completed,
            turn_id: turn.map(|(turn_id, _)| turn_id.clone()),
            pre_tokens: record.meta.context.as_ref().map(|reading| reading.tokens),
            post_tokens: None,
            covers,
            native_summary: None,
            checkpoint,
            error: None,
            started_at: now,
            ended_at: Some(now),
        };
        let block = if self.checkpoints_on() {
            render::render(&fresh, render::Kind::Full, self.compaction_redactor())
        } else {
            None
        };
        record.compaction.pending_trigger = None;
        record.compaction.owed = None;
        record.meta.instructions.checkpoint_owed = None;
        // The conversation the nudge was for is being replaced (ADR-246).
        record.meta.instructions.nudge_owed = None;
        record.compaction.running = None;
        record.compaction.last_id = Some(fresh.id.clone());
        let mut announced = false;
        if announce {
            match self
                .emit(&mut record, Vec::new(), vec![recorded(&fresh)])
                .await
            {
                Ok(_) => announced = true,
                Err(error) => {
                    tracing::warn!(%error, "could not record a compaction; it is recorded with the next message")
                }
            }
        }
        record.compaction.fresh = Some(FreshCompaction {
            record: fresh,
            block,
            announced,
        });
    }

    /// The message carrying a checkpoint was accepted: a rein compaction is
    /// journaled (unless Compact now already did), a native one's checkpoint
    /// is no longer owed.
    pub(super) async fn checkpoint_delivered(&self, handle: &ThreadHandle, mark: CheckpointMark) {
        let mut record = handle.lock().await;
        if !mark.fresh {
            if record
                .compaction
                .owed
                .as_ref()
                .is_some_and(|owed| owed.id == mark.id)
            {
                record.compaction.owed = None;
            }
            if record.meta.instructions.checkpoint_owed.as_deref() == Some(mark.id.as_str()) {
                record.meta.instructions.checkpoint_owed = None;
                if let Err(error) = self.journal.upsert_thread(&record.meta).await {
                    tracing::warn!(%error, thread = %record.meta.thread_id, "could not record a delivered checkpoint");
                }
            }
            return;
        }
        let Some(fresh) = record
            .compaction
            .fresh
            .take_if(|fresh| fresh.record.id == mark.id)
        else {
            return;
        };
        if fresh.announced || record.closed {
            return;
        }
        if let Err(error) = self
            .emit(&mut record, Vec::new(), vec![recorded(&fresh.record)])
            .await
        {
            tracing::warn!(%error, thread = %record.meta.thread_id, "could not record a compaction");
        }
    }
}

impl Inner {
    /// A checkpoint the row says is owed but this daemon does not hold (it
    /// restarted after the compaction): read back from the journal (ADR-245).
    /// The record must still be this thread's latest visible one; anything
    /// else (a later compaction, a rewind, a record that is gone) means the
    /// debt is moot, and the row forgets it. A record whose checkpoint was
    /// not built before the restart is built now.
    pub(super) async fn restore_owed_checkpoint(&self, handle: &ThreadHandle) {
        let (thread_id, id) = {
            let record = handle.lock().await;
            match (
                record.compaction.owed.is_none(),
                record.meta.instructions.checkpoint_owed.clone(),
            ) {
                (true, Some(id)) => (record.meta.thread_id.clone(), id),
                _ => return,
            }
        };
        let latest = match self.journal.read_wire_since(&thread_id, 0).await {
            Ok(events) => visible_records(&events).pop(),
            Err(error) => {
                // Kept on the row for the next message to try again.
                tracing::warn!(%error, thread = %thread_id, "could not read an owed checkpoint");
                return;
            }
        };
        let mut found = latest.filter(|record| {
            record.id == id
                && record.owner == CompactionOwner::Harness
                && record.status == CompactionStatus::Completed
        });
        if let Some(owed) = found.as_mut()
            && owed.checkpoint.is_none()
            && let Some((checkpoint, covers, _)) = self.build_checkpoint(handle, &owed.id).await
        {
            owed.checkpoint = Some(checkpoint);
            owed.covers = Some(covers);
        }
        let mut record = handle.lock().await;
        if record.closed
            || record.compaction.owed.is_some()
            || record.meta.instructions.checkpoint_owed.as_deref() != Some(id.as_str())
        {
            return;
        }
        match found {
            Some(owed) => record.compaction.owed = Some(owed),
            None => {
                record.meta.instructions.checkpoint_owed = None;
                if let Err(error) = self.journal.upsert_thread(&record.meta).await {
                    tracing::warn!(%error, thread = %thread_id, "could not forget a moot checkpoint");
                }
            }
        }
    }
}

/// What `rein__checkpoint_get` returns.
#[derive(Clone, Debug)]
pub struct CheckpointView {
    /// The record.
    pub record: CompactionRecord,
    /// The full block, as a fresh session would get it.
    pub rendered: Option<String>,
}

/// How far up its fork sources a thread's lineage reaches.
const LINEAGE_DEPTH: usize = 8;

impl ThreadManager {
    /// Applies the machine's Labs switch store for compaction checkpoints.
    pub fn set_compaction_settings(&self, store: Arc<CompactionSettingsStore>) {
        let enabled = store.get().checkpoints;
        if self.inner.compaction_settings.set(store).is_ok() {
            // The switch also runs the recall index (ADR-246).
            self.install_recall(enabled);
        }
    }

    /// The current compaction settings (off when no store is set).
    pub fn compaction_settings(&self) -> rein_protocol::CompactionSettings {
        self.inner
            .compaction_settings
            .get()
            .map(|store| store.get())
            .unwrap_or_default()
    }

    /// Turns compaction checkpoints on or off for this machine.
    pub fn set_compaction_checkpoints(
        &self,
        enabled: bool,
    ) -> Result<rein_protocol::CompactionSettings, String> {
        let store = self
            .inner
            .compaction_settings
            .get()
            .ok_or_else(|| "compaction settings are not available".to_owned())?;
        let saved = store.set_checkpoints(enabled)?;
        self.recall_switched(saved.checkpoints);
        Ok(saved)
    }

    /// Shortens how long a native compaction after a context refusal may
    /// take before the fresh-session fallback (120 s in production).
    #[cfg(test)]
    pub(crate) fn set_overflow_compact_deadline(&self, deadline: std::time::Duration) {
        self.inner.overflow_compact_deadline_ms.store(
            u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            Ordering::SeqCst,
        );
    }

    /// Whether compaction checkpoints are on.
    pub fn compaction_checkpoints_enabled(&self) -> bool {
        self.inner.checkpoints_on()
    }

    /// Compact now (ADR-245). A harness that compacts in place gets a
    /// `/compact <focus>` message, queued like any other (Claude Code takes
    /// it as a prompt; Codex and OpenCode turn it into their own compaction
    /// call). Any other harness gets a rein compaction: the conversation is
    /// replaced, the record is journaled now, and the next message starts a
    /// fresh session with the checkpoint ahead of the recent history.
    pub async fn compact_thread(
        &self,
        thread_id: &ThreadId,
        focus: Option<&str>,
    ) -> Result<CompactionOwner, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let harness = {
            let record = handle.lock().await;
            if record.closed {
                return Err(ManagerError::Conflict(
                    "this thread is closed; reopen it to compact it".into(),
                ));
            }
            record.meta.harness
        };
        let advertised = self.advertised_commands(thread_id);
        if compacts_natively(harness, advertised.as_deref()) {
            self.send_message_with(
                thread_id,
                compact_prompt(focus),
                Vec::new(),
                SendMode::Queue,
                None,
            )
            .await?;
            return Ok(CompactionOwner::Harness);
        }
        let outcome = self.start_fresh(std::slice::from_ref(thread_id)).await;
        if outcome.started.is_empty() {
            return Err(ManagerError::Conflict(
                "the agent is working; compact once its turn ends".into(),
            ));
        }
        {
            let mut record = handle.lock().await;
            record.compaction.pending_trigger = Some(CompactionTrigger::Manual);
            record.compaction.fresh = None;
            record.compaction.conversation_replaced();
        }
        self.inner
            .prepare_fresh_compaction(&handle, None, true)
            .await;
        Ok(CompactionOwner::Rein)
    }

    /// `rein__checkpoint_get` (ADR-245): the record named by `id`, or the
    /// latest, from this thread or the threads it was forked from. A record a
    /// rewind cut away is not found.
    pub async fn checkpoint_get(
        &self,
        thread_id: &ThreadId,
        id: Option<&str>,
    ) -> Result<Option<CheckpointView>, ManagerError> {
        let mut current = Some(thread_id.clone());
        let mut depth = 0;
        while let Some(thread) = current.take() {
            let handle = match self.inner.handle(&thread).await {
                Ok(handle) => handle,
                // A fork's source that is gone ends the lineage.
                Err(_) if depth > 0 => break,
                Err(error) => return Err(error),
            };
            let parent = {
                let record = handle.lock().await;
                record
                    .meta
                    .forked_from
                    .as_ref()
                    .map(|forked| forked.thread_id.clone())
            };
            let events = self
                .inner
                .journal
                .read_wire_since(&thread, 0)
                .await
                .map_err(|error| {
                    ManagerError::Internal(format!("could not read the journal: {error}"))
                })?;
            let records = visible_records(&events);
            let found = match id {
                Some(id) => records.into_iter().find(|record| record.id == id),
                None => records
                    .into_iter()
                    .rev()
                    .find(|record| record.checkpoint.is_some()),
            };
            if let Some(record) = found {
                let rendered = render::render(
                    &record,
                    render::Kind::Full,
                    self.inner.compaction_redactor(),
                );
                return Ok(Some(CheckpointView { record, rendered }));
            }
            depth += 1;
            if depth < LINEAGE_DEPTH {
                current = parent;
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use rein_protocol::{HarnessCommand, ThreadId};

    use super::*;

    fn record(id: &str, to_seq: Option<u64>) -> CompactionRecord {
        CompactionRecord {
            id: id.into(),
            thread_id: ThreadId::new("th"),
            supersedes: None,
            owner: CompactionOwner::Harness,
            harness: HarnessKind::ClaudeCode,
            trigger: CompactionTrigger::Auto,
            status: CompactionStatus::Completed,
            turn_id: None,
            pre_tokens: None,
            post_tokens: None,
            covers: to_seq.map(|to_seq| CompactionCovers {
                from_entry: 1,
                to_entry: 2,
                to_seq,
            }),
            native_summary: None,
            checkpoint: None,
            error: None,
            started_at: Utc::now(),
            ended_at: None,
        }
    }

    fn wire(seq: u64, event: Event) -> WireEvent {
        WireEvent {
            seq,
            thread_id: ThreadId::new("th"),
            event,
        }
    }

    fn user(seq: u64, item_id: &str) -> WireEvent {
        wire(
            seq,
            Event::ItemCompleted {
                thread_id: ThreadId::new("th"),
                turn_id: TurnId::new(format!("turn_{seq}")),
                item: Item::Message {
                    item_id: item_id.into(),
                    role: MessageRole::User,
                    text: "go".into(),
                    attachments: Vec::new(),
                },
                at: None,
            },
        )
    }

    #[test]
    fn a_rewind_hides_the_checkpoints_past_its_point_and_keeps_the_rest() {
        let mut later = record("cp_b", Some(9));
        later.status = CompactionStatus::Running;
        let events = vec![
            user(1, "m1"),
            wire(3, recorded(&record("cp_a", Some(3)))),
            user(5, "m2"),
            wire(7, recorded(&later)),
            wire(9, updated(&record("cp_b", Some(9)))),
            wire(
                10,
                Event::ThreadRewound {
                    thread_id: ThreadId::new("th"),
                    before_item_id: "m2".into(),
                    files_restored: false,
                    restore_id: None,
                    at: Utc::now(),
                },
            ),
        ];
        let visible: Vec<_> = visible_records(&events).into_iter().map(|r| r.id).collect();
        assert_eq!(visible, vec!["cp_a"]);
        // Without the rewind both show, each at its latest version.
        let records = visible_records(&events[..5]);
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].status, CompactionStatus::Completed);
    }

    #[test]
    fn compact_now_maps_per_harness() {
        assert!(compacts_natively(HarnessKind::ClaudeCode, None));
        assert!(compacts_natively(HarnessKind::Codex, None));
        assert!(compacts_natively(HarnessKind::Opencode, None));
        // An ACP agent only with `/compact` advertised.
        assert!(!compacts_natively(HarnessKind::Acp, None));
        let compact = HarnessCommand {
            name: "compact".into(),
            kind: HarnessCommandKind::Command,
            invocation: "/compact".into(),
            description: None,
            argument_hint: None,
        };
        assert!(compacts_natively(
            HarnessKind::Acp,
            Some(std::slice::from_ref(&compact))
        ));
        let skill = HarnessCommand {
            kind: HarnessCommandKind::Skill,
            ..compact
        };
        assert!(!compacts_natively(
            HarnessKind::Antigravity,
            Some(std::slice::from_ref(&skill))
        ));
        assert_eq!(
            compact_prompt(Some("  keep the plan ")),
            "/compact keep the plan"
        );
        assert_eq!(compact_prompt(Some("  ")), "/compact");
        assert_eq!(compact_prompt(None), "/compact");
    }
}
