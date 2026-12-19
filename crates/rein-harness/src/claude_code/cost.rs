//! What one Claude Code turn cost (t3code #44311).
//!
//! A `result` frame's `total_cost_usd` is the CLI's cost tracker: the running
//! total of the whole process, and from 2.1.280 on also of the session a
//! `--resume` restored. Its `usage` covers the one turn. rein records a
//! turn's cost once, so it takes the tracker's growth since the previous
//! result: [`CostLedger`] keeps that anchor for one process, and
//! [`CostAnchors`] hands it to the next process that resumes the same
//! session.
//!
//! When the growth is unknown (a resume with no anchor, or a tracker that went
//! backwards) the turn reports no cost, and the meter prices its tokens with
//! the price table, as it does for a harness that reports none. A turn is
//! never charged for spend that was already counted.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The first Claude Code release whose `--resume` restores the session's
/// cost tracker; older ones restart it at zero in each process.
const RESUME_RESTORES_LEDGER: (u64, u64, u64) = (2, 1, 280);

/// How many sessions' anchors the adapter remembers. Each is a few dozen
/// bytes; the oldest is forgotten first, and a forgotten one only means one
/// turn is priced from its tokens.
const MAX_ANCHORS: usize = 4096;

/// The cost tracker of one CLI process, in micro-dollars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CostLedger {
    /// The tracker's value at the last result (or the one handed over), when
    /// rein knows it. `None` means the next result's growth is unknown.
    anchor: Option<u64>,
    /// This process resumed a session.
    resumed: bool,
    /// A result was read in this process.
    seen_result: bool,
}

impl Default for CostLedger {
    fn default() -> Self {
        Self::fresh()
    }
}

impl CostLedger {
    /// A process that started a new session: its tracker starts at zero.
    pub(crate) fn fresh() -> Self {
        Self {
            anchor: Some(0),
            resumed: false,
            seen_result: false,
        }
    }

    /// A process that resumed a session, with the tracker's value at that
    /// session's last result when rein still knows it.
    pub(crate) fn resumed(anchor: Option<u64>) -> Self {
        Self {
            anchor,
            resumed: true,
            seen_result: false,
        }
    }

    /// The CLI's version, from its `init` frame. A resumed process of a
    /// release that does not restore the tracker starts it at zero.
    pub(crate) fn note_cli_version(&mut self, version: &str) {
        if self.resumed
            && !self.seen_result
            && parse_version(version).is_some_and(|version| version < RESUME_RESTORES_LEDGER)
        {
            self.anchor = Some(0);
        }
    }

    /// Reads one result's running total and returns what this turn cost, in
    /// micro-dollars: `None` when that is unknown, so the turn is priced from
    /// its tokens instead. The total becomes the next result's anchor.
    pub(crate) fn turn_cost(&mut self, total_cost_usd: Option<f64>) -> Option<u64> {
        let total = micros(total_cost_usd?)?;
        self.seen_result = true;
        let cost = match self.anchor {
            Some(anchor) if total >= anchor => Some(total - anchor),
            // The tracker went backwards: whatever happened (a restarted
            // tracker, a CLI that reports per turn), the growth is unknown.
            Some(_) | None => None,
        };
        self.anchor = Some(total);
        cost
    }

    /// The tracker's value to hand to a process that resumes this session.
    pub(crate) fn anchor(&self) -> Option<u64> {
        self.anchor
    }
}

/// Each Claude session's last known tracker value, kept by the adapter so it
/// outlives an idle session's process (in memory only: the first turn after
/// a daemon restart is priced from its tokens).
#[derive(Clone, Debug, Default)]
pub(crate) struct CostAnchors {
    inner: Arc<Mutex<AnchorMap>>,
}

#[derive(Debug, Default)]
struct AnchorMap {
    /// Session id → (tracker value, when it was written).
    anchors: HashMap<String, (u64, u64)>,
    clock: u64,
}

impl CostAnchors {
    /// The anchor for a process that resumes `session_id`.
    pub(crate) fn get(&self, session_id: &str) -> Option<u64> {
        let map = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        map.anchors.get(session_id).map(|(value, _)| *value)
    }

    /// Records `session_id`'s tracker after a result.
    pub(crate) fn set(&self, session_id: &str, value: u64) {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        map.clock += 1;
        let stamp = map.clock;
        map.anchors.insert(session_id.to_owned(), (value, stamp));
        if map.anchors.len() > MAX_ANCHORS
            && let Some(oldest) = map
                .anchors
                .iter()
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(id, _)| id.clone())
        {
            map.anchors.remove(&oldest);
        }
    }
}

/// Dollars to micro-dollars; `None` for a value that is not a cost.
fn micros(usd: f64) -> Option<u64> {
    (usd.is_finite() && usd >= 0.0).then(|| (usd * 1_000_000.0).round() as u64)
}

/// `major.minor.patch` from a version string such as `2.1.352` or
/// `2.1.352 (Claude Code)`.
fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim().split([' ', '-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_process_counts_its_first_total_and_then_the_growth() {
        let mut ledger = CostLedger::fresh();
        assert_eq!(ledger.turn_cost(Some(0.1019085)), Some(101_909));
        assert_eq!(ledger.turn_cost(Some(0.1150302)), Some(13_121));
        assert_eq!(ledger.turn_cost(Some(0.1264383)), Some(11_408));
        assert_eq!(ledger.anchor(), Some(126_438));
    }

    #[test]
    fn a_result_without_a_total_leaves_the_anchor() {
        let mut ledger = CostLedger::fresh();
        assert_eq!(ledger.turn_cost(Some(0.5)), Some(500_000));
        assert_eq!(ledger.turn_cost(None), None);
        assert_eq!(ledger.turn_cost(Some(f64::NAN)), None);
        assert_eq!(ledger.turn_cost(Some(-1.0)), None);
        assert_eq!(ledger.turn_cost(Some(0.6)), Some(100_000));
    }

    #[test]
    fn a_tracker_that_goes_backwards_is_priced_from_tokens_and_re_anchored() {
        let mut ledger = CostLedger::fresh();
        assert_eq!(ledger.turn_cost(Some(0.30)), Some(300_000));
        // A CLI that reported per turn, or restarted its tracker.
        assert_eq!(ledger.turn_cost(Some(0.10)), None);
        assert_eq!(ledger.anchor(), Some(100_000));
        assert_eq!(ledger.turn_cost(Some(0.15)), Some(50_000));
    }

    #[test]
    fn a_resume_with_no_anchor_does_not_trust_the_restored_total() {
        let mut ledger = CostLedger::resumed(None);
        ledger.note_cli_version("2.1.352");
        // The restored session's earlier turns are in this total.
        assert_eq!(ledger.turn_cost(Some(0.018338155)), None);
        assert_eq!(ledger.turn_cost(Some(0.02)), Some(1_662));
    }

    #[test]
    fn a_resume_with_an_anchor_counts_only_the_growth() {
        // Recorded on Claude Code 2.1.352: two turns, then `--resume`.
        let mut ledger = CostLedger::resumed(Some(7_485));
        ledger.note_cli_version("2.1.352");
        assert_eq!(ledger.turn_cost(Some(0.018338155)), Some(10_853));
    }

    #[test]
    fn an_older_cli_restarts_the_tracker_on_resume() {
        let mut ledger = CostLedger::resumed(Some(900_000));
        ledger.note_cli_version("2.1.111");
        assert_eq!(ledger.turn_cost(Some(0.02)), Some(20_000));

        // With no anchor at all, the old CLI's total is still this process's.
        let mut ledger = CostLedger::resumed(None);
        ledger.note_cli_version("2.1.279");
        assert_eq!(ledger.turn_cost(Some(0.02)), Some(20_000));
    }

    #[test]
    fn the_version_only_matters_before_the_first_result() {
        let mut ledger = CostLedger::resumed(Some(10_000));
        ledger.note_cli_version("2.1.300");
        assert_eq!(ledger.turn_cost(Some(0.05)), Some(40_000));
        // The CLI repeats its init frame before later turns.
        ledger.note_cli_version("2.1.111");
        assert_eq!(ledger.turn_cost(Some(0.06)), Some(10_000));
    }

    #[test]
    fn an_unknown_version_keeps_the_anchor() {
        let mut ledger = CostLedger::resumed(Some(10_000));
        ledger.note_cli_version("not a version");
        assert_eq!(ledger.turn_cost(Some(0.05)), Some(40_000));
    }

    #[test]
    fn versions_parse_with_suffixes() {
        assert_eq!(parse_version("2.1.352"), Some((2, 1, 352)));
        assert_eq!(parse_version("2.1.352 (Claude Code)"), Some((2, 1, 352)));
        assert_eq!(parse_version("2.1.280-beta.1"), Some((2, 1, 280)));
        assert_eq!(parse_version("3"), Some((3, 0, 0)));
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn anchors_are_kept_per_session_and_the_oldest_is_forgotten_first() {
        let anchors = CostAnchors::default();
        assert_eq!(anchors.get("a"), None);
        anchors.set("a", 1);
        anchors.set("b", 2);
        anchors.set("a", 3);
        assert_eq!(anchors.get("a"), Some(3));
        assert_eq!(anchors.get("b"), Some(2));
        for index in 0..MAX_ANCHORS {
            anchors.set(&format!("s{index}"), 0);
        }
        // `b` and then `a` were the oldest writes.
        assert_eq!(anchors.get("b"), None);
        assert_eq!(anchors.get("a"), None);
        assert_eq!(anchors.get(&format!("s{}", MAX_ANCHORS - 1)), Some(0));
    }
}
