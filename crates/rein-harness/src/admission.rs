//! A steer can cross the native turn's final event (ADR-183).
//!
//! `steer_tagged` returns once the transport took the message. The provider
//! says later whether it read it (Claude Code's command lifecycle or echo,
//! OpenCode's inbox), and until it does a completed end is held: releasing it
//! would settle the turn while the provider still holds the steer, and the
//! steer would then run as a turn rein does not own. Each answer becomes a
//! [`HarnessEvent::SteerReceipt`] placed ahead of the completion it affects.
//! With a persistent inbox a Stop or failure is not a refusal. The daemon
//! keeps an unanswered steer visible as a possible delivery.
use crate::HarnessEvent;
use rein_protocol::{TurnStatus, Usage};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct Admission {
    /// Steers written but not yet read, oldest first: the provider's id and
    /// the daemon's tag.
    pending: Vec<(String, String)>,
    /// Every provider id this session used for a steer, read or not, so an
    /// echo of one is never taken for one of rein's own prompts.
    known: HashSet<String>,
    /// The steers this session declined, so a late echo of one opens nothing.
    declined: HashSet<String>,
    persistent_inbox: bool,
    held: Option<HarnessEvent>,
    carried: Usage,
}

impl Admission {
    /// An inbox can still take a write after the execution ends. Only
    /// an explicit cancellation is a negative receipt.
    pub(crate) fn persistent_inbox() -> Self {
        Self {
            persistent_inbox: true,
            ..Self::default()
        }
    }

    /// Registers a steer before its write: the receipt can be read before
    /// the write returns.
    pub(crate) fn begin(&mut self, id: String, tag: String) {
        self.known.insert(id.clone());
        self.pending.push((id, tag));
    }

    /// The provider ids still waiting for a receipt.
    pub(crate) fn pending_ids(&self) -> impl Iterator<Item = &str> {
        self.pending.iter().map(|(id, _)| id.as_str())
    }

    /// Whether a completion waits behind an unread steer.
    pub(crate) fn holds(&self) -> bool {
        self.held.is_some()
    }

    pub(crate) fn is_pending(&self, id: &str) -> bool {
        self.pending.iter().any(|(pending, _)| pending == id)
    }

    /// Whether `id` named a steer of this session: `Some(true)` while it can
    /// still be read into the turn, `Some(false)` once it was declined.
    pub(crate) fn steer_live(&self, id: &str) -> Option<bool> {
        self.known.contains(id).then(|| !self.declined.contains(id))
    }

    /// Withdraws a steer whose write failed: the caller reports that failure,
    /// so no receipt follows. A completion it held is released once nothing
    /// else is pending.
    pub(crate) fn withdraw(&mut self, id: &str) -> Option<HarnessEvent> {
        self.pending.retain(|(pending, _)| pending != id);
        if self.pending.is_empty() {
            self.release()
        } else {
            None
        }
    }

    /// History confirms delivery inside the execution we already finished.
    /// Keep its completion until any later executions have been recovered.
    pub(crate) fn confirm_delivered(&mut self, delivered: &HashSet<String>) -> Vec<HarnessEvent> {
        debug_assert!(self.persistent_inbox && self.holds());
        let mut events = Vec::new();
        self.pending.retain(|(id, tag)| {
            if !delivered.contains(id) {
                return true;
            }
            events.push(HarnessEvent::SteerReceipt {
                steer_id: tag.clone(),
                accepted: true,
            });
            false
        });
        events
    }

    /// The transport closed or the persistent inbox is empty and idle.
    /// Unanswered persistent writes stay uncertain when the daemon sees the end.
    pub(crate) fn close(&mut self) -> Vec<HarnessEvent> {
        let mut events = self.finish_pending();
        events.extend(self.release());
        events
    }

    fn finish_pending(&mut self) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        for (id, tag) in std::mem::take(&mut self.pending) {
            if self.persistent_inbox {
                continue;
            }
            self.declined.insert(id);
            events.push(HarnessEvent::SteerReceipt {
                steer_id: tag,
                accepted: false,
            });
        }
        events
    }

    fn release(&mut self) -> Option<HarnessEvent> {
        let mut held = self.held.take()?;
        if let HarnessEvent::TurnCompleted { usage, .. } = &mut held {
            usage.merge(&std::mem::take(&mut self.carried));
        }
        Some(held)
    }

    /// Applies the receipts one provider frame carried, then holds or passes
    /// the completion among `events`.
    pub(crate) fn observe(
        &mut self,
        receipts: Vec<(String, bool)>,
        events: &mut Vec<HarnessEvent>,
    ) {
        let mut answered = Vec::new();
        for (id, accepted) in receipts {
            let Some(position) = self.pending.iter().position(|(pending, _)| *pending == id) else {
                continue;
            };
            let (id, tag) = self.pending.remove(position);
            if !accepted {
                self.declined.insert(id);
            }
            // An accepted steer continues the turn the held completion
            // would have ended: only its usage still counts.
            if accepted && let Some(HarnessEvent::TurnCompleted { usage, .. }) = self.held.take() {
                self.carried.merge(&usage);
            }
            answered.push(HarnessEvent::SteerReceipt {
                steer_id: tag,
                accepted,
            });
        }
        let released = if self.pending.is_empty() {
            self.release()
        } else {
            None
        };
        events.splice(0..0, answered);
        events.extend(released);
        self.observe_end(events, false);
    }

    /// A saved failure can be followed by a saved delivery. Keep the
    /// remaining receipts until the persistent inbox has been reconciled.
    pub(crate) fn observe_end(&mut self, events: &mut Vec<HarnessEvent>, from_history: bool) {
        let Some(index) = events
            .iter()
            .position(|e| matches!(e, HarnessEvent::TurnCompleted { .. }))
        else {
            return;
        };
        let HarnessEvent::TurnCompleted { status, usage } = &mut events[index] else {
            return;
        };
        usage.merge(&std::mem::take(&mut self.carried));
        if self.pending.is_empty() {
            return;
        }
        if *status == TurnStatus::Completed || (from_history && self.persistent_inbox) {
            if let Some(HarnessEvent::TurnCompleted { usage, .. }) = self.held.take() {
                self.carried.merge(&usage);
            }
            self.held = Some(events.remove(index));
            return;
        }
        // A Stop or failure ended the execution without an inbox receipt.
        if let Some(HarnessEvent::TurnCompleted { usage: held, .. }) = self.held.take() {
            usage.merge(&held);
        }
        let declined = self.finish_pending();
        events.splice(index..index, declined);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(status: TurnStatus, input: u64) -> HarnessEvent {
        HarnessEvent::TurnCompleted {
            status,
            usage: Usage {
                input_tokens: input,
                ..Usage::default()
            },
        }
    }

    fn receipt(tag: &str, accepted: bool) -> HarnessEvent {
        HarnessEvent::SteerReceipt {
            steer_id: tag.into(),
            accepted,
        }
    }

    #[test]
    fn a_discarded_steer_releases_the_held_result_after_its_decline() {
        let mut admission = Admission::default();
        admission.begin("native".into(), "qm_1".into());
        let mut events = vec![completed(TurnStatus::Completed, 3)];
        admission.observe(Vec::new(), &mut events);
        assert!(events.is_empty(), "the completion waits for the receipt");
        admission.observe(vec![("native".into(), false)], &mut events);
        assert_eq!(
            events,
            vec![receipt("qm_1", false), completed(TurnStatus::Completed, 3)]
        );
    }

    #[test]
    fn an_accepted_steer_folds_the_held_usage_into_its_own_result() {
        let mut admission = Admission::default();
        admission.begin("native".into(), "qm_1".into());
        let mut events = vec![completed(TurnStatus::Completed, 3)];
        admission.observe(Vec::new(), &mut events);
        admission.observe(vec![("native".into(), true)], &mut events);
        assert_eq!(events, vec![receipt("qm_1", true)]);
        let mut events = vec![completed(TurnStatus::Completed, 4)];
        admission.observe(Vec::new(), &mut events);
        assert_eq!(events, vec![completed(TurnStatus::Completed, 7)]);
    }

    #[test]
    fn an_interrupted_end_declines_every_unread_steer_before_it() {
        let mut admission = Admission::default();
        admission.begin("a".into(), "qm_a".into());
        admission.begin("b".into(), "qm_b".into());
        let mut events = vec![completed(TurnStatus::Interrupted, 1)];
        admission.observe(Vec::new(), &mut events);
        assert_eq!(
            events,
            vec![
                receipt("qm_a", false),
                receipt("qm_b", false),
                completed(TurnStatus::Interrupted, 1)
            ]
        );
        assert_eq!(admission.pending_ids().count(), 0);
        assert_eq!(
            admission.steer_live("a"),
            Some(false),
            "a late echo opens nothing"
        );
        assert_eq!(admission.steer_live("other"), None);
    }

    #[test]
    fn a_closed_transport_declines_and_releases() {
        let mut admission = Admission::default();
        admission.begin("a".into(), "qm_a".into());
        let mut events = vec![completed(TurnStatus::Completed, 1)];
        admission.observe(Vec::new(), &mut events);
        assert_eq!(
            admission.close(),
            vec![receipt("qm_a", false), completed(TurnStatus::Completed, 1)]
        );
    }

    #[test]
    fn a_withdrawn_write_releases_only_when_nothing_else_waits() {
        let mut admission = Admission::default();
        admission.begin("a".into(), "qm_a".into());
        admission.begin("b".into(), "qm_b".into());
        let mut events = vec![completed(TurnStatus::Completed, 1)];
        admission.observe(Vec::new(), &mut events);
        assert!(admission.withdraw("b").is_none());
        assert!(admission.is_pending("a"));
        admission.observe(vec![("a".into(), false)], &mut events);
        assert_eq!(
            events,
            vec![receipt("qm_a", false), completed(TurnStatus::Completed, 1)]
        );
    }
}
