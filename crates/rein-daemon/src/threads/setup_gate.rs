//! Holding a new thread's first turn until its worktree is set up (ADR-280).
//!
//! A `rein.json` step with `"async": false` must end before the agent starts.
//! The thread itself is made at once, so it shows, can be stopped and
//! survives a restart like any other; only its session's start waits here,
//! in the startup slot it already claimed. A Stop, a settle, a shutdown or a
//! restart therefore ends the wait the same way it ends any slow start.
//!
//! The wait is bounded: a step that never ends (a dev server marked as
//! blocking) delays the turn by [`FIRST_TURN_WAIT`] at most, and keeps
//! running after that. The hold lives in memory only. After a daemon restart
//! the turn starts without it, since the setup terminals ended too.

use tokio::sync::watch;

use super::*;

/// The longest a first turn waits for setup.
pub(crate) const FIRST_TURN_WAIT: Duration = Duration::from_secs(10 * 60);

/// How often a waiting startup checks that its turn is still wanted.
const RECHECK: Duration = Duration::from_millis(500);

/// The threads whose first turn waits for setup.
#[derive(Clone, Default)]
pub(super) struct SetupGates(Arc<std::sync::Mutex<HashMap<ThreadId, watch::Receiver<bool>>>>);

/// Holds one thread's first turn. Dropping it lets the turn start, so a
/// setup task that fails or panics can never strand the thread.
pub struct SetupHold {
    gates: SetupGates,
    thread_id: ThreadId,
    /// Dropped with the hold, which wakes the waiting startup.
    _open: watch::Sender<bool>,
}

impl Drop for SetupHold {
    fn drop(&mut self) {
        self.gates.lock().remove(&self.thread_id);
    }
}

impl SetupGates {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, watch::Receiver<bool>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Holds `thread_id`'s next session start until the answer is dropped.
    pub(super) fn hold(&self, thread_id: &ThreadId) -> SetupHold {
        let (open, waiting) = watch::channel(false);
        self.lock().insert(thread_id.clone(), waiting);
        SetupHold {
            gates: self.clone(),
            thread_id: thread_id.clone(),
            _open: open,
        }
    }

    fn waiting(&self, thread_id: &ThreadId) -> Option<watch::Receiver<bool>> {
        self.lock().get(thread_id).cloned()
    }
}

impl Inner {
    /// Waits until the thread's setup lets its first turn start. Answers
    /// whether the startup that claimed `generation` should go on: not once
    /// a Stop took its turn away, or a restart or shutdown moved the slot on.
    pub(super) async fn await_worktree_setup(
        &self,
        handle: &ThreadHandle,
        thread_id: &ThreadId,
        generation: u64,
    ) -> bool {
        let Some(mut waiting) = self.setup_gates.waiting(thread_id) else {
            return true;
        };
        tracing::info!(%thread_id, "the first turn waits for the worktree's setup");
        let deadline = tokio::time::Instant::now() + FIRST_TURN_WAIT;
        loop {
            // The sender only ever goes away; that is the signal.
            let done = tokio::time::timeout(RECHECK, waiting.changed())
                .await
                .is_ok_and(|changed| changed.is_err());
            {
                let mut record = handle.lock().await;
                if record.closed
                    || self.closed.load(Ordering::Relaxed)
                    || !record.session.is_starting(generation)
                {
                    return false;
                }
                if record.active.is_none() {
                    // Stopped while it waited: nothing to start. A later
                    // message claims the slot itself.
                    record.session = SessionSlot::None;
                    return false;
                }
            }
            if done {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(
                    %thread_id,
                    "the worktree's setup is still running after 10 minutes; starting the first turn beside it"
                );
                return true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropping_the_hold_opens_the_gate_and_forgets_the_thread() {
        let gates = SetupGates::default();
        let thread = ThreadId::new("thr_a");
        assert!(gates.waiting(&thread).is_none(), "no thread waits unasked");
        let hold = gates.hold(&thread);
        let mut waiting = gates.waiting(&thread).expect("held");
        assert!(gates.waiting(&ThreadId::new("thr_b")).is_none());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), waiting.changed())
                .await
                .is_err(),
            "held until the setup says so"
        );
        drop(hold);
        assert!(waiting.changed().await.is_err(), "the sender is gone");
        assert!(gates.waiting(&thread).is_none());
    }
}
