//! Proof of life for a turn's request window (ADR-201).
//!
//! The daemon fails a turn whose provider stays silent for the whole request
//! window. Reasoning is streamed by every provider but shown by none of rein's
//! adapters, so without a signal a model that thinks for a long time would
//! look silent. An adapter feeds each such frame through a [`ProgressThrottle`]
//! and sends the [`HarnessEvent::Progress`] it returns, which is at most one
//! every [`PROGRESS_INTERVAL`]. Work that may stream nothing at all while it
//! lasts (a hidden thinking block, a compaction) goes through a
//! [`ReasoningGate`] instead, whose [`HarnessEvent::Reasoning`] edges hold the
//! window open from its start to its end.

use std::time::{Duration, Instant};

use crate::HarnessEvent;

/// The shortest gap between two [`HarnessEvent::Progress`] events from one
/// session. Far below any request window, and long enough that a stream of
/// reasoning deltas costs the daemon almost nothing.
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(5);

/// Turns a stream of unshown frames into an occasional
/// [`HarnessEvent::Progress`].
#[derive(Debug, Default)]
pub(crate) struct ProgressThrottle {
    last: Option<Instant>,
}

impl ProgressThrottle {
    /// The event to send for an unshown frame now, if one is due.
    pub(crate) fn tick(&mut self) -> Option<HarnessEvent> {
        self.tick_at(Instant::now())
    }

    fn tick_at(&mut self, now: Instant) -> Option<HarnessEvent> {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < PROGRESS_INTERVAL)
        {
            return None;
        }
        self.last = Some(now);
        Some(HarnessEvent::Progress)
    }
}

/// Whether a provider is in the middle of work it streams nothing for, and
/// the [`HarnessEvent::Reasoning`] to send when that changes.
///
/// An adapter tracks each kind of such work (a thinking block, a compaction)
/// as a key and reports only the edges of "any is open".
#[derive(Debug, Default)]
pub(crate) struct ReasoningGate {
    open: std::collections::BTreeSet<String>,
}

impl ReasoningGate {
    /// `key` started. Returns the event to send, when nothing was open.
    pub(crate) fn open(&mut self, key: impl Into<String>) -> Option<HarnessEvent> {
        let was_open = !self.open.is_empty();
        self.open.insert(key.into());
        (!was_open).then_some(HarnessEvent::Reasoning { open: true })
    }

    /// `key` ended. Returns the event to send, when nothing is open now.
    pub(crate) fn close(&mut self, key: &str) -> Option<HarnessEvent> {
        (self.open.remove(key) && self.open.is_empty())
            .then_some(HarnessEvent::Reasoning { open: false })
    }

    /// Everything ended (a new request, the turn's end).
    pub(crate) fn close_all(&mut self) -> Option<HarnessEvent> {
        let was_open = !self.open.is_empty();
        self.open.clear();
        was_open.then_some(HarnessEvent::Reasoning { open: false })
    }

    /// Whether `key` is open.
    pub(crate) fn is_open(&self, key: &str) -> bool {
        self.open.contains(key)
    }
}

/// A provider's retry notice in the words the turn shows and, when the
/// provider then goes silent, fails with.
///
/// `what` names the provider ("Claude"), `detail` is the provider's own
/// account of the failed attempt, when it gave one.
pub(crate) fn retry_message(what: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{what} is retrying a failed request: {detail}"),
        None => format!("{what} is retrying a failed request."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_sent_at_most_once_per_interval() {
        let mut throttle = ProgressThrottle::default();
        let start = Instant::now();
        assert!(matches!(
            throttle.tick_at(start),
            Some(HarnessEvent::Progress)
        ));
        assert!(throttle.tick_at(start + Duration::from_secs(1)).is_none());
        assert!(
            throttle
                .tick_at(start + PROGRESS_INTERVAL - Duration::from_millis(1))
                .is_none()
        );
        assert!(matches!(
            throttle.tick_at(start + PROGRESS_INTERVAL),
            Some(HarnessEvent::Progress)
        ));
    }

    #[test]
    fn the_reasoning_gate_reports_only_the_edges_of_any_open() {
        let mut gate = ReasoningGate::default();
        assert_eq!(gate.open("a"), Some(HarnessEvent::Reasoning { open: true }));
        assert_eq!(gate.open("b"), None);
        assert!(gate.is_open("a"));
        assert_eq!(gate.close("a"), None, "b is still open");
        assert_eq!(gate.close("a"), None, "closing twice says nothing");
        assert_eq!(
            gate.close("b"),
            Some(HarnessEvent::Reasoning { open: false })
        );
        assert_eq!(gate.close_all(), None);
        gate.open("c");
        assert_eq!(
            gate.close_all(),
            Some(HarnessEvent::Reasoning { open: false })
        );
    }

    #[test]
    fn a_retry_message_keeps_the_provider_s_words() {
        assert_eq!(
            retry_message("Codex", Some(" Reconnecting... 2/5 ")),
            "Codex is retrying a failed request: Reconnecting... 2/5"
        );
        assert_eq!(
            retry_message("Claude", None),
            "Claude is retrying a failed request."
        );
        assert_eq!(
            retry_message("Claude", Some("")),
            "Claude is retrying a failed request."
        );
    }
}
