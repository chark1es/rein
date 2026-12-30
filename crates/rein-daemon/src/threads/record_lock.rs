//! The lock on one thread's record, and the gate that keeps a long job on the
//! journal's one writer from waiting behind it (ADR-263).
//!
//! Most changes journal under the thread's record lock. While the journal's
//! file is rebuilt every write waits, for minutes on a large one, and a record
//! lock held meanwhile would stop everything that walks the threads: the
//! lists, `/healthz`, a window that connects. So whoever may write
//! ([`ThreadCell::lock`], [`AppendLane::lock`]) passes the [`WriteGate`] first,
//! before the lock, and the rebuild closes that gate only while nobody is
//! past it. Whoever only reads ([`ThreadCell::read`]) never waits at it, and
//! gets a guard that cannot change the record.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use tokio::sync::{Mutex, MutexGuard, Notify, OwnedMutexGuard};

use super::{ThreadHandle, ThreadRecord};

/// Counts who may write the journal under a lock, and lets one long job keep
/// new ones out.
#[derive(Default)]
pub(super) struct WriteGate {
    state: std::sync::Mutex<GateState>,
    changed: Notify,
}

#[derive(Default)]
struct GateState {
    /// Holders of a lock taken through the gate, or waiting for that lock.
    writers: usize,
    closed: bool,
    /// The daemon is stopping: nothing waits here any more.
    given_up: bool,
}

/// One pass through the gate, for as long as the lock behind it is held.
struct WritePermit(Arc<WriteGate>);

/// The gate is closed until this drops.
pub(super) struct GateClosed(Arc<WriteGate>);

impl WriteGate {
    fn state(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn try_enter(self: &Arc<Self>) -> Option<WritePermit> {
        let mut state = self.state();
        if state.closed && !state.given_up {
            return None;
        }
        state.writers += 1;
        Some(WritePermit(Arc::clone(self)))
    }

    /// Waits while the gate is closed. Whoever is past it already may pass
    /// again (one lock taken under another): it never closes on them.
    async fn enter(self: &Arc<Self>) -> WritePermit {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(permit) = self.try_enter() {
                return permit;
            }
            changed.await;
        }
    }

    fn try_close(self: &Arc<Self>) -> Option<GateClosed> {
        let mut state = self.state();
        if state.closed || state.writers > 0 {
            return None;
        }
        state.closed = true;
        Some(GateClosed(Arc::clone(self)))
    }

    /// Closes the gate at the first moment nobody is past it.
    pub(super) async fn close(self: &Arc<Self>) -> GateClosed {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(closed) = self.try_close() {
                return closed;
            }
            changed.await;
        }
    }

    /// Keeps the gate from closing, as a write under way does.
    #[cfg(test)]
    pub(super) async fn pass(self: &Arc<Self>) -> impl Sized + use<> {
        self.enter().await
    }

    /// Lets everybody through from now on, for a daemon that is stopping.
    pub(super) fn give_up(&self) {
        self.state().given_up = true;
        self.changed.notify_waiters();
    }
}

impl Drop for WritePermit {
    fn drop(&mut self) {
        let last = {
            let mut state = self.0.state();
            state.writers -= 1;
            state.writers == 0
        };
        if last {
            self.0.changed.notify_waiters();
        }
    }
}

impl Drop for GateClosed {
    fn drop(&mut self) {
        self.0.state().closed = false;
        self.0.changed.notify_waiters();
    }
}

/// One thread's record behind its lock.
pub(super) struct ThreadCell {
    pub(super) membership: super::groups::Membership,
    record: Arc<Mutex<ThreadRecord>>,
    /// Those who want to write, in the order they came. It is held while
    /// waiting at the gate, so a thread's writes stay in order across it.
    line: Mutex<()>,
    gate: Arc<WriteGate>,
}

/// The record, held by someone who may change it.
pub(super) struct RecordGuard<'a> {
    pub(super) membership: &'a super::groups::Membership,
    // Dropped in this order: the lock goes before the pass through the gate.
    record: MutexGuard<'a, ThreadRecord>,
    _permit: WritePermit,
}

/// [`RecordGuard`] that owns its lock.
pub(super) struct OwnedRecordGuard {
    record: OwnedMutexGuard<ThreadRecord>,
    _permit: WritePermit,
}

/// The record, held by someone who only reads it.
pub(super) struct RecordRead<'a>(MutexGuard<'a, ThreadRecord>);

impl ThreadCell {
    pub(super) fn handle(record: ThreadRecord, gate: &Arc<WriteGate>) -> ThreadHandle {
        Arc::new(Self {
            membership: super::groups::Membership::new(&record.meta),
            record: Arc::new(Mutex::new(record)),
            line: Mutex::new(()),
            gate: Arc::clone(gate),
        })
    }

    /// Locks the record to change it, after the job that keeps the journal's
    /// writer, if one runs.
    pub(super) async fn lock(&self) -> RecordGuard<'_> {
        let _line = self.line.lock().await;
        let permit = self.gate.enter().await;
        RecordGuard {
            membership: &self.membership,
            record: self.record.lock().await,
            _permit: permit,
        }
    }

    /// [`Self::lock`] with a guard that can outlive the borrow.
    pub(super) async fn lock_owned(&self) -> OwnedRecordGuard {
        let _line = self.line.lock().await;
        let permit = self.gate.enter().await;
        OwnedRecordGuard {
            record: Arc::clone(&self.record).lock_owned().await,
            _permit: permit,
        }
    }

    /// Locks the record to read it, never waiting for such a job. Nothing may
    /// be journaled under this guard.
    pub(super) async fn read(&self) -> RecordRead<'_> {
        RecordRead(self.record.lock().await)
    }

    /// Locks the record for the daemon's own shutdown, which must not wait for
    /// a rebuild to end when the thread has nothing to write.
    pub(super) async fn lock_to_stop(&self) -> MutexGuard<'_, ThreadRecord> {
        self.record.lock().await
    }

    /// The record, unless somebody holds it right now.
    pub(super) fn try_lock(
        &self,
    ) -> Result<MutexGuard<'_, ThreadRecord>, tokio::sync::TryLockError> {
        self.record.try_lock()
    }
}

impl Deref for RecordGuard<'_> {
    type Target = ThreadRecord;

    fn deref(&self) -> &ThreadRecord {
        &self.record
    }
}

impl DerefMut for RecordGuard<'_> {
    fn deref_mut(&mut self) -> &mut ThreadRecord {
        &mut self.record
    }
}

impl Deref for OwnedRecordGuard {
    type Target = ThreadRecord;

    fn deref(&self) -> &ThreadRecord {
        &self.record
    }
}

impl Deref for RecordRead<'_> {
    type Target = ThreadRecord;

    fn deref(&self) -> &ThreadRecord {
        &self.0
    }
}

/// The one lane every append is committed and published in.
pub(super) struct AppendLane {
    lane: Arc<Mutex<()>>,
    gate: Arc<WriteGate>,
}

/// The lane, held by an append.
pub(super) struct AppendGuard<'a> {
    _lane: MutexGuard<'a, ()>,
    _permit: WritePermit,
}

impl AppendLane {
    pub(super) fn new(gate: &Arc<WriteGate>) -> Self {
        Self {
            lane: Arc::new(Mutex::new(())),
            gate: Arc::clone(gate),
        }
    }

    /// Takes the lane to append, after the job that keeps the journal's
    /// writer, if one runs.
    pub(super) async fn lock(&self) -> AppendGuard<'_> {
        let permit = self.gate.enter().await;
        AppendGuard {
            _lane: self.lane.lock().await,
            _permit: permit,
        }
    }

    /// Keeps appends out while the journal is read, never waiting for such a
    /// job: a client that connects during a rebuild fixes its head here.
    pub(super) async fn hold_for_read(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.lane).lock_owned().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn waits<T>(future: impl Future<Output = T>) -> bool {
        tokio::time::timeout(Duration::from_millis(50), future)
            .await
            .is_err()
    }

    #[tokio::test]
    async fn the_gate_closes_only_on_nobody_and_opens_for_everybody() {
        let gate = Arc::new(WriteGate::default());
        let first = gate.enter().await;
        assert!(waits(gate.close()).await, "a writer is past it");
        // One that waits to close stops nobody: the writer may lock again.
        let closing = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { gate.close().await })
        };
        tokio::task::yield_now().await;
        let nested = gate.enter().await;
        drop((first, nested));
        let closed = closing.await.expect("closed");
        assert!(waits(gate.enter()).await);
        assert!(waits(gate.close()).await, "one job at a time");
        drop(closed);
        drop(gate.enter().await);

        let _closed = gate.close().await;
        gate.give_up();
        drop(gate.enter().await);
    }
}
