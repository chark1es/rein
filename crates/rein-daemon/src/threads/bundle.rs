//! The turn-channel bundle (ADR-243, DESIGN §6.4).
//!
//! Everything rein adds to a conversation that is not the person's own
//! text travels in one place, the same way on every harness: in front of a
//! **plain** prompt (never a steer, never a `/` command, which wait for the
//! next plain one). The slots, in order:
//!
//! ```text
//! instruction slot   <rein_instructions_update> | <rein_instructions> | nothing
//! <rein_memory_update>        withdrawals and replacements
//! <rein_memory tier="core">   first plain prompt of each session key
//! <rein_memory tier="index">  first plain prompt of each session key
//! <rein_checkpoint>           after a compaction (compaction checkpoints)
//! <rein_note>                 the memory nudge
//! [handoff history]           ADR-177, when a fresh session owes it
//! <rein_memory tier="relevant">  per prompt
//! the person's text, unchanged
//! ```
//!
//! The instruction slot is decided **only** from the live session's own
//! `instruction_channel_applied()` and the conversation's delivery record
//! ([`crate::instructions::decide`]): an adapter that gains a channel
//! changes nothing here. It may fire on any plain prompt (a layer edited
//! mid-session reaches a channel-less session on its next message). Every
//! block opens with its fixed framing sentence (DL-47), and the journal keeps
//! the person's text as written (the ADR-087 seam).
//!
//! This module also owns how a compaction and a Claude Code spawn change
//! what a conversation is known to hold (DL-61, DL-62), and the threads side
//! of "Start them fresh".

use chrono::{DateTime, Utc};
use rein_protocol::{MemoryDeliveryThread, MemoryStartedFresh};

use super::*;
use crate::instructions::{Composed, InstructionDelivery};
use crate::memory::MemorySlots;

/// What one plain prompt carries in front of the person's text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Bundle {
    /// `<rein_instructions_update>` or `<rein_instructions>`.
    pub(super) instructions: Option<String>,
    /// The memory slots, when they passed the pre-send check.
    pub(super) memory: Option<MemorySlots>,
    /// `<rein_checkpoint>`: filled by compaction checkpoints.
    pub(super) checkpoint: Option<String>,
    /// `<rein_note>`: filled by the memory nudge.
    pub(super) note: Option<String>,
}

impl Bundle {
    /// The text the harness receives: the session slots, then a handoff
    /// that went inline (`history`, already ending with its request lead),
    /// then the relevant tier, then the person's text exactly as written.
    pub(super) fn apply(&self, text: &str, history: Option<&str>) -> String {
        let memory = self.memory.as_ref();
        let mut tail = text.to_owned();
        if let Some(relevant) = memory.and_then(|slots| slots.relevant.as_deref()) {
            tail = rein_memory::render::with_prompt(relevant, &tail);
        }
        if let Some(history) = history {
            tail = crate::handoff::with_request(history, &tail);
        }
        let head: Vec<&str> = [
            self.instructions.as_deref(),
            memory.and_then(|slots| slots.update.as_deref()),
            memory.and_then(|slots| slots.core.as_deref()),
            memory.and_then(|slots| slots.index.as_deref()),
            self.checkpoint.as_deref(),
            self.note.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if head.is_empty() {
            tail
        } else {
            rein_memory::render::with_prompt(&head.join("\n\n"), &tail)
        }
    }
}

/// Whether a prompt is plain: a `/` command is the harness's, never the
/// model's, so it carries no bundle.
pub(super) fn is_plain(text: &str) -> bool {
    !text.trim_start().starts_with('/')
}

/// The instruction slot of the next plain prompt (DESIGN §6.4 rules a–c),
/// from the live session's own answer and the conversation's record, for a
/// harness whose display guidance reaches it through MCP.
#[cfg(test)]
pub(super) fn instruction_slot(
    delivery: &InstructionDelivery,
    applied: bool,
    current: &Composed,
    session_key: &str,
) -> Option<String> {
    instruction_slot_for(delivery, applied, current, session_key, false)
}

/// [`instruction_slot`] for a session of a known harness: a Claude Code
/// session whose instructions file failed has no other route for rein core
/// (its MCP hub sends the intro alone), so the block goes even when it
/// carries rein core alone ([`crate::instructions::decide_for`]).
pub(super) fn instruction_slot_for(
    delivery: &InstructionDelivery,
    applied: bool,
    current: &Composed,
    session_key: &str,
    claude: bool,
) -> Option<String> {
    crate::instructions::decide_for(delivery, applied, current, session_key, claude && !applied)
        .map(|prefix| crate::instructions::prefix_text(prefix, current))
}

/// The checkpoint slot (ADR-245), with the mark its acceptance records.
///
/// - A `/` command carries nothing and takes nothing: a fresh session's
///   checkpoint (and the history behind it) and an owed one wait for the
///   next plain prompt.
/// - A fresh session that owes the thread's history is a rein compaction:
///   its full checkpoint goes ahead of the history (with the switch `on`),
///   and its record is journaled once the message is accepted.
/// - After a native compaction, the next plain message carries the
///   checkpoint it owes: a delta of what the harness's summary left out, or
///   the full checkpoint when none was visible. One still being built is
///   left owed ([`Inner::ensure_owed_checkpoint`] waits for it first).
/// - A debt is paid without a block when there is nothing left to say, or
///   when the switch was turned off since (the row's debt included): a
///   stale checkpoint never lands hours later.
pub(super) fn checkpoint_slot(
    record: &ThreadRecord,
    plain: bool,
    on: bool,
    redactor: Option<&crate::mcp_server::Redactor>,
) -> (Option<String>, Option<checkpoints::CheckpointMark>) {
    if !plain {
        return (None, None);
    }
    if let Some(fresh) = record
        .compaction
        .fresh
        .as_ref()
        .filter(|_| record.needs_history_handoff())
    {
        let mark = checkpoints::CheckpointMark {
            id: fresh.record.id.clone(),
            fresh: true,
        };
        return (fresh.block.clone().filter(|_| on), Some(mark));
    }
    let paid = |id: &str| {
        Some(checkpoints::CheckpointMark {
            id: id.to_owned(),
            fresh: false,
        })
    };
    let Some(owed) = record.compaction.owed.as_ref() else {
        // A debt only the row names (a restart) is read back while the
        // switch is on; with it off, this prompt pays it.
        return match record.meta.instructions.checkpoint_owed.as_deref() {
            Some(id) if !on => (None, paid(id)),
            _ => (None, None),
        };
    };
    if !on {
        return (None, paid(&owed.id));
    }
    if owed.checkpoint.is_none() {
        return (None, None);
    }
    let kind = crate::compaction::render::kind_for(owed);
    (
        crate::compaction::render::render(owed, kind, redactor),
        paid(&owed.id),
    )
}

/// The note slot: the memory nudge (ADR-246), with the compaction epoch its
/// delivery marks. Only plain prompts ask.
pub(super) fn note_slot(record: &ThreadRecord, memory_on: bool) -> Option<(String, u64)> {
    super::nudge::note_slot(record, memory_on)
}

/// The harness compacted the conversation (any harness, auto or manual):
/// memory session keys move on, so the core tier and the title index are
/// sent again (`memory_epoch`); Claude re-records its prompt from the
/// running process's launch text (VT-12, DL-62); and anything sent in-band
/// may be gone (DL-61).
pub(super) fn compacted(record: &mut ThreadRecord, live: bool) {
    record.memory_epoch += 1;
    let delivery = &mut record.meta.instructions;
    if live {
        delivery.compacted();
        if delivery.launch_fp.is_some() {
            delivery.snapshot_fp = delivery.launch_fp.clone();
        }
    }
    // An in-band block may be gone (DL-61): the next plain prompt sends it
    // again; a record that never held one is left to rule (c).
    delivery.history_cut();
    // A nudge owed before this compaction is moot (ADR-246, F24).
    delivery.nudge_owed = None;
}

/// What a native fork starts with: the source conversation's record, since
/// the fork continues that provider conversation (its recorded prompt, what
/// it was given in-band, when it started, `snapshot_off`). What belongs to
/// the source's running process (its launch, an update sent in one of its
/// session keys) does not carry over.
pub(super) fn forked_delivery(source: &InstructionDelivery) -> InstructionDelivery {
    InstructionDelivery {
        launch_fp: None,
        update_sent: None,
        // A block the source's process holds unsent is its own.
        staged_fp: None,
        staged_launch: None,
        // The fork sets its own copy of the source's deliveries.
        memory_inherit: None,
        // The source's own journal holds the record, and the fork's first
        // compaction supersedes it (ADR-245); a nudge is the source's.
        checkpoint_owed: None,
        nudge_owed: None,
        ..source.clone()
    }
}

/// Whether a Claude Code spawn that resumes a conversation should ask for
/// `--system-prompt-snapshot off` (ADR-243): always once a spawn of the
/// conversation used it (a spawn without it goes back to the first
/// request's prompt, VT-1), else when the prompt its record holds is not the
/// current one (an unknown record counts only for a meaningful block).
pub(super) fn wants_snapshot_off(delivery: &InstructionDelivery, current: &Composed) -> bool {
    if delivery.snapshot_off {
        return true;
    }
    match delivery
        .snapshot_fp
        .as_ref()
        .or(delivery.effective_fp.as_ref())
    {
        Some(recorded) => *recorded != current.fp,
        None => current.meaningful,
    }
}

/// What a spawn told the delivery record.
#[derive(Clone, Copy, Debug)]
pub(super) struct Launch<'a> {
    /// The block handed to the session, when there was one.
    pub fp: Option<&'a str>,
    /// The live session took it through its own channel.
    pub applied: bool,
    /// The spawn opened a new provider conversation.
    pub fresh: bool,
    /// The session's channel replaced what its conversation held
    /// (`HarnessSession::instruction_channel_replaces`, ADR-244).
    pub replaces: bool,
    /// The channel carries the launch block only with the first turn that
    /// takes a set (`HarnessSession::instruction_channel_staged`, Codex):
    /// nothing counts as delivered until the adapter reports that turn
    /// accepted (council A5).
    pub staged: bool,
    /// Claude Code ran with `--system-prompt-snapshot off` (ADR-243).
    pub snapshot_off: bool,
}

/// Records a spawn on the conversation's delivery record: one place for
/// both ways a resumed conversation can end up on the launch block.
///
/// - Every harness but Claude Code: a channel that replaces what the
///   conversation held (ADR-244) leaves a resumed conversation on the launch
///   block, as a fresh one is. A block a message gave it that is not the
///   launch block is still in its history, later than the launch marker
///   (or with no marker at all), so the next plain message says which block
///   is current ([`InstructionDelivery::launched`]).
/// - Claude Code: its resumed conversation replays the prompt its first
///   request recorded unless the spawn used snapshot-off (ADR-243, DL-62),
///   which [`snapshot_launched`] decides from the record as it was before
///   this launch. Its `replaces` is always `false`.
pub(super) fn record_launch(delivery: &mut InstructionDelivery, claude: bool, launch: Launch<'_>) {
    if claude {
        delivery.launched(launch.fp, launch.applied, launch.fresh);
        snapshot_launched(delivery, launch.fresh, launch.snapshot_off);
    } else if launch.staged {
        // Codex: the launch block lands with the first turn Codex accepts
        // (`InstructionDelivery::reported`), as it would have here.
        delivery.launched_staged(launch.fp, launch.applied, launch.fresh || launch.replaces);
    } else {
        delivery.launched(launch.fp, launch.applied, launch.fresh || launch.replaces);
    }
}

/// What a Claude Code spawn means for the prompt its conversation runs on
/// (DL-62). `launch_fp` is already recorded for this launch.
///
/// - A fresh conversation records the launch block at its first request.
/// - A spawn with snapshot-off runs on the launch block, and every later
///   spawn of the conversation must ask for it too.
/// - A spawn without it (an older CLI, or one downgraded after snapshot-off
///   was used) runs on the record: the in-band update fires when that is
///   not the current block.
pub(super) fn snapshot_launched(
    delivery: &mut InstructionDelivery,
    fresh: bool,
    snapshot_off: bool,
) {
    if fresh {
        delivery.snapshot_fp = delivery.effective_fp.clone();
        return;
    }
    if delivery.snapshot_fp.is_none() && !delivery.snapshot_off {
        // A conversation from before ADR-243 held its record here. Once a
        // spawn used snapshot-off, `effective_fp` is that launch's block, not
        // the record: an unknown record stays unknown until a real one is
        // established (a compaction).
        delivery.snapshot_fp = delivery.effective_fp.clone();
    }
    if snapshot_off {
        delivery.snapshot_off = true;
        delivery.effective_fp = delivery.launch_fp.clone();
    } else {
        delivery.effective_fp = delivery.snapshot_fp.clone();
    }
}

impl ThreadManager {
    /// The live threads whose current conversation was shown a note, from
    /// the store's `(thread, last shown)` pairs: threads that are closed, or
    /// that were shown it only in a conversation they have since replaced,
    /// are left out.
    pub async fn memory_holders(
        &self,
        shown: Vec<(ThreadId, DateTime<Utc>)>,
    ) -> Vec<MemoryDeliveryThread> {
        let mut out = Vec::new();
        for (thread_id, at) in shown {
            let Ok(handle) = self.inner.handle(&thread_id).await else {
                continue;
            };
            let record = handle.lock().await;
            if record.closed {
                continue;
            }
            if record
                .meta
                .instructions
                .conversation_since
                .is_some_and(|since| at < since)
            {
                continue;
            }
            out.push(MemoryDeliveryThread {
                thread_id,
                title: record.meta.title.clone(),
                at,
                working: record.active.is_some(),
            });
        }
        out
    }

    /// Start them fresh (ADR-243): each idle thread's next turn starts a new
    /// provider conversation, handed the visible history through the
    /// ADR-177 handoff, so what a note put in the old one is gone. A live
    /// session is ended now. A working, closed or unknown thread is skipped.
    pub async fn start_fresh(&self, thread_ids: &[ThreadId]) -> MemoryStartedFresh {
        let mut started = Vec::new();
        let mut skipped = Vec::new();
        for thread_id in thread_ids {
            let Ok(handle) = self.inner.handle(thread_id).await else {
                skipped.push(thread_id.clone());
                continue;
            };
            let detached = {
                let mut record = handle.lock().await;
                if record.closed
                    || record.active.is_some()
                    || matches!(record.session, SessionSlot::Starting(_))
                {
                    skipped.push(thread_id.clone());
                    continue;
                }
                let generation = record.session.generation();
                let previous = record.meta.clone();
                record.meta.resume_id = None;
                record.meta.agent_fingerprint = None;
                record.meta.handoff_pending = true;
                if matches!(
                    record.meta.pending_rewind,
                    Some(rein_protocol::PendingRewind::Native { .. })
                ) {
                    record.meta.pending_rewind = Some(rein_protocol::PendingRewind::Handoff);
                }
                if let Some(imported) = record.meta.imported.as_mut() {
                    imported.native_resume = false;
                }
                if let Some(forked) = record.meta.forked_from.as_mut() {
                    forked.native_fork = false;
                }
                record.meta.instructions.conversation_replaced();
                if let Err(error) = self.inner.journal.upsert_thread(&record.meta).await {
                    tracing::warn!(%thread_id, %error, "could not start a thread fresh");
                    record.meta = previous;
                    skipped.push(thread_id.clone());
                    continue;
                }
                started.push(thread_id.clone());
                generation.and_then(|generation| record.detach_session(generation))
            };
            if let Some(session) = detached
                && let Err(error) = session.lock().await.shutdown().await
            {
                tracing::warn!(%thread_id, %error, "harness shutdown for Start them fresh failed");
            }
        }
        MemoryStartedFresh { started, skipped }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instructions::{ComposeInput, InstructionsVia, compose};
    use rein_memory::layers::{LayerId, LayerRow};

    fn composed(global: Option<&str>) -> Composed {
        let row = global.map(|body| LayerRow {
            id: LayerId::Global,
            body: body.into(),
            inherit_global: true,
            local_only: false,
            revision: 1,
            content_hash: String::new(),
            updated_at: Utc::now(),
            updated_by: "p".into(),
        });
        compose(&ComposeInput {
            global: row.as_ref(),
            ..ComposeInput::default()
        })
    }

    fn slots() -> MemorySlots {
        MemorySlots {
            update: Some("<rein_memory_update>u</rein_memory_update>".into()),
            core: Some("<rein_memory tier=\"core\">c</rein_memory>".into()),
            index: Some("<rein_memory tier=\"index\">i</rein_memory>".into()),
            relevant: Some("<rein_memory tier=\"relevant\">r</rein_memory>".into()),
        }
    }

    #[test]
    fn the_slots_go_in_order_and_the_persons_text_last_and_unchanged() {
        let bundle = Bundle {
            instructions: Some("<rein_instructions>x</rein_instructions>".into()),
            memory: Some(slots()),
            checkpoint: Some("<rein_checkpoint>k</rein_checkpoint>".into()),
            note: Some("<rein_note>n</rein_note>".into()),
        };
        let text = "  Fix the build\n\nthanks ";
        let sent = bundle.apply(text, Some("History…\nMy next message:\n"));
        let at = |needle: &str| {
            sent.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {sent}"))
        };
        let order = [
            at("<rein_instructions>"),
            at("<rein_memory_update>"),
            at("tier=\"core\""),
            at("tier=\"index\""),
            at("<rein_checkpoint>"),
            at("<rein_note>"),
            at("History…"),
            at("tier=\"relevant\""),
            at("Fix the build"),
        ];
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{sent}");
        assert!(sent.ends_with(text));
        assert_eq!(Bundle::default().apply(text, None), text);
    }

    /// Steers never reach `deliver` (they go to the session's steer path
    /// with the person's text); the e2e steer tests prove it. A `/` command
    /// does reach it and is not plain.
    #[test]
    fn a_slash_command_is_not_plain() {
        assert!(!is_plain("/goal ship it"));
        assert!(!is_plain("  /compact"));
        assert!(is_plain("fix /tmp handling"));
    }

    #[test]
    fn the_live_session_alone_decides_the_instruction_slot() {
        let layer = composed(Some("Use pnpm."));
        let mut delivery = InstructionDelivery::default();
        delivery.launched(Some(&layer.fp), true, true);
        // A session whose channel took this very block: nothing.
        assert_eq!(instruction_slot(&delivery, true, &layer, "k"), None);
        // The same record, but this session has no channel: the block goes
        // in the message.
        let fallback =
            instruction_slot(&InstructionDelivery::default(), false, &layer, "k").unwrap();
        assert!(fallback.starts_with("<rein_instructions>\n"), "{fallback}");
        assert!(fallback.contains(crate::instructions::core_text::FALLBACK_FRAMING));
        // No channel, empty layers, memory off: nothing at all.
        assert_eq!(
            instruction_slot(&InstructionDelivery::default(), false, &composed(None), "k"),
            None
        );
    }

    #[test]
    fn a_compaction_re_sends_an_in_band_block_and_nothing_else() {
        let layer = composed(Some("Use pnpm."));
        let mut delivery = InstructionDelivery::default();
        delivery.delivered(&layer.fp, "k1", false);
        assert_eq!(instruction_slot(&delivery, false, &layer, "k1"), None);
        delivery.history_cut();
        let again = instruction_slot(&delivery, false, &layer, "k2").unwrap();
        assert!(again.starts_with("<rein_instructions_update"), "{again}");
        assert!(again.contains("Use pnpm."));
        delivery.delivered(&layer.fp, "k2", false);
        assert_eq!(instruction_slot(&delivery, false, &layer, "k2"), None);
        // A record that never held an in-band block is left to rule (c).
        let mut never = InstructionDelivery::default();
        never.history_cut();
        assert_eq!(never.fallback_sent_fp, None);
    }

    #[test]
    fn snapshot_off_is_asked_for_when_the_record_differs_and_then_on_every_spawn() {
        let x = composed(Some("X"));
        let y = composed(Some("Y"));
        let mut delivery = InstructionDelivery::default();
        // A fresh conversation at X.
        delivery.launched(Some(&x.fp), true, true);
        snapshot_launched(&mut delivery, true, false);
        assert_eq!(delivery.snapshot_fp.as_deref(), Some(x.fp.as_str()));
        assert!(!wants_snapshot_off(&delivery, &x));
        assert!(wants_snapshot_off(&delivery, &y));
        // Resumed at Y with the flag: the conversation runs on Y.
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, true);
        assert!(delivery.snapshot_off);
        assert_eq!(delivery.effective_fp.as_deref(), Some(y.fp.as_str()));
        assert_eq!(instruction_slot(&delivery, true, &y, "k"), None);
        // Every later spawn asks for it, even with an unchanged block.
        assert!(wants_snapshot_off(&delivery, &y));
        // A spawn that could not pass it (a downgraded CLI) runs on the
        // first request's record again, so the update fires.
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, false);
        assert_eq!(delivery.effective_fp.as_deref(), Some(x.fp.as_str()));
        assert!(instruction_slot(&delivery, true, &y, "k2").is_some());
    }

    #[test]
    fn a_replacing_channel_puts_a_resumed_conversation_on_the_launch_block() {
        let x = composed(Some("X"));
        let y = composed(Some("Y"));
        fn launch(fp: &str, fresh: bool, replaces: bool) -> Launch<'_> {
            Launch {
                fp: Some(fp),
                applied: true,
                fresh,
                replaces,
                staged: false,
                snapshot_off: false,
            }
        }
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, launch(&x.fp, true, true));
        assert_eq!(delivery.effective_fp.as_deref(), Some(x.fp.as_str()));
        // Resumed at Y through a channel that replaces: nothing in-band.
        record_launch(&mut delivery, false, launch(&y.fp, false, true));
        assert_eq!(delivery.effective_fp.as_deref(), Some(y.fp.as_str()));
        assert_eq!(instruction_slot(&delivery, true, &y, "k"), None);
        // A channel that does not replace keeps the record: the update fires.
        let mut kept = InstructionDelivery::default();
        record_launch(&mut kept, false, launch(&x.fp, true, false));
        record_launch(&mut kept, false, launch(&y.fp, false, false));
        assert_eq!(kept.effective_fp.as_deref(), Some(x.fp.as_str()));
        assert!(instruction_slot(&kept, true, &y, "k").is_some());
        // Claude ignores `replaces`: only snapshot-off moves its record.
        let mut claude = InstructionDelivery::default();
        record_launch(&mut claude, true, launch(&x.fp, true, false));
        record_launch(&mut claude, true, launch(&y.fp, false, true));
        assert_eq!(claude.effective_fp.as_deref(), Some(x.fp.as_str()));
    }

    fn replacing(fp: &str, fresh: bool) -> Launch<'_> {
        Launch {
            fp: Some(fp),
            applied: true,
            fresh,
            replaces: true,
            staged: false,
            snapshot_off: false,
        }
    }

    /// Council A P1-1 / A8: an update sent in a message is later in the
    /// conversation than a resumed channel's launch block (Codex dedupes an
    /// identical set, OpenCode's unchanged entry adds nothing, Antigravity's
    /// resume value leaves no marker), so a resume on another block keeps it
    /// and the next plain message says which block is current.
    #[test]
    fn a_resumed_replacing_channel_keeps_an_in_band_update_of_another_block() {
        let x = composed(Some("X"));
        let y = composed(Some("Y"));
        let z = composed(Some("Z"));
        // Codex/OpenCode revert: X at launch, Y in a message, back to X, restart.
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, replacing(&x.fp, true));
        delivery.delivered(&y.fp, "k1", true);
        record_launch(&mut delivery, false, replacing(&x.fp, false));
        let update = instruction_slot(&delivery, true, &x, "k2").expect("an update");
        assert!(update.starts_with("<rein_instructions_update"), "{update}");
        assert!(update.contains('X'));
        delivery.delivered(&x.fp, "k2", true);
        assert_eq!(instruction_slot(&delivery, true, &x, "k2"), None);
        // Settled: the next resume on X needs nothing.
        record_launch(&mut delivery, false, replacing(&x.fp, false));
        assert_eq!(instruction_slot(&delivery, true, &x, "k3"), None);

        // Antigravity: X at launch, Y in a message, Z current at restart.
        let mut acp = InstructionDelivery::default();
        record_launch(&mut acp, false, replacing(&x.fp, true));
        acp.delivered(&y.fp, "k1", true);
        record_launch(&mut acp, false, replacing(&z.fp, false));
        let update = instruction_slot(&acp, true, &z, "k2").expect("an update");
        assert!(update.contains('Z'), "{update}");

        // A message that gave the launch block itself is settled by it.
        let mut same = InstructionDelivery::default();
        record_launch(&mut same, false, replacing(&x.fp, true));
        same.delivered(&y.fp, "k1", true);
        record_launch(&mut same, false, replacing(&y.fp, false));
        assert_eq!(instruction_slot(&same, true, &y, "k2"), None);
        assert_eq!(same.update_sent, None);
    }

    /// Council A A5: a session whose channel is gone (an entry whose
    /// replacement failed, a downgraded CLI) withdraws a deleted layer the
    /// channel had delivered, once, and a restart keeps it settled.
    #[test]
    fn losing_the_channel_still_withdraws_a_block_it_delivered() {
        let x = composed(Some("X"));
        let empty = composed(None);
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, replacing(&x.fp, true));
        // The layer is cleared and the resumed session's PUT fails.
        record_launch(
            &mut delivery,
            false,
            Launch {
                fp: Some(&empty.fp),
                applied: false,
                fresh: false,
                replaces: false,
                staged: false,
                snapshot_off: false,
            },
        );
        let update = instruction_slot(&delivery, false, &empty, "k1").expect("a withdrawal");
        assert!(
            update.contains("<rein_instructions scope=\"global\"/>"),
            "{update}"
        );
        delivery.delivered(&empty.fp, "k1", false);
        assert_eq!(instruction_slot(&delivery, false, &empty, "k1"), None);
        assert_eq!(instruction_slot(&delivery, false, &empty, "k2"), None);
        // A restart whose channel works again needs nothing either.
        record_launch(&mut delivery, false, replacing(&empty.fp, false));
        assert_eq!(instruction_slot(&delivery, true, &empty, "k3"), None);
        // The channel delivered the current block: nothing to say without it.
        let mut current = InstructionDelivery::default();
        record_launch(&mut current, false, replacing(&x.fp, true));
        assert_eq!(instruction_slot(&current, false, &x, "k"), None);
    }

    /// Council A P2-1: a Claude session whose append failed gets rein core
    /// in its first message (no other route carries it), and a resumed one
    /// replaying another snapshot gets the update form.
    #[test]
    fn a_claude_session_without_its_append_gets_core_and_a_resumed_one_an_update() {
        let empty = composed(None);
        let fresh = InstructionDelivery::default();
        let first = instruction_slot_for(&fresh, false, &empty, "k", true).expect("core");
        assert!(first.starts_with("<rein_instructions>\n"), "{first}");
        // Any other harness keeps its display guidance in MCP.
        assert_eq!(
            instruction_slot_for(&fresh, false, &empty, "k", false),
            None
        );
        // Resumed on snapshot X, the append failed, the layers were emptied.
        let x = composed(Some("X"));
        let mut resumed = InstructionDelivery::default();
        resumed.launched(Some(&x.fp), true, true);
        snapshot_launched(&mut resumed, true, false);
        resumed.launched(Some(&empty.fp), false, false);
        snapshot_launched(&mut resumed, false, false);
        let update = instruction_slot_for(&resumed, false, &empty, "k2", true).expect("update");
        assert!(update.starts_with("<rein_instructions_update"), "{update}");
    }

    /// Council A A7: a legacy thread (no record) resumed with snapshot-off,
    /// then on a CLI without it, replays its unknown first record: the
    /// update fires once instead of the launch block counting as the record.
    #[test]
    fn a_legacy_record_stays_unknown_after_a_snapshot_off_spawn() {
        let y = composed(Some("Y"));
        let mut delivery = InstructionDelivery::default();
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, true);
        assert_eq!(delivery.snapshot_fp, None);
        assert_eq!(instruction_slot(&delivery, true, &y, "k1"), None);
        // Downgraded: no flag, so the CLI replays the unknown record.
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, false);
        assert_eq!(delivery.snapshot_fp, None);
        assert_eq!(delivery.effective_fp, None);
        assert!(instruction_slot(&delivery, true, &y, "k2").is_some());
        delivery.delivered(&y.fp, "k2", true);
        assert_eq!(instruction_slot(&delivery, true, &y, "k2"), None);
    }

    /// Council A A2/A8: a channel that took a changed block mid-session
    /// (Codex's set, OpenCode's entry) puts the conversation on it.
    #[test]
    fn a_mid_session_refresh_puts_the_conversation_on_the_new_block() {
        let x = composed(Some("X"));
        let y = composed(Some("Y"));
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, replacing(&x.fp, true));
        delivery.delivered(&y.fp, "k1", true);
        let z = composed(Some("Z"));
        delivery.refreshed(&z.fp);
        assert_eq!(instruction_slot(&delivery, true, &z, "k1"), None);
        // A compaction keeps the running process's (refreshed) block.
        delivery.compacted();
        assert_eq!(delivery.effective_fp.as_deref(), Some(z.fp.as_str()));
        assert_eq!(instruction_slot(&delivery, true, &z, "k2"), None);
    }

    #[test]
    fn a_native_fork_inherits_the_record_and_asks_for_snapshot_off() {
        // The source started on layer X; the person then cleared every
        // layer (memory off), so the current block has nothing to say.
        let x = composed(Some("X"));
        let empty = composed(None);
        let mut source = InstructionDelivery::default();
        source.launched(Some(&x.fp), true, true);
        snapshot_launched(&mut source, true, false);
        source.delivered(&x.fp, "k1", true);
        let fork = forked_delivery(&source);
        assert_eq!(fork.snapshot_fp.as_deref(), Some(x.fp.as_str()));
        assert_eq!(fork.update_sent, None);
        assert_eq!(fork.launch_fp, None);
        assert!(wants_snapshot_off(&fork, &empty), "the fork resumes X");
        // An empty record (what a fork had before) would not have asked.
        assert!(!wants_snapshot_off(&InstructionDelivery::default(), &empty));
        // On a CLI without the flag, the fork runs on X and is told.
        let mut fork = fork;
        fork.launched(Some(&empty.fp), true, false);
        snapshot_launched(&mut fork, false, false);
        let update = instruction_slot(&fork, true, &empty, "f1").unwrap();
        assert!(
            update.contains("<rein_instructions scope=\"global\"/>"),
            "{update}"
        );
    }

    #[test]
    fn a_compaction_moves_claudes_record_to_the_launch_block() {
        // DL-62: started at X, resumed on an old CLI with Y current.
        let x = composed(Some("X"));
        let y = composed(Some("Y"));
        let mut delivery = InstructionDelivery::default();
        delivery.launched(Some(&x.fp), true, true);
        snapshot_launched(&mut delivery, true, false);
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, false);
        assert!(instruction_slot(&delivery, true, &y, "k1").is_some());
        // The process compacts: the record is now its launch block, Y.
        delivery.compacted();
        delivery.snapshot_fp = delivery.launch_fp.clone();
        // The next spawn without the flag needs nothing.
        delivery.launched(Some(&y.fp), true, false);
        snapshot_launched(&mut delivery, false, false);
        assert_eq!(instruction_slot(&delivery, true, &y, "k2"), None);
    }

    fn codex(fp: &str, applied: bool, fresh: bool) -> Launch<'_> {
        Launch {
            fp: Some(fp),
            applied,
            fresh,
            replaces: applied,
            staged: applied,
            snapshot_off: false,
        }
    }

    /// Council A5 round 3: a resumed Codex carries its launch set only with
    /// the first turn Codex accepts. Deliver X, clear the layer, resume with
    /// a capable Codex whose first turn is a `/compact` (or fails to start),
    /// then restart on a Codex without the channel: X is still withdrawn.
    #[test]
    fn a_resumed_codex_launch_counts_only_once_a_turn_carried_it() {
        let x = composed(Some("X"));
        let empty = composed(None);
        for first_turn in ["compact", "failed start"] {
            let mut delivery = InstructionDelivery::default();
            record_launch(&mut delivery, false, codex(&x.fp, true, true));
            // Staged until the first turn: nothing is delivered yet.
            assert_eq!(delivery.effective_fp, None, "{first_turn}");
            assert_eq!(delivery.launch_fp, None, "{first_turn}");
            delivery.reported(&x.fp, InstructionsVia::Channel);
            assert_eq!(delivery.effective_fp.as_deref(), Some(x.fp.as_str()));
            assert_eq!(delivery.launch_fp.as_deref(), Some(x.fp.as_str()));
            assert_eq!(delivery.staged_fp, None);

            // Stop, clear the layer, resume on the empty block.
            record_launch(&mut delivery, false, codex(&empty.fp, true, false));
            // The live channel carries it with its first set: no message.
            assert_eq!(instruction_slot(&delivery, true, &empty, "k1"), None);
            // The record still says X: nothing reached the conversation.
            assert_eq!(delivery.effective_fp.as_deref(), Some(x.fp.as_str()));
            assert_eq!(delivery.channel_sent_fp.as_deref(), Some(x.fp.as_str()));
            assert_eq!(delivery.last_sent_fp.as_deref(), Some(x.fp.as_str()));
            if first_turn == "compact" {
                // Codex's compaction carries no set and reports nothing;
                // the running process holds no launch block to record.
                delivery.compacted();
                delivery.history_cut();
                assert_eq!(delivery.effective_fp.as_deref(), Some(x.fp.as_str()));
            }
            // A restart: the staged launch went with the process.
            let stored = serde_json::to_value(&delivery).unwrap();
            assert!(stored.get("staged_launch").is_none(), "{stored}");
            let mut restarted: InstructionDelivery = serde_json::from_value(stored).unwrap();
            assert_eq!(restarted.staged_launch, None);
            // A Codex without the channel.
            record_launch(&mut restarted, false, codex(&empty.fp, false, false));
            let update = instruction_slot(&restarted, false, &empty, "k2")
                .unwrap_or_else(|| panic!("{first_turn}: X is withdrawn"));
            assert!(
                update.contains("<rein_instructions scope=\"global\"/>"),
                "{first_turn}: {update}"
            );
        }

        // The first turn Codex accepts carries the set: the conversation is
        // on the empty block and a later channel-less restart says nothing.
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, codex(&x.fp, true, true));
        delivery.reported(&x.fp, InstructionsVia::Channel);
        record_launch(&mut delivery, false, codex(&empty.fp, true, false));
        delivery.reported(&empty.fp, InstructionsVia::Channel);
        assert_eq!(delivery.effective_fp.as_deref(), Some(empty.fp.as_str()));
        assert_eq!(delivery.launch_fp.as_deref(), Some(empty.fp.as_str()));
        assert_eq!(delivery.staged_launch, None);
        record_launch(&mut delivery, false, codex(&empty.fp, false, false));
        assert_eq!(instruction_slot(&delivery, false, &empty, "k3"), None);

        // An edit staged over the staged launch lands as a refresh.
        let y = composed(Some("Y"));
        let mut delivery = InstructionDelivery::default();
        record_launch(&mut delivery, false, codex(&x.fp, true, true));
        delivery.staged(&y.fp);
        assert_eq!(delivery.staged_launch, None);
        delivery.reported(&y.fp, InstructionsVia::Channel);
        assert_eq!(delivery.effective_fp.as_deref(), Some(y.fp.as_str()));
        assert_eq!(instruction_slot(&delivery, true, &y, "k4"), None);
    }
}
