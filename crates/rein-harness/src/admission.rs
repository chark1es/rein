//! A steer can cross the native turn's final event (ADR-183). Keep the
//! terminal event until the provider says which prompt it actually read.
use crate::{HarnessError, HarnessEvent};
use rein_protocol::{HarnessKind, TurnStatus, Usage};
use tokio::sync::oneshot;

#[derive(Debug, Default)]
pub(crate) struct Admission {
    pending: Option<(String, oneshot::Sender<bool>)>,
    held: Option<HarnessEvent>,
    carried: Usage,
}

impl Admission {
    pub(crate) fn begin(&mut self, id: String) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.pending = Some((id, tx));
        rx
    }

    pub(crate) fn id(&self) -> Option<&str> {
        self.pending.as_ref().map(|(id, _)| id.as_str())
    }

    /// A negative receipt releases an earlier completion. Silence after a
    /// write is ambiguous and must never lead to automatic redelivery.
    pub(crate) fn abandon(&mut self) -> Option<HarnessEvent> {
        self.pending.take();
        self.held.take()
    }

    pub(crate) fn observe(&mut self, receipt: Option<bool>, events: &mut Vec<HarnessEvent>) {
        if let Some(accepted) = receipt
            && let Some((_, sender)) = self.pending.take()
        {
            if accepted {
                if let Some(HarnessEvent::TurnCompleted { usage, .. }) = self.held.take() {
                    self.carried.merge(&usage);
                }
            } else if let Some(held) = self.held.take() {
                events.push(held);
            }
            let _ = sender.send(accepted);
        }
        let Some(index) = events
            .iter()
            .position(|e| matches!(e, HarnessEvent::TurnCompleted { .. }))
        else {
            return;
        };
        if let HarnessEvent::TurnCompleted { status, usage } = &mut events[index] {
            usage.merge(&std::mem::take(&mut self.carried));
            if self.pending.is_some() {
                if *status == TurnStatus::Completed {
                    self.held = Some(events.remove(index));
                } else {
                    self.abandon();
                }
            }
        }
    }
}

pub(crate) async fn confirm(
    harness: HarnessKind,
    rx: oneshot::Receiver<bool>,
) -> Result<(), HarnessError> {
    match tokio::time::timeout(std::time::Duration::from_secs(8), rx).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(HarnessError::NotSent {
            harness,
            message: "the harness declined the steer".into(),
        }),
        _ => Err(HarnessError::Transport {
            harness,
            message: "the harness did not confirm the steer".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_discarded_steer_releases_the_held_result() {
        let mut admission = Admission::default();
        let rx = admission.begin("pending".into());
        let mut events = vec![HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        }];
        admission.observe(None, &mut events);
        assert!(events.is_empty());
        admission.observe(Some(false), &mut events);
        assert_eq!(events.len(), 1);
        assert!(!rx.await.unwrap());
    }
}
