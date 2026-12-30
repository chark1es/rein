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

use std::collections::{HashMap, HashSet};

use rein_protocol::{
    CompactionCovers, CompactionOwner, CompactionRecord, CompactionStatus, CompactionTrigger,
    HarnessCommandKind, NativeSummary,
};

use super::*;
use crate::compaction::checkpoint::{self, HistoryRef};
use crate::compaction::mask::{mask_all, mask_head};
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

/// Why a harness compaction the agent's session left open ended.
pub(super) const SESSION_ENDED: &str = "the agent's session ended before the compaction finished";

/// Why a harness compaction a daemon restart cut short ended.
pub(super) const DAEMON_RESTARTED: &str = "the daemon restarted while the compaction was running";

/// How long the next plain message waits for a checkpoint still being built
/// in the background before it builds one itself (git has its own bound
/// inside the build).
const BUILD_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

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

/// The turn an event belongs to, for the events that mark a turn's span.
fn event_turn(event: &Event) -> Option<&TurnId> {
    match event {
        Event::TurnStarted { turn_id, .. }
        | Event::TurnCompleted { turn_id, .. }
        | Event::ItemCompleted { turn_id, .. }
        | Event::ToolCall { turn_id, .. } => Some(turn_id),
        _ => None,
    }
}

/// Where a descendant's view of a source thread ends: the last turn it
/// copied, and the person's messages a descendant rewound to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Inherited<'a> {
    /// The last turn the descendant copied, inclusive.
    pub bound: &'a TurnId,
    /// The item ids of the messages a descendant's rewinds cut at.
    pub cuts: &'a [String],
}

/// The records `events` still show, oldest first: the latest version of
/// each, without those a rewind cut away (one whose checkpoint reaches the
/// rewound message, DESIGN §5.7). A record a rewind removed stays removed:
/// a late update of it (a checkpoint built before the rewind) does not bring
/// it back.
pub(crate) fn visible_records(events: &[WireEvent]) -> Vec<CompactionRecord> {
    records_seen(events, None)
}

/// The records of a fork's source as the fork inherited them: those written
/// for the last turn it copied or before the source's next turn started (a
/// compaction between turns covers only what the fork copied), with the
/// source's rewinds up to the end of that turn, and without those reaching a
/// message a descendant rewound to. The source's later work is not the
/// fork's.
pub(crate) fn inherited_records(
    events: &[WireEvent],
    inherited: Inherited<'_>,
) -> Vec<CompactionRecord> {
    records_seen(events, Some(inherited))
}

fn records_seen(events: &[WireEvent], inherited: Option<Inherited<'_>>) -> Vec<CompactionRecord> {
    // Rewinds count up to the end of the copied turn; records up to the
    // start of the source's next turn.
    let boundary = inherited.map(|inherited| bound_seq(events, inherited.bound));
    let next_turn = boundary.map(|boundary| {
        events
            .iter()
            .find(|wire| wire.seq > boundary && matches!(wire.event, Event::TurnStarted { .. }))
            .map_or(u64::MAX, |wire| wire.seq)
    });
    let mut order: Vec<String> = Vec::new();
    let mut records: HashMap<String, (u64, CompactionRecord)> = HashMap::new();
    let mut removed: HashSet<String> = HashSet::new();
    let mut messages: HashMap<&str, u64> = HashMap::new();
    let cut_at = |records: &mut HashMap<String, (u64, CompactionRecord)>,
                  removed: &mut HashSet<String>,
                  cut: u64| {
        records.retain(|id, (seq, record)| {
            let keep = record.covers.map_or(*seq, |covers| covers.to_seq) < cut;
            if !keep {
                removed.insert(id.clone());
            }
            keep
        });
    };
    for wire in events {
        let past = boundary.is_some_and(|boundary| wire.seq > boundary);
        let later = next_turn.is_some_and(|next_turn| wire.seq >= next_turn);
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
                if removed.contains(&record.id) {
                    continue;
                }
                let first = match records.get(&record.id) {
                    Some((seq, _)) => *seq,
                    None => {
                        // The source's later work is not the fork's.
                        let ours = inherited.is_some_and(|inherited| {
                            record.turn_id.as_ref() == Some(inherited.bound)
                        });
                        if later && !ours {
                            continue;
                        }
                        order.push(record.id.clone());
                        wire.seq
                    }
                };
                records.insert(record.id.clone(), (first, (**record).clone()));
            }
            Event::ThreadRewound { before_item_id, .. } if !past => {
                if let Some(cut) = messages.get(before_item_id.as_str()).copied() {
                    cut_at(&mut records, &mut removed, cut);
                }
            }
            _ => {}
        }
    }
    if let Some(inherited) = inherited {
        for cut in inherited.cuts {
            if let Some(cut) = messages.get(cut.as_str()).copied() {
                cut_at(&mut records, &mut removed, cut);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| records.remove(&id).map(|(_, record)| record))
        .collect()
}

// A local debt has no inherited boundary. Only compaction records and
// updates, rewind markers and the prompts they name can change visibility.
const LOCAL_CUT_EVENTS: &[&str] = &[
    "compaction_recorded",
    "compaction_updated",
    "item_completed",
    "thread_rewound",
];

/// The last event of `bound` in `events`: where a fork's copy of them ends.
fn bound_seq(events: &[WireEvent], bound: &TurnId) -> u64 {
    events
        .iter()
        .filter(|wire| event_turn(&wire.event) == Some(bound))
        .map(|wire| wire.seq)
        .max()
        .unwrap_or(0)
}

/// The messages `events` rewound to, oldest first: all of them, or with a
/// `bound`, only the rewinds a fork through that turn inherited.
fn rewind_cuts(events: &[WireEvent], bound: Option<&TurnId>) -> Vec<String> {
    let boundary = bound.map(|bound| bound_seq(events, bound));
    events
        .iter()
        .filter(|wire| boundary.is_none_or(|boundary| wire.seq <= boundary))
        .filter_map(|wire| match &wire.event {
            Event::ThreadRewound { before_item_id, .. } => Some(before_item_id.clone()),
            _ => None,
        })
        .collect()
}

/// The events that end every harness compaction `events` still show
/// running, for a daemon restart: each is stopped now, with the reason. A
/// record is open only in the daemon that saw it start, so after a restart
/// nothing else would ever close it.
pub(super) fn stopped_by_restart(events: &[WireEvent], now: DateTime<Utc>) -> Vec<Event> {
    visible_records(events)
        .into_iter()
        .filter(|record| record.status == CompactionStatus::Running)
        .map(|mut record| {
            record.status = CompactionStatus::Stopped;
            record.error = Some(DAEMON_RESTARTED.to_owned());
            record.ended_at = Some(now);
            updated(&record)
        })
        .collect()
}

/// The latest record that cut the conversation (completed), of `records`.
fn latest_cut(records: Vec<CompactionRecord>) -> Option<CompactionRecord> {
    records
        .into_iter()
        .rev()
        .find(|record| record.status == CompactionStatus::Completed)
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

/// What an advertised `/compact` turn on an ACP agent that reported no
/// compaction of its own ends as, from the turn's end: completed when the
/// turn completed, stopped on a Stop, else failed.
pub(super) fn acp_compact_phase(status: TurnStatus) -> CompactionStatus {
    match status {
        TurnStatus::Completed => CompactionStatus::Completed,
        TurnStatus::Interrupted => CompactionStatus::Stopped,
        TurnStatus::Failed | TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
            CompactionStatus::Failed
        }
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

    /// A native summary as a record keeps it: masked whole (path 9), then
    /// bounded.
    fn kept_summary(&self, summary: NativeSummary) -> Option<NativeSummary> {
        let text = mask_head(&summary.text, self.compaction_redactor(), usize::MAX);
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
        if let Some(building) = self.record_harness_compaction(record, report, now, wire) {
            self.spawn_checkpoint_build(handle, record, building);
        }
    }

    /// The state one harness compaction report changes, with its journal
    /// event in `wire`. Answers the completed record whose checkpoint is
    /// still to be built.
    fn record_harness_compaction(
        &self,
        record: &mut ThreadRecord,
        report: HarnessCompaction,
        now: DateTime<Utc>,
        wire: &mut Vec<Event>,
    ) -> Option<CompactionRecord> {
        let turn = record
            .active
            .as_ref()
            .map(|active| (active.turn_id.clone(), active.dispatch.original_text()));
        if let Some((turn_id, _)) = &turn {
            record.compaction.reported_turn = Some(turn_id.clone());
        }
        if report.phase == CompactionStatus::Running {
            // One record is open at a time, so whatever ends it ends every
            // start. A repeat start of the same turn's compaction (Claude
            // reports Running for each compacting status) is the same
            // operation: it keeps the open record. One open for another turn
            // (or between turns, now inside one) never got its end: it is
            // closed before the new one opens.
            let this_turn = turn.as_ref().map(|(turn_id, _)| turn_id.clone());
            let open_turn = record
                .compaction
                .running
                .as_ref()
                .map(|running| running.turn_id.clone());
            match open_turn {
                Some(open_turn) if open_turn == this_turn => {
                    if let Some(running) = record.compaction.running.as_mut()
                        && report.pre_tokens.is_some()
                        && running.pre_tokens != report.pre_tokens
                    {
                        running.pre_tokens = report.pre_tokens;
                        wire.push(updated(running));
                    }
                    return None;
                }
                Some(_) => wire.extend(self.close_running_compaction(
                    record,
                    CompactionStatus::Failed,
                    Some("another compaction started before this one ended"),
                    now,
                )),
                None => {}
            }
        }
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
            let started = fresh_record(CompactionStatus::Running);
            record.compaction.running = Some(started.clone());
            record.compaction.cut = false;
            wire.push(recorded(&started));
            return None;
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
        ended.error = report
            .error
            .map(|error| mask_all(&error, self.compaction_redactor()));
        ended.ended_at = Some(now);
        record.compaction.last_id = Some(ended.id.clone());
        let cut = std::mem::take(&mut record.compaction.cut);
        let mut building = None;
        if ended.status == CompactionStatus::Completed {
            // Only a compaction that cut the conversation starts a new epoch
            // (the nudge, an owed checkpoint after a restart).
            record.compaction.last_cut = Some(ended.id.clone());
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
            building = Some(ended.clone());
        }
        wire.push(if seen {
            updated(&ended)
        } else {
            recorded(&ended)
        });
        building
    }

    /// Builds a completed harness compaction's checkpoint in the background,
    /// behind a gate the next plain message can wait on.
    fn spawn_checkpoint_build(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        record: &mut ThreadRecord,
        building: CompactionRecord,
    ) {
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let Ok(held) = Arc::clone(&gate).try_lock_owned() else {
            return;
        };
        record.compaction.building = Some((building.id.clone(), gate));
        let rewinds = record.compaction.rewinds;
        let inner = Arc::clone(self);
        let handle = handle.clone();
        tokio::spawn(async move {
            inner.finish_checkpoint(handle, building, rewinds).await;
            drop(held);
        });
    }

    /// Builds a completed harness compaction's checkpoint and journals it.
    async fn finish_checkpoint(
        self: Arc<Self>,
        handle: ThreadHandle,
        mut built: CompactionRecord,
        rewinds: u64,
    ) {
        let Some((checkpoint, covers, supersedes)) =
            self.build_checkpoint(&handle, &built.id).await
        else {
            // The next plain message that owes it builds it again.
            return;
        };
        built.checkpoint = Some(checkpoint);
        built.covers = Some(covers);
        if supersedes.is_some() {
            built.supersedes = supersedes;
        }
        let mut record = handle.lock().await;
        self.publish_checkpoint(&mut record, built, rewinds).await;
    }

    /// Journals a built checkpoint once, and hands it to the owed record. A
    /// rewind since the build started (`rewinds` moved on) means it described
    /// a conversation that is gone: nothing is published.
    pub(super) async fn publish_checkpoint(
        &self,
        record: &mut ThreadRecord,
        built: CompactionRecord,
        rewinds: u64,
    ) {
        if record.closed
            || record.compaction.rewinds != rewinds
            || record.compaction.published.as_deref() == Some(built.id.as_str())
        {
            return;
        }
        if let Some(owed) = record.compaction.owed.as_mut()
            && owed.id == built.id
        {
            *owed = built.clone();
        }
        match self.emit(record, Vec::new(), vec![updated(&built)]).await {
            Ok(_) => record.compaction.published = Some(built.id),
            Err(error) => {
                tracing::warn!(%error, thread = %record.meta.thread_id, "could not record a compaction's checkpoint");
            }
        }
    }

    /// The checkpoint the next plain message owes is there before its slot is
    /// filled (ADR-245): the background build is waited for, within
    /// [`BUILD_WAIT`], and one that failed or is still running then is built
    /// here from the journal (git bounded inside). A queued prompt or
    /// Claude's retry after an overflow never goes out without it.
    pub(super) async fn ensure_owed_checkpoint(&self, handle: &ThreadHandle) {
        let gate = {
            let record = handle.lock().await;
            let Some(owed) = record
                .compaction
                .owed
                .as_ref()
                .filter(|owed| owed.checkpoint.is_none())
            else {
                return;
            };
            record
                .compaction
                .building
                .as_ref()
                .filter(|(id, _)| *id == owed.id)
                .map(|(_, gate)| Arc::clone(gate))
        };
        if let Some(gate) = gate {
            let _ = tokio::time::timeout(BUILD_WAIT, gate.lock()).await;
        }
        let (id, rewinds) = {
            let record = handle.lock().await;
            match record.compaction.owed.as_ref() {
                Some(owed) if owed.checkpoint.is_none() => {
                    (owed.id.clone(), record.compaction.rewinds)
                }
                _ => return,
            }
        };
        let Some((checkpoint, covers, supersedes)) = self.build_checkpoint(handle, &id).await
        else {
            return;
        };
        let mut record = handle.lock().await;
        let Some(mut built) = record
            .compaction
            .owed
            .as_ref()
            .filter(|owed| owed.id == id && owed.checkpoint.is_none())
            .cloned()
        else {
            return;
        };
        built.checkpoint = Some(checkpoint);
        built.covers = Some(covers);
        if supersedes.is_some() {
            built.supersedes = supersedes;
        }
        // Published (or not, after a rewind) once; the slot reads it from
        // the owed record either way.
        let current = record.compaction.rewinds == rewinds;
        if current
            && let Some(owed) = record.compaction.owed.as_mut()
            && owed.id == built.id
        {
            *owed = built.clone();
        }
        self.publish_checkpoint(&mut record, built, rewinds).await;
    }

    /// Ends the harness compaction still running (ADR-245) as `stopped` or
    /// `failed`, so no row says "Compacting…" for good: answers its journal
    /// event for the caller's append.
    pub(super) fn close_running_compaction(
        &self,
        record: &mut ThreadRecord,
        status: CompactionStatus,
        error: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<Event> {
        let mut running = record.compaction.running.take()?;
        running.status = status;
        running.error = error.map(|error| mask_all(error, self.compaction_redactor()));
        running.ended_at = Some(now);
        record.compaction.last_id = Some(running.id.clone());
        record.compaction.cut = false;
        Some(updated(&running))
    }

    /// [`Self::close_running_compaction`], journaled now.
    pub(super) async fn close_running_compaction_now(
        &self,
        record: &mut ThreadRecord,
        status: CompactionStatus,
        error: Option<&str>,
    ) {
        let now = self.now();
        if let Some(event) = self.close_running_compaction(record, status, error, now)
            && let Err(error) = self.emit(record, Vec::new(), vec![event]).await
        {
            tracing::warn!(%error, thread = %record.meta.thread_id, "could not record the end of a compaction");
        }
    }

    /// What a turn's end means for compaction (ADR-245), as events for the
    /// settlement's own append:
    /// - a harness compaction still running in it ends `stopped` (a Stop) or
    ///   `failed`: the harness ended the turn without finishing it;
    /// - an advertised `/compact` on an ACP agent (Antigravity included)
    ///   that reported no compaction of its own is recorded now, completed
    ///   when the turn completed, which starts the new epoch (DL-61) and
    ///   leaves the checkpoint owed (built by the next plain message).
    pub(super) fn end_turn_compaction(
        &self,
        record: &mut ThreadRecord,
        turn_id: &TurnId,
        status: TurnStatus,
        error: Option<&str>,
        now: DateTime<Utc>,
    ) -> Vec<Event> {
        let mut wire = Vec::new();
        let running_here = record.compaction.running.as_ref().is_some_and(|running| {
            running
                .turn_id
                .as_ref()
                .is_none_or(|running_turn| running_turn == turn_id)
        });
        if running_here {
            let (phase, why) = match status {
                TurnStatus::Interrupted => (CompactionStatus::Stopped, None),
                _ => (
                    CompactionStatus::Failed,
                    Some(error.unwrap_or("the turn ended before the compaction finished")),
                ),
            };
            wire.extend(self.close_running_compaction(record, phase, why, now));
        }
        let acp = matches!(
            record.meta.harness,
            HarnessKind::Acp | HarnessKind::Antigravity
        );
        if acp
            && record.compaction.reported_turn.as_ref() != Some(turn_id)
            && record.active.as_ref().is_some_and(|active| {
                active.turn_id == *turn_id
                    && rein_harness::compact_command(&active.dispatch.original_text()).is_some()
            })
            && compacts_natively(
                record.meta.harness,
                self.live_commands(&record.meta.thread_id).as_deref(),
            )
        {
            let phase = acp_compact_phase(status);
            let report = HarnessCompaction {
                trigger: CompactionTrigger::Manual,
                phase,
                pre_tokens: None,
                post_tokens: None,
                native_summary: None,
                error: (phase == CompactionStatus::Failed)
                    .then(|| error.unwrap_or("the agent's /compact failed").to_owned()),
            };
            // No background build from here: the owed checkpoint is built
            // by the next plain message ([`Self::ensure_owed_checkpoint`]).
            let _ = self.record_harness_compaction(record, report, now, &mut wire);
        }
        wire
    }

    /// The commands `thread_id`'s live session last advertised.
    fn live_commands(&self, thread_id: &ThreadId) -> Option<Vec<rein_protocol::HarnessCommand>> {
        self.advertised_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_thread
            .get(thread_id)
            .map(|entry| entry.commands.clone())
    }

    /// The checkpoint of the thread as its journal stands, with what it
    /// covers and the record it supersedes: this thread's latest visible
    /// one other than `this`, or for a fork's first, the latest its source
    /// had when the fork copied it.
    async fn build_checkpoint(
        &self,
        handle: &ThreadHandle,
        this: &str,
    ) -> Option<(rein_protocol::Checkpoint, CompactionCovers, Option<String>)> {
        let (thread_id, workspace, pr) = {
            let record = handle.lock().await;
            (
                record.meta.thread_id.clone(),
                record.meta.workspace_path.clone(),
                record.pull_request.as_deref().cloned(),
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
        let (mut checkpoint, covers) =
            checkpoint::build(&events, &refs, &workspace, self.compaction_redactor());
        checkpoint.workflow =
            crate::compaction::workflow(&workspace, crate::compaction::checkpoint_pr(pr.as_ref()))
                .await;
        // The latest record the thread sees other than `this`: its own, or
        // for a fork's first, what the nearest source holding one passed
        // down (the lookup `checkpoint_get` walks).
        let supersedes = match self
            .lineage_find(&thread_id, Some(&events), |records| {
                records
                    .into_iter()
                    .rev()
                    .find(|record| record.id != this)
                    .map(|record| record.id)
            })
            .await
        {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(?error, thread = %thread_id, "could not read a fork source for a checkpoint");
                None
            }
        };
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
        // A harness compaction the old conversation left running ends here:
        // that conversation is being replaced.
        self.close_running_compaction_now(
            &mut record,
            CompactionStatus::Stopped,
            Some("the conversation was replaced"),
        )
        .await;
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
        record.compaction.building = None;
        record.meta.instructions.checkpoint_owed = None;
        // The conversation the nudge was for is being replaced (ADR-246).
        record.meta.instructions.nudge_owed = None;
        record.compaction.last_id = Some(fresh.id.clone());
        record.compaction.last_cut = Some(fresh.id.clone());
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
    /// The record must still be this thread's latest visible completed one;
    /// anything else (a later compaction that cut the conversation, a
    /// rewind, a record that is gone) means the debt is moot, and the row
    /// forgets it. A failed or stopped attempt after it changes nothing: it
    /// cut nothing. A record whose checkpoint was not built before the
    /// restart is built by [`Self::ensure_owed_checkpoint`].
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
        let latest = match self
            .journal
            .read_wire_of_types(&thread_id, LOCAL_CUT_EVENTS)
            .await
        {
            Ok(events) => latest_cut(visible_records(&events)),
            Err(error) => {
                // Kept on the row for the next message to try again.
                tracing::warn!(%error, thread = %thread_id, "could not read an owed checkpoint");
                return;
            }
        };
        let found =
            latest.filter(|record| record.id == id && record.owner == CompactionOwner::Harness);
        let mut record = handle.lock().await;
        if record.closed
            || record.compaction.owed.is_some()
            || record.meta.instructions.checkpoint_owed.as_deref() != Some(id.as_str())
        {
            return;
        }
        match found {
            Some(owed) => {
                if owed.checkpoint.is_some() {
                    record.compaction.published = Some(owed.id.clone());
                }
                record.compaction.owed = Some(owed);
            }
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

/// Whether `events` hold any event of `turn`.
fn holds_turn(events: &[WireEvent], turn: &TurnId) -> bool {
    events
        .iter()
        .any(|wire| event_turn(&wire.event) == Some(turn))
}

impl Inner {
    /// The one walk of a thread's lineage (ADR-245), for `checkpoint_get`
    /// and a fork's supersedes: `thread_id`, then the threads it was forked
    /// from, nearest first (at most [`LINEAGE_DEPTH`]), answering the first
    /// thing `pick` finds in a thread's records as `thread_id` sees them.
    ///
    /// - The thread itself: every record still visible.
    /// - A source: only what was inherited ([`inherited_records`]), up to the
    ///   narrowest boundary the walk has met. A fork copies its source's turn
    ///   ids, so a fork of a fork that copied less than its own source ends,
    ///   on every ancestor that holds its boundary turn, at that turn and not
    ///   at the wider fork point between them; an ancestor without that turn
    ///   (it is a later turn of the fork in between) ends at that fork's own
    ///   point.
    /// - Every descendant's rewinds, up to its boundary, cut what it
    ///   inherited.
    ///
    /// `first` is the starting thread's journal when the caller already
    /// read it. A source that is gone ends the lineage.
    pub(super) async fn lineage_find<T>(
        &self,
        thread_id: &ThreadId,
        first: Option<&[WireEvent]>,
        mut pick: impl FnMut(Vec<CompactionRecord>) -> Option<T> + Send,
    ) -> Result<Option<T>, ManagerError> {
        let mut first = first;
        let mut current: Option<(ThreadId, Option<TurnId>)> = Some((thread_id.clone(), None));
        // The narrowest boundary met so far, as a turn id the ancestors that
        // copied it share.
        let mut narrowest: Option<TurnId> = None;
        let mut cuts: Vec<String> = Vec::new();
        let mut seen: HashSet<ThreadId> = HashSet::new();
        while let Some((thread, fork_turn)) = current.take() {
            let depth = seen.len();
            if !seen.insert(thread.clone()) {
                break;
            }
            let handle = match self.handle(&thread).await {
                Ok(handle) => handle,
                Err(_) if depth > 0 => break,
                Err(error) => return Err(error),
            };
            let parent = {
                let record = handle.lock().await;
                record
                    .meta
                    .forked_from
                    .as_ref()
                    .map(|forked| (forked.thread_id.clone(), forked.turn_id.clone()))
            };
            let read;
            let events: &[WireEvent] = match first.take() {
                Some(events) => events,
                None => {
                    read = self
                        .journal
                        .read_wire_since(&thread, 0)
                        .await
                        .map_err(|error| {
                            ManagerError::Internal(format!("could not read the journal: {error}"))
                        })?;
                    &read
                }
            };
            let bound = fork_turn.map(|fork_turn| match &narrowest {
                Some(narrow) if holds_turn(events, narrow) => narrow.clone(),
                _ => fork_turn,
            });
            let records = match &bound {
                None => visible_records(events),
                Some(bound) => inherited_records(events, Inherited { bound, cuts: &cuts }),
            };
            if let Some(found) = pick(records) {
                return Ok(Some(found));
            }
            // This thread's own rewinds cut what it inherited too.
            cuts.extend(rewind_cuts(events, bound.as_ref()));
            narrowest = bound;
            if seen.len() < LINEAGE_DEPTH {
                current = parent.map(|(parent, turn)| (parent, Some(turn)));
            }
        }
        Ok(None)
    }
}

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
            // A compaction the old conversation left running ends with it.
            self.inner
                .close_running_compaction_now(
                    &mut record,
                    CompactionStatus::Stopped,
                    Some("the conversation was replaced"),
                )
                .await;
            record.compaction.conversation_replaced();
        }
        self.inner
            .prepare_fresh_compaction(&handle, None, true)
            .await;
        Ok(CompactionOwner::Rein)
    }

    /// `rein__checkpoint_get` (ADR-245): the record named by `id`, or the
    /// latest, from this thread or the threads it was forked from. A record a
    /// rewind cut away is not found, and a fork sees of its source only what
    /// it inherited: records up to the turn it copied, without those reaching
    /// a message the fork (or a fork between) rewound to.
    pub async fn checkpoint_get(
        &self,
        thread_id: &ThreadId,
        id: Option<&str>,
    ) -> Result<Option<CheckpointView>, ManagerError> {
        let found = self
            .inner
            .lineage_find(thread_id, None, |records| match id {
                Some(id) => records.into_iter().find(|record| record.id == id),
                None => records
                    .into_iter()
                    .rev()
                    .find(|record| record.checkpoint.is_some()),
            })
            .await?;
        Ok(found.map(|record| {
            let rendered = render::render(
                &record,
                render::Kind::Full,
                self.inner.compaction_redactor(),
            );
            CheckpointView { record, rendered }
        }))
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use rein_protocol::{HarnessCommand, ThreadId, TurnId, TurnStatus};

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

    #[tokio::test]
    async fn local_cut_query_matches_full_replay_after_a_late_update() {
        use crate::journal::{Journal, SqliteJournal};
        let journal = SqliteJournal::in_memory().await.unwrap();
        let id = ThreadId::new("th");
        let events = [
            started(1, "turn_1").event,
            recorded(&record("kept", None)),
            user(3, "edit").event,
            recorded(&record("cut", None)),
            rewound(5, "edit").event,
            updated(&record("cut", None)),
        ];
        journal.append_wire(&id, &events).await.unwrap();
        let all = journal.read_wire_since(&id, 0).await.unwrap();
        let cuts = journal
            .read_wire_of_types(&id, LOCAL_CUT_EVENTS)
            .await
            .unwrap();
        assert!(cuts.len() < all.len());
        assert_eq!(visible_records(&cuts), visible_records(&all));
        assert_eq!(latest_cut(visible_records(&cuts)).unwrap().id, "kept");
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

    fn rewound(seq: u64, item: &str) -> WireEvent {
        wire(
            seq,
            Event::ThreadRewound {
                thread_id: ThreadId::new("th"),
                before_item_id: item.into(),
                files_restored: false,
                restore_id: None,
                at: Utc::now(),
            },
        )
    }

    fn started(seq: u64, turn: &str) -> WireEvent {
        wire(
            seq,
            Event::TurnStarted {
                thread_id: ThreadId::new("th"),
                turn_id: TurnId::new(turn),
                started_at: Utc::now(),
                harness: None,
            },
        )
    }

    /// A checkpoint built before a rewind and journaled after it does not
    /// bring the removed record back (replayed, or after a restart).
    #[test]
    fn a_late_update_does_not_bring_back_a_record_a_rewind_removed() {
        let events = vec![
            user(1, "m1"),
            user(3, "m2"),
            wire(4, recorded(&record("cp_b", None))),
            rewound(5, "m2"),
            wire(6, updated(&record("cp_b", Some(4)))),
        ];
        assert!(visible_records(&events).is_empty());
        // Without the rewind, the update lands as usual.
        let kept = visible_records(&[events[0].clone(), events[2].clone(), events[4].clone()]);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].covers.is_some());
    }

    /// A fork sees of its source the records up to the source's next turn
    /// (and any written for the turn it copied), never the source's later
    /// work; the source's later rewinds do not reach it, the fork's own do.
    #[test]
    fn a_fork_inherits_records_up_to_the_sources_next_turn() {
        let mut late = record("cp_late", None);
        late.turn_id = Some(TurnId::new("turn_2"));
        let events = vec![
            started(1, "turn_2"),
            user(2, "m1"),
            // Between turns, before the source went on: the fork's too.
            wire(3, recorded(&record("cp_a", Some(2)))),
            started(4, "turn_5"),
            user(5, "m5"),
            // The source's work after the fork point.
            wire(6, recorded(&record("cp_b", Some(5)))),
            // Written late for the turn the fork copied.
            wire(7, recorded(&late)),
            // The source rewinds after the fork: not the fork's rewind.
            rewound(8, "m1"),
        ];
        let bound = TurnId::new("turn_2");
        let ids = |records: Vec<CompactionRecord>| -> Vec<String> {
            records.into_iter().map(|record| record.id).collect()
        };
        assert_eq!(
            ids(inherited_records(
                &events,
                Inherited {
                    bound: &bound,
                    cuts: &[]
                }
            )),
            vec!["cp_a", "cp_late"]
        );
        // The source itself shows none of them after its own rewind.
        assert!(visible_records(&events).is_empty());
        // The fork rewound to m1: what reaches it is gone for the fork too.
        let cuts = vec!["m1".to_owned()];
        assert!(
            inherited_records(
                &events,
                Inherited {
                    bound: &bound,
                    cuts: &cuts
                }
            )
            .is_empty()
        );
        // Only rewinds up to the copied turn's end are inherited.
        assert!(rewind_cuts(&events, Some(&bound)).is_empty());
        assert_eq!(rewind_cuts(&events, None), vec!["m1"]);
    }

    /// A failed or stopped attempt cut nothing: the completed one before it
    /// is still the latest cut (what an owed checkpoint is checked against).
    #[test]
    fn a_failed_attempt_after_a_cut_leaves_it_the_latest_cut() {
        let mut failed = record("cp_f", None);
        failed.status = CompactionStatus::Failed;
        let mut stopped = record("cp_s", None);
        stopped.status = CompactionStatus::Stopped;
        let events = vec![
            wire(1, recorded(&record("cp_a", Some(1)))),
            wire(2, recorded(&failed)),
            wire(3, recorded(&stopped)),
        ];
        assert_eq!(
            latest_cut(visible_records(&events)).map(|record| record.id),
            Some("cp_a".to_owned())
        );
    }

    /// A compaction between turns leaves the turn out of the wire, as the
    /// binding says (`turn_id?`), instead of sending `null`.
    #[test]
    fn a_record_between_turns_leaves_the_turn_out_of_the_wire() {
        for event in [
            recorded(&record("cp_x", None)),
            updated(&record("cp_x", None)),
        ] {
            let value = serde_json::to_value(&event).unwrap();
            assert!(value.get("turn_id").is_none(), "{value}");
        }
        let mut in_turn = record("cp_y", None);
        in_turn.turn_id = Some(TurnId::new("turn_1"));
        let value = serde_json::to_value(recorded(&in_turn)).unwrap();
        assert_eq!(value["turn_id"], "turn_1");
    }

    #[test]
    fn an_acp_compact_turn_ends_as_its_turn_did() {
        assert_eq!(
            acp_compact_phase(TurnStatus::Completed),
            CompactionStatus::Completed
        );
        assert_eq!(
            acp_compact_phase(TurnStatus::Interrupted),
            CompactionStatus::Stopped
        );
        assert_eq!(
            acp_compact_phase(TurnStatus::Failed),
            CompactionStatus::Failed
        );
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
