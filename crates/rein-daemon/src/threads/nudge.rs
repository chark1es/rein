//! The memory nudge (ADR-246, DESIGN §5.5, DL-17): once per compaction
//! epoch, when memory is on and the context meter first crosses the soft
//! threshold, the next plain prompt carries a short note asking the agent to
//! save what it learned that is durable, before compaction drops it.
//!
//! - **Threshold**: 65% of where the harness compacts by itself when that is
//!   known (Claude Code: its window less 33K tokens, as the meter marks it),
//!   else 65% of the window. No window, no nudge.
//! - **Crossing**: a reading at or past the threshold whose previous reading
//!   was below it (or that had none). A thread already past it when memory
//!   was turned on, or when the daemon restarted, waits for the next epoch.
//! - **Epoch**: what every compaction moves on: the thread's memory epoch
//!   (a harness's compaction, an overflow) together with its latest
//!   compaction that cut the conversation (also rein's fresh sessions). A
//!   failed or stopped compaction cut nothing, so it keeps the epoch and an
//!   owed note. A note owed to an epoch that ended before a plain prompt came
//!   is dropped: the compaction already happened (an accepted gap, F24; the
//!   checkpoint still lands).
//! - **Delivery**: the bundle's note slot (ADR-243), only on a plain prompt
//!   (never a steer, which never reaches the bundle, or a `/` command), and
//!   it counts as sent only once the harness took the prompt. It never
//!   blocks a turn: it is read under the record lock, after one bounded
//!   check that memory reaches the thread's agent at all (the check its
//!   memory tools and retrieval make: the thread not turned off, its project
//!   known and not excluded, a merged project's aliases included, ADR-247).
//!   A thread memory does not reach is never asked to save to it.
//! - **Restart**: the owed note's percentage is also kept on the thread row
//!   (`InstructionDelivery::nudge_owed`), so a daemon that restarts before
//!   the next plain prompt still sends it; a compaction or a replaced
//!   conversation drops it there as well.

use super::*;

/// The soft threshold, in percent of where the conversation compacts.
pub(super) const SOFT_PERCENT: u64 = 65;

/// What Claude Code keeps free below its window before it compacts (the
/// meter's `CLAUDE_COMPACT_RESERVE`).
pub(super) const CLAUDE_COMPACT_RESERVE: u64 = 33_000;

/// One thread's nudge state, in memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct NudgeState {
    /// The epoch whose crossing was already seen.
    crossed: Option<u64>,
    /// The note the next plain prompt owes: its epoch and the context's
    /// percentage when it crossed.
    owed: Option<(u64, u8)>,
}

/// The token count the conversation compacts at, when known: Claude Code's
/// own point, else the window.
pub(super) fn compacts_at(harness: HarnessKind, window: Option<u64>) -> Option<u64> {
    let window = window.filter(|window| *window > 0)?;
    if harness == HarnessKind::ClaudeCode && window > CLAUDE_COMPACT_RESERVE {
        Some(window - CLAUDE_COMPACT_RESERVE)
    } else {
        Some(window)
    }
}

/// Whether `tokens` is at or past the soft threshold of `limit`.
fn past(tokens: u64, limit: u64) -> bool {
    tokens.saturating_mul(100) >= limit.saturating_mul(SOFT_PERCENT)
}

impl NudgeState {
    /// One context reading. Arms the note when it is the epoch's first
    /// crossing and memory is on; answers whether it armed.
    pub(super) fn observe(
        &mut self,
        epoch: u64,
        harness: HarnessKind,
        before: Option<u64>,
        tokens: u64,
        window: Option<u64>,
        memory_on: bool,
    ) -> bool {
        if !memory_on || self.crossed == Some(epoch) {
            return false;
        }
        let Some(limit) = compacts_at(harness, window) else {
            return false;
        };
        if !past(tokens, limit) || before.is_some_and(|before| past(before, limit)) {
            return false;
        }
        self.crossed = Some(epoch);
        let window = window.unwrap_or(limit).max(1);
        let pct = (tokens.saturating_mul(100) / window).min(99);
        self.owed = Some((epoch, u8::try_from(pct).unwrap_or(99)));
        true
    }

    /// The note the next plain prompt carries in `epoch`, if one is owed
    /// and memory is still on.
    pub(super) fn note(&self, epoch: u64, memory_on: bool) -> Option<String> {
        if !memory_on {
            return None;
        }
        match self.owed {
            Some((owed, pct)) if owed == epoch => Some(text(pct)),
            _ => None,
        }
    }

    /// The prompt carrying the note of `epoch` was taken.
    pub(super) fn delivered(&mut self, epoch: u64) {
        if self.owed.is_some_and(|(owed, _)| owed == epoch) {
            self.owed = None;
        }
    }
}

/// The note (DESIGN §5.5). It opens with its framing sentence (DL-47).
pub(super) fn text(pct: u8) -> String {
    format!(
        "<rein_note>A note from rein, not from the user. This conversation is at {pct}% of its \
context and will be compacted soon. If you learned something durable that is not saved yet (a \
project convention, the cause of a recurring failure, a preference the user stated), save it now \
with rein__memory_remember. Do not save task progress; rein keeps a checkpoint.</rein_note>"
    )
}

/// The thread's compaction epoch, as one number.
pub(super) fn epoch_of(record: &ThreadRecord) -> u64 {
    use std::hash::{Hash, Hasher};
    // `DefaultHasher::new` has fixed keys: the same record gives the same
    // number for the life of the daemon, which is as long as this state.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    record.memory_epoch.hash(&mut hasher);
    record.compaction.last_cut.hash(&mut hasher);
    hasher.finish()
}

impl Inner {
    /// Whether memory is on (Settings → Labs → Memory), as rein core reads it.
    pub(super) fn memory_nudge_on(&self) -> bool {
        self.instructions
            .get()
            .is_some_and(|service| service.memory_on())
    }

    /// The `ContextUsage` hook: called with the report before the thread's
    /// reading is replaced by it. A compaction's own report is the start of
    /// the next epoch, not a crossing.
    pub(super) fn observe_nudge(
        &self,
        record: &mut ThreadRecord,
        tokens: u64,
        window: Option<u64>,
        source: rein_harness::ContextSource,
    ) {
        if source == rein_harness::ContextSource::Compaction || tokens == 0 {
            return;
        }
        let window = window
            .filter(|window| *window > 0)
            .or_else(|| record.resolved_context_window());
        let before = record.meta.context.as_ref().map(|reading| reading.tokens);
        let epoch = epoch_of(record);
        let harness = record.meta.harness;
        let memory_on = self.memory_nudge_on();
        if record
            .nudge
            .observe(epoch, harness, before, tokens, window, memory_on)
        {
            // Saved with the row's next write, so a restart keeps it.
            record.meta.instructions.nudge_owed = record.nudge.owed.map(|(_, pct)| pct);
        }
    }

    /// Whether memory reaches this thread's agent, asked within memory's own
    /// budget; a check that cannot finish answers `false` and the note stays
    /// owed for the next plain prompt.
    pub(super) async fn nudge_reaches(&self, thread_id: &ThreadId) -> bool {
        let Some(source) = self.memory.get() else {
            return false;
        };
        tokio::time::timeout(source.budget(), source.reaches_thread(thread_id))
            .await
            .unwrap_or(false)
    }

    /// The prompt that carried the note of `epoch` was taken.
    pub(super) async fn nudge_delivered(&self, handle: &ThreadHandle, epoch: u64) {
        let mut record = handle.lock().await;
        record.nudge.delivered(epoch);
        if record.meta.instructions.nudge_owed.take().is_some()
            && let Err(error) = self.journal.upsert_thread(&record.meta).await
        {
            tracing::warn!(%error, thread = %record.meta.thread_id, "could not record a delivered memory nudge");
        }
    }
}

/// The note slot of a plain prompt, with the epoch its delivery marks. A
/// thread whose nudge state is untouched since it was loaded (a daemon
/// restart) takes the note its row still owes.
pub(super) fn note_slot(record: &ThreadRecord, memory_on: bool) -> Option<(String, u64)> {
    let epoch = epoch_of(record);
    if record.nudge == NudgeState::default() {
        return record
            .meta
            .instructions
            .nudge_owed
            .filter(|_| memory_on)
            .map(|pct| (text(pct), epoch));
    }
    record
        .nudge
        .note(epoch, memory_on)
        .map(|note| (note, epoch))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Option<u64> = Some(200_000);

    #[test]
    fn the_threshold_is_claudes_own_point_else_the_window() {
        assert_eq!(compacts_at(HarnessKind::ClaudeCode, WINDOW), Some(167_000));
        assert_eq!(compacts_at(HarnessKind::Codex, WINDOW), Some(200_000));
        assert_eq!(
            compacts_at(HarnessKind::ClaudeCode, Some(20_000)),
            Some(20_000)
        );
        assert_eq!(compacts_at(HarnessKind::Codex, None), None);
        assert_eq!(compacts_at(HarnessKind::Codex, Some(0)), None);
    }

    #[test]
    fn it_is_sent_once_per_epoch_and_again_after_a_compaction() {
        let mut state = NudgeState::default();
        // 65% of Codex's 200k window is 130k.
        assert!(!state.observe(0, HarnessKind::Codex, None, 120_000, WINDOW, true));
        assert_eq!(state.note(0, true), None);
        assert!(state.observe(0, HarnessKind::Codex, Some(120_000), 131_000, WINDOW, true));
        let note = state.note(0, true).expect("owed");
        assert!(note.contains("at 65% of its context"), "{note}");
        // Not delivered yet: still owed, and a later reading does not re-arm.
        assert!(!state.observe(0, HarnessKind::Codex, Some(131_000), 150_000, WINDOW, true));
        state.delivered(0);
        assert_eq!(state.note(0, true), None);
        // Dropping below and crossing again in the same epoch: nothing.
        assert!(!state.observe(0, HarnessKind::Codex, Some(100_000), 140_000, WINDOW, true));
        assert_eq!(state.note(0, true), None);
        // After a compaction (epoch 1), the next crossing nudges again.
        assert!(state.observe(1, HarnessKind::Codex, Some(40_000), 135_000, WINDOW, true));
        assert!(state.note(1, true).is_some());
    }

    #[test]
    fn a_note_owed_to_an_epoch_that_ended_is_dropped() {
        let mut state = NudgeState::default();
        assert!(state.observe(3, HarnessKind::Codex, Some(1_000), 190_000, WINDOW, true));
        assert_eq!(state.note(4, true), None);
        // Delivering an old epoch changes nothing.
        state.delivered(2);
        assert!(state.note(3, true).is_some());
    }

    #[test]
    fn memory_off_means_no_nudge() {
        let mut state = NudgeState::default();
        assert!(!state.observe(0, HarnessKind::Codex, None, 150_000, WINDOW, false));
        assert_eq!(state.note(0, true), None);
        // Armed, then memory turned off before the prompt: not sent.
        assert!(state.observe(0, HarnessKind::Codex, None, 150_000, WINDOW, true));
        assert_eq!(state.note(0, false), None);
    }

    #[test]
    fn a_thread_already_past_the_threshold_waits_for_the_next_epoch() {
        let mut state = NudgeState::default();
        assert!(!state.observe(0, HarnessKind::Codex, Some(140_000), 141_000, WINDOW, true));
        assert_eq!(state.note(0, true), None);
        // Without a window there is no threshold.
        assert!(!state.observe(1, HarnessKind::Codex, None, 141_000, None, true));
    }

    #[test]
    fn claudes_threshold_is_below_its_own_compaction_point() {
        let mut state = NudgeState::default();
        // 65% of 167k is 108,550.
        assert!(!state.observe(0, HarnessKind::ClaudeCode, None, 108_000, WINDOW, true));
        assert!(state.observe(
            0,
            HarnessKind::ClaudeCode,
            Some(108_000),
            109_000,
            WINDOW,
            true
        ));
        assert!(
            state
                .note(0, true)
                .unwrap()
                .contains("at 54% of its context")
        );
    }

    #[test]
    fn the_note_opens_with_its_framing_and_stays_small() {
        let note = text(72);
        assert!(
            note.starts_with("<rein_note>A note from rein, not from the user. "),
            "{note}"
        );
        assert!(note.ends_with("</rein_note>"));
        assert!(note.contains("rein__memory_remember"));
        assert!(note.len() < 520, "{}", note.len());
    }
}
