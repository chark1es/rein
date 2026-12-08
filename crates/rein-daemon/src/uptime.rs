//! Whether this machine is usually on (ADR-115).
//!
//! A laptop is offline for most of the day; a desktop or a server is not. A
//! client that connects to every computer on the account should not wait on,
//! or report as a problem, a machine whose normal state is offline while
//! another one is up. Only this daemon knows when it was running, so it keeps
//! the record and says the answer in its `hello`; a client remembers the last
//! answer for when the machine cannot be reached.
//!
//! The rule is T3 Code's (`apps/server/src/cloud/alwaysOn.ts`): the day is cut
//! into five-minute slots, and a slot counts when the daemon was running in
//! it. A day with 22 of its 24 hours answered is an "on" day. Two "on" days of
//! the last three make the machine always on, two "off" days make it often
//! offline, and anything less than two whole days measured is unknown. The
//! slot in progress never counts, so the answer cannot change as it fills.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// One slot per five minutes.
const SLOT_MILLIS: i64 = 5 * 60_000;
const SLOTS_PER_DAY: i64 = 288;
const HISTORY_DAYS: i64 = 3;
/// 22 of 24 hours: a restart or an update still fits, a laptop rarely does.
const ALWAYS_ON_SLOTS_PER_DAY: usize = 264;
/// How often the running daemon marks its slot.
pub const RECORD_INTERVAL: Duration = Duration::from_secs(5 * 60);

const FILE_NAME: &str = "uptime.json";

/// The slots this daemon was running in, over the last three days.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UptimeHistory {
    /// The first slot ever recorded. Days before it are unknown, not offline.
    pub since: i64,
    /// The slots answered (epoch milliseconds / five minutes), ascending.
    pub slots: Vec<i64>,
}

fn slot_of(now_millis: i64) -> i64 {
    now_millis.div_euclid(SLOT_MILLIS)
}

/// The history with the slot of `now_millis` marked, or `None` when it
/// already was (nothing to save).
pub fn record(history: Option<&UptimeHistory>, now_millis: i64) -> Option<UptimeHistory> {
    let slot = slot_of(now_millis);
    if history.and_then(|history| history.slots.last()) == Some(&slot) {
        return None;
    }
    let oldest = slot - SLOTS_PER_DAY * HISTORY_DAYS;
    // A slot after this one comes from a clock that moved back.
    let mut slots: Vec<i64> = history
        .map(|history| {
            history
                .slots
                .iter()
                .copied()
                .filter(|recorded| *recorded >= oldest && *recorded < slot)
                .collect()
        })
        .unwrap_or_default();
    slots.push(slot);
    let since = history.map_or(slot, |history| history.since.min(slot));
    Some(UptimeHistory { since, slots })
}

/// `Some(true)` when the machine answered 22 hours on two of the last three
/// days, `Some(false)` when it missed that on two of them, `None` until two
/// whole days are measured.
pub fn classify(history: &UptimeHistory, now_millis: i64) -> Option<bool> {
    let end = slot_of(now_millis);
    let mut on = 0;
    let mut off = 0;
    for day in 0..HISTORY_DAYS {
        let from = end - SLOTS_PER_DAY * (day + 1);
        if from < history.since {
            break;
        }
        let to = from + SLOTS_PER_DAY;
        let answered = history
            .slots
            .iter()
            .filter(|slot| **slot >= from && **slot < to)
            .count();
        if answered >= ALWAYS_ON_SLOTS_PER_DAY {
            on += 1;
        } else {
            off += 1;
        }
    }
    if on >= 2 {
        Some(true)
    } else if off >= 2 {
        Some(false)
    } else {
        None
    }
}

/// The record on disk and its last value in memory.
#[derive(Debug)]
pub struct UptimeTracker {
    path: PathBuf,
    history: Mutex<Option<UptimeHistory>>,
}

impl UptimeTracker {
    /// Reads the record in `data_dir`. A missing or unreadable file starts a
    /// new record: the answer is unknown until two days are measured again.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let history = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<UptimeHistory>(&bytes).ok());
        Self {
            path,
            history: Mutex::new(history),
        }
    }

    /// Marks the slot in progress as answered and saves the record when it
    /// changed. A failed write loses one slot of 288; it never empties the
    /// saved days, since the record in memory still has them.
    pub fn record_now(&self) {
        self.record_at(Utc::now().timestamp_millis());
    }

    fn record_at(&self, now_millis: i64) {
        let mut guard = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(next) = record(guard.as_ref(), now_millis) else {
            return;
        };
        match serde_json::to_vec(&next) {
            Ok(bytes) => {
                if let Err(error) = write_atomically(&self.path, &bytes) {
                    tracing::debug!(%error, "could not save the uptime record");
                }
            }
            Err(error) => tracing::debug!(%error, "could not encode the uptime record"),
        }
        *guard = Some(next);
    }

    /// Whether this machine is usually on, as `classify` says now.
    pub fn always_on(&self) -> Option<bool> {
        let guard = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .and_then(|history| classify(history, Utc::now().timestamp_millis()))
    }

    /// Marks a slot now and then every five minutes for as long as the daemon
    /// runs.
    pub async fn run(self: std::sync::Arc<Self>) {
        let mut ticker = tokio::time::interval(RECORD_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            self.record_now();
        }
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = SLOT_MILLIS * SLOTS_PER_DAY;

    /// A history that answered `per_day` slots on each of `days` whole days
    /// before `now`.
    fn history(now: i64, per_day: &[usize]) -> UptimeHistory {
        let end = slot_of(now);
        let days = per_day.len() as i64;
        let since = end - SLOTS_PER_DAY * days;
        let mut slots = Vec::new();
        for (index, answered) in per_day.iter().enumerate() {
            // Day 0 is the oldest.
            let from = since + SLOTS_PER_DAY * index as i64;
            slots.extend((0..*answered as i64).map(|offset| from + offset));
        }
        UptimeHistory { since, slots }
    }

    #[test]
    fn a_new_record_is_unknown() {
        let now = 10 * DAY;
        let fresh = record(None, now).expect("first slot is recorded");
        assert_eq!(classify(&fresh, now), None);
    }

    #[test]
    fn two_full_days_are_always_on() {
        let now = 10 * DAY;
        assert_eq!(classify(&history(now, &[288, 288]), now), Some(true));
        assert_eq!(classify(&history(now, &[264, 270]), now), Some(true));
    }

    #[test]
    fn two_short_days_are_often_offline() {
        let now = 10 * DAY;
        assert_eq!(classify(&history(now, &[100, 263]), now), Some(false));
    }

    #[test]
    fn one_day_of_maintenance_does_not_change_the_answer() {
        let now = 10 * DAY;
        assert_eq!(classify(&history(now, &[288, 50, 288]), now), Some(true));
        assert_eq!(classify(&history(now, &[40, 288, 40]), now), Some(false));
    }

    #[test]
    fn less_than_two_days_measured_is_unknown() {
        let now = 10 * DAY;
        assert_eq!(classify(&history(now, &[288]), now), None);
    }

    #[test]
    fn the_slot_in_progress_does_not_count() {
        let now = 10 * DAY;
        let mut measured = history(now, &[288, 288]);
        let before = classify(&measured, now);
        measured.slots.push(slot_of(now));
        assert_eq!(classify(&measured, now), before);
    }

    #[test]
    fn recording_the_same_slot_twice_changes_nothing() {
        let now = 10 * DAY;
        let first = record(None, now).expect("recorded");
        assert_eq!(record(Some(&first), now + 1_000), None);
        let next = record(Some(&first), now + SLOT_MILLIS).expect("next slot");
        assert_eq!(next.slots.len(), 2);
        assert_eq!(next.since, first.since);
    }

    #[test]
    fn old_slots_and_slots_from_a_clock_that_moved_back_are_dropped() {
        let now = 10 * DAY;
        let old = UptimeHistory {
            since: slot_of(now) - 5 * SLOTS_PER_DAY,
            slots: vec![
                slot_of(now) - 4 * SLOTS_PER_DAY,
                slot_of(now) - 1,
                slot_of(now) + 50,
            ],
        };
        let next = record(Some(&old), now).expect("recorded");
        assert_eq!(next.slots, vec![slot_of(now) - 1, slot_of(now)]);
    }

    #[test]
    fn the_record_survives_a_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let now = 10 * DAY;
        let tracker = UptimeTracker::open(dir.path());
        tracker.record_at(now);
        tracker.record_at(now + SLOT_MILLIS);
        let reopened = UptimeTracker::open(dir.path());
        let saved = reopened
            .history
            .lock()
            .expect("lock")
            .clone()
            .expect("saved");
        assert_eq!(saved.slots.len(), 2);
    }
}
