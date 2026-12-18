//! Tasks that carry a thread's session or turn, spawned so a panic inside
//! one cannot leave the turn running for good (ADR-196).
//!
//! A pump, a startup, a delivery or the queue's advance runs on its own task.
//! A panic there used to end only that task: the turn stayed active, the
//! session slot stayed live, the thread read as Working and every Send queued
//! behind a turn nothing would ever finish. A guarded task catches the panic
//! at its boundary, writes it to the log, detaches the session it owned and
//! settles the turn it left as failed, so the next Send starts fresh.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::AtomicU64;

use futures::FutureExt;

use super::*;

/// What a turn a panic ended tells the person.
pub(super) const PANIC_MESSAGE: &str = "rein hit an internal error; send again to retry";

/// "No generation claimed yet" in a startup's claim cell.
const NO_CLAIM: u64 = u64::MAX;

/// Which session a guarded task owns, so its recovery detaches that one and
/// never a newer session that started in the meantime.
pub(super) enum GuardScope {
    /// A pump: the session generation it reads.
    Generation(u64),
    /// A delivery: the session it writes the prompt to.
    Session(SharedSession),
    /// A startup: the generation it claims, once it has claimed one.
    Startup(Arc<AtomicU64>),
    /// The queue's advance. It owns no session of its own: the session that
    /// carries the turn it left is detached with it.
    Thread,
}

impl GuardScope {
    /// A startup's scope, before it has claimed a generation.
    pub(super) fn startup() -> Self {
        Self::Startup(Arc::new(AtomicU64::new(NO_CLAIM)))
    }
}

tokio::task_local! {
    /// The generation the startup running on this task claimed.
    static STARTUP_CLAIM: Arc<AtomicU64>;
}

/// Records the generation a guarded startup just claimed, so a panic after
/// this point detaches exactly that session. Outside a guarded startup it
/// does nothing.
pub(super) fn note_startup_claim(generation: u64) {
    let _ = STARTUP_CLAIM.try_with(|claim| claim.store(generation, Ordering::SeqCst));
}

impl Inner {
    /// Spawns `future` for `handle`'s thread, ending the turn it carries if
    /// the future panics. The returned handle finishes normally either way.
    pub(super) fn spawn_guarded<F>(
        self: &Arc<Self>,
        handle: ThreadHandle,
        scope: GuardScope,
        label: &'static str,
        future: F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let weak = Arc::downgrade(self);
        let claim = match &scope {
            GuardScope::Startup(claim) => Some(Arc::clone(claim)),
            GuardScope::Generation(_) | GuardScope::Session(_) | GuardScope::Thread => None,
        };
        tokio::spawn(async move {
            let guarded = AssertUnwindSafe(future).catch_unwind();
            let outcome = match claim {
                Some(claim) => STARTUP_CLAIM.scope(claim, guarded).await,
                None => guarded.await,
            };
            if outcome.is_ok() {
                return;
            }
            // The process-wide hook already logged the panic's text and
            // location; this names the task and what happens next.
            tracing::error!(
                task = label,
                "a thread task panicked; ending the turn it carried"
            );
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.recover_from_panic(handle, scope).await;
        })
    }

    /// Detaches the session a panicked task owned and settles the turn it
    /// left, from the narrowest state known good: the session slot and the
    /// active turn.
    async fn recover_from_panic(self: &Arc<Self>, handle: ThreadHandle, scope: GuardScope) {
        let (settled, detached, owned, thread_id) = {
            let mut record = handle.lock().await;
            let thread_id = record.meta.thread_id.clone();
            let owned = match &scope {
                GuardScope::Generation(generation) => Some(*generation),
                GuardScope::Session(session) => record
                    .session
                    .is_live(session)
                    .then(|| record.session.generation())
                    .flatten(),
                GuardScope::Startup(claim) => {
                    let generation = claim.load(Ordering::SeqCst);
                    (generation != NO_CLAIM).then_some(generation)
                }
                GuardScope::Thread => record.session.generation(),
            };
            let mut released = false;
            let mut detached = None;
            // A pump's handle in the record is this very task: aborting it
            // (as a detach does) would cancel the recovery at its next await,
            // before the turn is settled. Forget it instead.
            if let GuardScope::Generation(generation) = &scope
                && matches!(
                    &record.session,
                    SessionSlot::Live { generation: current, .. } if current == generation
                )
            {
                record.pump = None;
            }
            if let Some(generation) = owned {
                if record.session.is_starting(generation) {
                    record.session = SessionSlot::None;
                    released = true;
                } else {
                    detached = record.detach_session(generation);
                }
            }
            // A pump that was reading a dead session's exit report: nobody
            // else will finish that report, so the dying session goes too.
            let mut dying = None;
            if let GuardScope::Generation(generation) = &scope
                && let Some(death) = record.dying_sessions.remove(generation)
            {
                dying = Some(death.session);
            }
            // A turn is ended only when nothing is left to finish it: the
            // panicked task's own session is gone, or no session is there at
            // all. A pump reading a dead session's exit report must not fail
            // the turn a fresh session is running, nor a turn still waiting
            // for the startup a Send is about to spawn.
            let unattended = matches!(record.session, SessionSlot::None)
                && (!matches!(scope, GuardScope::Generation(_))
                    || record
                        .active
                        .as_ref()
                        .is_some_and(|active| active.dispatch.state() != DispatchState::Pending));
            let orphaned = released || detached.is_some() || unattended;
            let turn_id = record
                .active
                .as_ref()
                .filter(|_| orphaned)
                .map(|active| active.turn_id.clone());
            let settled = match turn_id {
                Some(turn_id) => {
                    self.settle_turn_locked(
                        &mut record,
                        &turn_id,
                        TurnEnd::failed(PANIC_MESSAGE.into(), None, true),
                    )
                    .await
                }
                None => {
                    self.flush_dropped_approvals(&mut record).await;
                    false
                }
            };
            (settled, detached.or(dying), owned, thread_id)
        };
        // A native fork's copy gate this generation held opens now instead of
        // at its deadline. A generation that held none changes nothing.
        if let Some(generation) = owned {
            self.release_fork_copy(&thread_id, generation).await;
        }
        if let Some(detached) = detached {
            let _ = detached.lock().await.shutdown().await;
        }
        if settled {
            self.spawn_advance(handle);
        }
    }
}

/// The text that makes a test's pump panic (see `run_pump`).
#[cfg(test)]
pub(super) const TEST_PANIC_MARKER: &str = "\u{0}rein-test-panic\u{0}";
