//! Orders a Stop with the write of the prompt it ends.
//!
//! An adapter can need a while before it writes a prompt: images are decoded,
//! a mode is put back, a log is read. A Stop in that time has nothing at the
//! agent to cancel, so the prompt must not be written; a Stop after the write
//! must reach the agent behind it. Checking a flag and then writing leaves a
//! gap between the two, where the cancel overtakes the prompt it was for.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::task::Poll;

/// The lock both sides take. It holds whether a prompt is queued for the
/// agent; the Stop itself stays in the session's own `interrupt_requested`.
#[derive(Debug, Default)]
pub(crate) struct StopGate(Mutex<bool>);

impl StopGate {
    fn queued(&self) -> MutexGuard<'_, bool> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A new prompt is being prepared: a Stop of an earlier one is spent.
    pub(crate) fn prepare(&self, stopped: &AtomicBool) {
        let mut queued = self.queued();
        *queued = false;
        stopped.store(false, Ordering::SeqCst);
    }

    /// Records a Stop. `true` means the prompt is on its way to the agent
    /// and is cancelled there; `false` means it will not be written.
    pub(crate) fn stop(&self, stopped: &AtomicBool) -> bool {
        let queued = self.queued();
        stopped.store(true, Ordering::SeqCst);
        *queued
    }

    /// Runs `write`, or returns `None` without starting it when a Stop came
    /// first.
    ///
    /// The check and the first poll of `write` are one step. That poll must
    /// queue the frame, or wait in line for the queue: a cancel sent after it
    /// then stays behind the prompt.
    pub(crate) async fn write<T>(
        &self,
        stopped: &AtomicBool,
        write: impl Future<Output = T>,
    ) -> Option<T> {
        let mut write = std::pin::pin!(write);
        let first = std::future::poll_fn(|cx| {
            let mut queued = self.queued();
            if stopped.load(Ordering::SeqCst) {
                return Poll::Ready(None);
            }
            *queued = true;
            Poll::Ready(Some(write.as_mut().poll(cx)))
        })
        .await?;
        Some(match first {
            Poll::Ready(result) => result,
            Poll::Pending => write.await,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stop_before_the_write_keeps_it_from_starting() {
        let (gate, stopped) = (StopGate::default(), AtomicBool::new(false));
        gate.prepare(&stopped);
        assert!(!gate.stop(&stopped), "nothing is with the agent yet");
        let written = gate
            .write(&stopped, async { panic!("the write must not start") })
            .await;
        assert_eq!(written, None::<()>);
    }

    #[tokio::test]
    async fn a_stop_after_the_write_cancels_at_the_agent() {
        let (gate, stopped) = (StopGate::default(), AtomicBool::new(false));
        gate.prepare(&stopped);
        assert_eq!(gate.write(&stopped, async { 1 }).await, Some(1));
        assert!(gate.stop(&stopped));
        // The next prompt starts without it.
        gate.prepare(&stopped);
        assert_eq!(gate.write(&stopped, async { 2 }).await, Some(2));
    }

    #[tokio::test]
    async fn a_stop_while_the_write_waits_in_line_comes_after_it() {
        let (gate, stopped) = (StopGate::default(), AtomicBool::new(false));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        gate.prepare(&stopped);
        let mut write = Box::pin(gate.write(&stopped, wait));
        assert!(futures::poll!(write.as_mut()).is_pending());
        assert!(gate.stop(&stopped), "the write is already in line");
        go.send(()).expect("still waiting");
        assert_eq!(write.await, Some(Ok(())));
    }
}
