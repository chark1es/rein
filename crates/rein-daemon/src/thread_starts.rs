//! Idempotent thread starts, keyed by a client start id (ADR-062).
//!
//! A start that makes a worktree can take minutes (a fetch from the remote),
//! and a client can lose track of it: its request times out, the connection
//! drops, or the person closes and reopens the draft. The client then sends
//! the same `create_thread` again with the same `start_id`. This registry
//! makes that safe: one start id runs at most one create.
//!
//! - A start that is still running is joined: the second request waits for
//!   the first one's outcome and gets the same answer.
//! - A start that finished recently answers again with its recorded outcome
//!   (the thread it made, or the same error), for [`KEEP_FINISHED`].
//! - Past that window, or after a daemon restart, a start that made a thread
//!   is still found through the caller's `known` lookup (the manager keeps
//!   every thread's start id in the journal).
//!
//! The create itself runs in its own task, so a request whose connection
//! drops never cancels the start that a later request is going to join.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use tokio::sync::watch;

/// Longest start id accepted. Clients send a UUID.
pub const START_ID_MAX_LEN: usize = 128;

/// How long a finished start's outcome is kept for a resend.
pub const KEEP_FINISHED: Duration = Duration::from_secs(60 * 60);

/// Most finished outcomes kept at once; the oldest go first.
pub const MAX_FINISHED: usize = 512;

/// A start id the daemon accepts: non-blank, at most [`START_ID_MAX_LEN`]
/// bytes, and printable ASCII, so it can never smuggle anything into a log.
pub fn valid_start_id(start_id: &str) -> bool {
    !start_id.trim().is_empty()
        && start_id.len() <= START_ID_MAX_LEN
        && start_id.bytes().all(|byte| byte.is_ascii_graphic())
}

enum Entry<T> {
    Running(watch::Receiver<Option<T>>),
    Finished { outcome: T, at: Instant },
}

/// What a start produced, or the refusal the person saw.
pub type ThreadStartOutcome = Result<StartedThread, rein_protocol::ProtoError>;

/// A thread a start made, as the create returned it; `None` parts when the
/// thread was found through the journal instead and must be read again.
#[derive(Clone, Debug)]
pub struct StartedThread {
    /// The thread.
    pub thread_id: rein_protocol::ThreadId,
    /// The turn its first prompt started.
    pub turn_id: Option<rein_protocol::TurnId>,
    /// Its summary when the create returned.
    pub summary: Option<rein_protocol::ThreadSummary>,
}

/// Creates in flight and recently finished, by start id.
pub struct StartRegistry<T> {
    entries: Arc<Mutex<HashMap<String, Entry<T>>>>,
}

impl<T> Default for StartRegistry<T> {
    fn default() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl<T: Clone + Send + Sync + 'static> StartRegistry<T> {
    /// Runs `start` once for `start_id` and returns its outcome, or the
    /// outcome of the start that already ran or is running under this id.
    ///
    /// `known` is asked, under the registry's lock, when this registry has no
    /// record of the id; a `Some` answer is returned without starting. It
    /// must not block.
    ///
    /// `None` means the start ended without an outcome (its task panicked or
    /// the runtime is shutting down); the id is then free to run again.
    pub async fn run<F, Fut>(
        &self,
        start_id: &str,
        known: impl FnOnce() -> Option<T>,
        start: F,
    ) -> Option<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        let mut rx = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            prune(&mut entries, Instant::now());
            match entries.get(start_id) {
                Some(Entry::Finished { outcome, .. }) => return Some(outcome.clone()),
                Some(Entry::Running(rx)) => rx.clone(),
                None => {
                    if let Some(outcome) = known() {
                        return Some(outcome);
                    }
                    let (tx, rx) = watch::channel(None);
                    entries.insert(start_id.to_owned(), Entry::Running(rx.clone()));
                    let entries = Arc::clone(&self.entries);
                    let key = start_id.to_owned();
                    let work = start();
                    tokio::spawn(async move {
                        let outcome = work.await;
                        entries
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(
                                key,
                                Entry::Finished {
                                    outcome: outcome.clone(),
                                    at: Instant::now(),
                                },
                            );
                        let _ = tx.send(Some(outcome));
                    });
                    rx
                }
            }
        };
        let answer = match rx.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone(),
            Err(_) => None,
        };
        if answer.is_none() {
            // The task ended without an outcome; forget it so a resend can
            // start again instead of waiting on a closed channel forever.
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(entries.get(start_id), Some(Entry::Running(running)) if running.has_changed().is_err())
            {
                entries.remove(start_id);
            }
        }
        answer
    }

    /// Whether this registry holds a start under this id, running or
    /// recently finished.
    ///
    /// A caller whose `known` lookup is costly or async asks this first: an
    /// id the registry holds is answered by [`Self::run`] without it.
    pub fn holds(&self, start_id: &str) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        prune(&mut entries, Instant::now());
        entries.contains_key(start_id)
    }

    /// Forgets a finished outcome so the next request under this id runs
    /// again. A running start is never forgotten.
    ///
    /// For an outcome that changed nothing and says nothing worth repeating,
    /// such as a transient storage failure: a resend should try again rather
    /// than get the same failure for an hour.
    pub fn forget_finished(&self, start_id: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(entries.get(start_id), Some(Entry::Finished { .. })) {
            entries.remove(start_id);
        }
    }

    /// Whether a start under this id is running now.
    #[cfg(test)]
    pub fn running(&self, start_id: &str) -> bool {
        matches!(
            self.entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(start_id),
            Some(Entry::Running(_))
        )
    }
}

/// Drops finished outcomes older than [`KEEP_FINISHED`], then the oldest
/// beyond [`MAX_FINISHED`]. Running starts are never dropped.
fn prune<T>(entries: &mut HashMap<String, Entry<T>>, now: Instant) {
    entries.retain(|_, entry| match entry {
        Entry::Running(_) => true,
        Entry::Finished { at, .. } => now.saturating_duration_since(*at) < KEEP_FINISHED,
    });
    let mut finished: Vec<(Instant, String)> = entries
        .iter()
        .filter_map(|(id, entry)| match entry {
            Entry::Finished { at, .. } => Some((*at, id.clone())),
            Entry::Running(_) => None,
        })
        .collect();
    if finished.len() <= MAX_FINISHED {
        return;
    }
    finished.sort();
    for (_, id) in finished.iter().take(finished.len() - MAX_FINISHED) {
        entries.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn a_concurrent_start_with_the_same_id_joins_the_first() {
        let registry = Arc::new(StartRegistry::<Result<u32, String>>::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (release, released) = tokio::sync::oneshot::channel::<()>();

        let first = {
            let registry = Arc::clone(&registry);
            let runs = Arc::clone(&runs);
            tokio::spawn(async move {
                registry
                    .run(
                        "start-1",
                        || None,
                        move || async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            let _ = released.await;
                            Ok(7)
                        },
                    )
                    .await
            })
        };
        while !registry.running("start-1") {
            tokio::task::yield_now().await;
        }
        let second = {
            let registry = Arc::clone(&registry);
            let runs = Arc::clone(&runs);
            tokio::spawn(async move {
                registry
                    .run(
                        "start-1",
                        || None,
                        move || async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            Ok(99)
                        },
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Some(Ok(7)));
        assert_eq!(second.await.unwrap(), Some(Ok(7)));
        assert_eq!(runs.load(Ordering::SeqCst), 1, "one start id runs once");
    }

    #[tokio::test]
    async fn a_start_resent_after_it_finished_gets_the_same_outcome() {
        let registry = StartRegistry::<Result<u32, String>>::default();
        let runs = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let runs = Arc::clone(&runs);
            let outcome = registry
                .run(
                    "start-2",
                    || None,
                    move || async move { Ok(runs.fetch_add(1, Ordering::SeqCst) as u32) },
                )
                .await;
            assert_eq!(outcome, Some(Ok(0)));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // A failure is an outcome too: the resend learns it, not a new try.
        let failed = registry
            .run("start-3", || None, || async { Err("no remote".to_owned()) })
            .await;
        let again = registry.run("start-3", || None, || async { Ok(1) }).await;
        assert_eq!(failed, again);
    }

    #[tokio::test]
    async fn a_start_the_caller_already_knows_is_not_run() {
        let registry = StartRegistry::<Result<u32, String>>::default();
        let outcome = registry
            .run(
                "start-4",
                || Some(Ok(5)),
                || async { panic!("must not start") },
            )
            .await;
        assert_eq!(outcome, Some(Ok(5)));
    }

    #[tokio::test]
    async fn a_dropped_caller_does_not_cancel_the_start() {
        let registry = Arc::new(StartRegistry::<Result<u32, String>>::default());
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let first = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                registry
                    .run(
                        "start-5",
                        || None,
                        move || async move {
                            let _ = released.await;
                            Ok(3)
                        },
                    )
                    .await
            })
        };
        while !registry.running("start-5") {
            tokio::task::yield_now().await;
        }
        // The connection that sent the start goes away.
        first.abort();
        let _ = first.await;
        release.send(()).unwrap();
        let resent = registry.run("start-5", || None, || async { Ok(42) }).await;
        assert_eq!(resent, Some(Ok(3)));
    }

    #[test]
    fn finished_outcomes_expire_and_are_capped() {
        let now = Instant::now();
        let mut entries: HashMap<String, Entry<u32>> = HashMap::new();
        entries.insert(
            "old".into(),
            Entry::Finished {
                outcome: 1,
                at: now - KEEP_FINISHED - Duration::from_secs(1),
            },
        );
        for index in 0..(MAX_FINISHED + 3) {
            entries.insert(
                format!("id-{index}"),
                Entry::Finished {
                    outcome: 2,
                    at: now - Duration::from_millis((MAX_FINISHED + 3 - index) as u64),
                },
            );
        }
        let (_tx, rx) = watch::channel(None);
        entries.insert("running".into(), Entry::Running(rx));
        prune(&mut entries, now);
        assert!(!entries.contains_key("old"));
        assert!(entries.contains_key("running"));
        assert!(!entries.contains_key("id-0"), "the oldest goes first");
        assert_eq!(entries.len(), MAX_FINISHED + 1);
    }

    #[test]
    fn start_ids_are_bounded_printable_text() {
        assert!(valid_start_id("0193b2c4-7d1e-7a00-8000-000000000000"));
        assert!(!valid_start_id(""));
        assert!(!valid_start_id("   "));
        assert!(!valid_start_id("a b"));
        assert!(!valid_start_id("line\nbreak"));
        assert!(!valid_start_id(&"x".repeat(START_ID_MAX_LEN + 1)));
    }
}
