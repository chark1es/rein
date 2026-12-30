//! One computation per key at a time, shared by every request that may use
//! its answer (ADR-125).
//!
//! A worktree listing, a git status or a folder's status badges each run
//! several git processes. Clients ask for them in bursts (every window on a
//! reconnect, every expanded folder at once), and each request used to run
//! its own copy. A [`Coalescer`] runs one at a time per key and hands its
//! answer to every request it covers.
//!
//! **Which answers a request may use.** Each request takes a ticket when it
//! arrives, and each computation records the first ticket it does not cover
//! when it starts. A computation that started after a request arrived saw
//! everything that request could have seen, so its answer is always exact for
//! it. A request that arrives while a computation runs waits for it, then
//! starts one more for everyone who arrived meanwhile: a burst costs at most
//! two runs, and nobody gets an answer older than their request.
//!
//! On top of that, a key may keep its last answer for a short `ttl`, where a
//! slightly old answer is fine and a caller invalidates it on the events that
//! change it (a worktree created or cleared, a commit, a settings save).
//! [`Coalescer::invalidate_all`] makes every answer computed before it unusable
//! for later requests, including one still running.
//!
//! Computations run on their own task, so a caller that stops waiting (its
//! own bound passed, its connection closed) never cancels one that others
//! wait on.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// Runs one computation per key at a time; see the module docs.
pub struct Coalescer<K, V> {
    slots: Mutex<HashMap<K, Slot<V>>>,
    ttl: Duration,
    /// Keys kept at most; past it, idle keys are dropped (oldest answer
    /// first), so a stream of one-off keys cannot grow this forever.
    capacity: usize,
    /// Whether an answer may be reused for `ttl`. One that is not (a
    /// listing that timed out) still answers the requests its run covers,
    /// as it would have alone, but never a later one.
    reusable: fn(&V) -> bool,
}

struct Slot<V> {
    /// The next ticket handed out.
    next: u64,
    /// Bumped by [`Coalescer::invalidate_all`]: an answer from a run started in
    /// an earlier epoch only serves the tickets it covers, never by `ttl`.
    epoch: u64,
    /// The running computation: the first ticket it does not cover, and
    /// where its answer will appear.
    running: Option<(u64, watch::Receiver<Option<V>>)>,
    /// The last answer: the first ticket it does not cover, and when it was
    /// computed.
    done: Option<Done<V>>,
}

struct Done<V> {
    covers: u64,
    epoch: u64,
    reusable: bool,
    at: Instant,
    value: V,
}

impl<V> Default for Slot<V> {
    fn default() -> Self {
        Self {
            next: 0,
            epoch: 0,
            running: None,
            done: None,
        }
    }
}

/// What a request does next, decided under the lock.
enum Step<V> {
    Answer(V),
    Wait(watch::Receiver<Option<V>>, bool),
}

impl<K, V> Coalescer<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// A coalescer whose answers may be reused for `ttl` (zero: only by the
    /// requests a run covers), keeping at most `capacity` keys.
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            ttl,
            capacity: capacity.max(1),
            reusable: |_| true,
        }
    }

    /// [`Self::new`], reusing an answer for `ttl` only when `reusable` says
    /// it may be.
    pub fn with_reusable(ttl: Duration, capacity: usize, reusable: fn(&V) -> bool) -> Self {
        Self {
            reusable,
            ..Self::new(ttl, capacity)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, Slot<V>>> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The answer for `key`, computed by `compute` unless a run this request
    /// may use is running or done.
    pub async fn get<F, Fut>(self: &Arc<Self>, key: K, compute: F) -> V
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        match self.get_within(key, None, compute).await {
            Some(value) => value,
            // Only a computation that panicked twice leaves no answer.
            None => panic!("a coalesced computation ended without an answer"),
        }
    }

    /// [`Self::get`], waiting at most `wait` (when given). `None` when the
    /// bound passed first; the run goes on and serves the next requests.
    pub async fn get_within<F, Fut>(
        self: &Arc<Self>,
        key: K,
        wait: Option<Duration>,
        compute: F,
    ) -> Option<V>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        let deadline = wait.map(|wait| tokio::time::Instant::now() + wait);
        let compute = Arc::new(compute);
        let ticket = {
            let mut slots = self.lock();
            let slot = slots.entry(key.clone()).or_default();
            let ticket = slot.next;
            slot.next += 1;
            ticket
        };
        let mut lost = 0;
        loop {
            let step = self.step(&key, ticket, &compute);
            let (mut receiver, covered) = match step {
                Step::Answer(value) => return Some(value),
                Step::Wait(receiver, covered) => (receiver, covered),
            };
            let finished = async {
                // A closed channel means the run ended without an answer
                // (it panicked); the next step starts another, once.
                while receiver.borrow_and_update().is_none() {
                    if receiver.changed().await.is_err() {
                        return false;
                    }
                }
                true
            };
            let answered = match deadline {
                Some(deadline) => match tokio::time::timeout_at(deadline, finished).await {
                    Ok(answered) => answered,
                    Err(_) => return None,
                },
                None => finished.await,
            };
            // A concurrent completion may have evicted our slot already.
            // Tickets covered by this run can always use its own answer.
            if answered && covered {
                return receiver.borrow().clone();
            }
            if !answered {
                lost += 1;
                if lost > 1 {
                    return None;
                }
            }
        }
    }

    /// Answers from a usable run, joins the running one, or starts one.
    fn step<F, Fut>(self: &Arc<Self>, key: &K, ticket: u64, compute: &Arc<F>) -> Step<V>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        // An evicted key starts over; it must still cover this ticket.
        if slot.next <= ticket {
            slot.next = ticket + 1;
        }
        if let Some(done) = &slot.done
            && (done.covers > ticket
                || (done.reusable && done.epoch == slot.epoch && done.at.elapsed() < self.ttl))
        {
            return Step::Answer(done.value.clone());
        }
        if let Some((covers, receiver)) = &slot.running {
            return Step::Wait(receiver.clone(), ticket < *covers);
        }
        // Start a run covering every ticket handed out so far.
        let covers = slot.next;
        let epoch = slot.epoch;
        let (sender, receiver) = watch::channel(None);
        slot.running = Some((covers, receiver.clone()));
        let evict = slots.len() > self.capacity;
        if evict {
            self.evict(&mut slots, key);
        }
        drop(slots);
        let this = Arc::clone(self);
        let key = key.clone();
        let compute = Arc::clone(compute);
        tokio::spawn(async move {
            // Clears `running` even when the computation panics, so the next
            // request starts a fresh one instead of waiting forever.
            let guard = RunGuard {
                owner: this,
                finished: false,
                key,
                covers,
                epoch,
            };
            let value = compute().await;
            guard.finish(value.clone());
            let _ = sender.send(Some(value));
        });
        Step::Wait(receiver, true)
    }

    /// Drops idle keys (no run, oldest answer first) until within capacity.
    fn evict(&self, slots: &mut HashMap<K, Slot<V>>, keep: &K) {
        while slots.len() > self.capacity {
            let oldest = slots
                .iter()
                .filter(|(key, slot)| *key != keep && slot.running.is_none())
                .min_by_key(|(_, slot)| slot.done.as_ref().map(|done| done.at))
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    slots.remove(&key);
                }
                None => return,
            }
        }
    }

    /// Makes every answer for `key` computed or started before now unusable
    /// for later requests. Requests already waiting still get their run's
    /// answer, which is exact for them. (The daemon only needs
    /// [`Self::invalidate_all`] today.)
    #[cfg(test)]
    pub fn invalidate(&self, key: &K) {
        if let Some(slot) = self.lock().get_mut(key) {
            slot.epoch += 1;
        }
    }

    /// Makes every answer computed or started before now unusable for later
    /// requests, for every key. Requests already waiting still get their
    /// run's answer, which is exact for them.
    pub fn invalidate_all(&self) {
        for slot in self.lock().values_mut() {
            slot.epoch += 1;
        }
    }

    /// Picker keys own open directory handles. Release expired keys
    /// without waiting for another request to trigger capacity eviction.
    pub(crate) fn expire(&self, now: Instant) {
        self.lock().retain(|_, slot| {
            slot.running.is_some()
                || slot
                    .done
                    .as_ref()
                    .is_some_and(|done| now.saturating_duration_since(done.at) < self.ttl)
        });
    }

    /// How many keys are kept (for tests).
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().len()
    }
}

/// Ends a run: records its answer, or only clears `running` if it panicked.
struct RunGuard<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    owner: Arc<Coalescer<K, V>>,
    finished: bool,
    key: K,
    covers: u64,
    epoch: u64,
}

impl<K, V> RunGuard<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn finish(mut self, value: V) {
        let mut slots = self.owner.lock();
        if let Some(slot) = slots.get_mut(&self.key) {
            slot.done = Some(Done {
                covers: self.covers,
                epoch: self.epoch,
                reusable: (self.owner.reusable)(&value),
                at: Instant::now(),
                value,
            });
            slot.running = None;
        }
        // Every other key could have been busy at admission. Trim again
        // when the value becomes idle, without waiting for another caller.
        self.owner.evict(&mut slots, &self.key);
        self.finished = true;
    }
}

impl<K, V> Drop for RunGuard<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Some(slot) = self.owner.lock().get_mut(&self.key)
            && slot.running.as_ref().map(|(covers, _)| *covers) == Some(self.covers)
        {
            slot.running = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn counter() -> Arc<AtomicU64> {
        Arc::new(AtomicU64::new(0))
    }

    /// A computation that counts its runs and takes `delay`.
    fn slow(
        runs: &Arc<AtomicU64>,
        delay: Duration,
    ) -> impl Fn() -> std::pin::Pin<Box<dyn Future<Output = u64> + Send>> + Send + Sync + 'static
    {
        let runs = Arc::clone(runs);
        move || {
            let runs = Arc::clone(&runs);
            Box::pin(async move {
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::time::sleep(delay).await;
                run
            })
        }
    }

    async fn burst(ttl: Duration) -> (u64, Vec<u64>) {
        let cache = Arc::new(Coalescer::new(ttl, 8));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::from_millis(50)));
        let requests = (0..20).map(|_| {
            let cache = Arc::clone(&cache);
            let compute = Arc::clone(&compute);
            async move { cache.get("repo", move || compute()).await }
        });
        let answers = futures::future::join_all(requests).await;
        (runs.load(Ordering::SeqCst), answers)
    }

    #[tokio::test]
    async fn a_burst_of_identical_requests_shares_its_runs() {
        // Exact: the first request starts a run before the others arrive, so
        // they share one more run that began after all of them.
        let (runs, answers) = burst(Duration::ZERO).await;
        assert_eq!(runs, 2, "{answers:?}");
        assert_eq!(answers[0], 1);
        assert!(
            answers[1..].iter().all(|answer| *answer == 2),
            "{answers:?}"
        );
        // With a ttl, an answer from a run started moments ago is fine for
        // everyone: one run.
        let (runs, answers) = burst(Duration::from_secs(5)).await;
        assert_eq!(runs, 1, "{answers:?}");
    }

    #[tokio::test]
    async fn a_request_during_a_run_gets_a_run_that_started_after_it() {
        let cache = Arc::new(Coalescer::new(Duration::ZERO, 8));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::from_millis(100)));
        let first = {
            let cache = Arc::clone(&cache);
            let compute = Arc::clone(&compute);
            tokio::spawn(async move { cache.get("repo", move || compute()).await })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        // Arrive while run 1 is going: neither may use run 1's answer.
        let late = (0..5).map(|_| {
            let cache = Arc::clone(&cache);
            let compute = Arc::clone(&compute);
            tokio::spawn(async move { cache.get("repo", move || compute()).await })
        });
        let late = futures::future::join_all(late).await;
        assert_eq!(first.await.unwrap(), 1);
        for answer in late {
            assert_eq!(answer.unwrap(), 2, "a run that began after the request");
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "the late burst shares one run"
        );
    }

    #[tokio::test]
    async fn a_fresh_answer_is_reused_until_it_is_invalidated() {
        let cache = Arc::new(Coalescer::new(Duration::from_secs(60), 8));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::ZERO));
        let ask = || {
            let compute = Arc::clone(&compute);
            cache.get("repo", move || compute())
        };
        assert_eq!(ask().await, 1);
        assert_eq!(ask().await, 1, "within the ttl");
        cache.invalidate(&"repo");
        assert_eq!(ask().await, 2, "invalidated");
        assert_eq!(ask().await, 2);
        cache.invalidate_all();
        assert_eq!(ask().await, 3);
    }

    #[tokio::test]
    async fn invalidating_during_a_run_keeps_its_answer_from_later_requests() {
        let cache = Arc::new(Coalescer::new(Duration::from_secs(60), 8));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::from_millis(80)));
        let first = {
            let cache = Arc::clone(&cache);
            let compute = Arc::clone(&compute);
            tokio::spawn(async move { cache.get("repo", move || compute()).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        cache.invalidate(&"repo");
        assert_eq!(first.await.unwrap(), 1, "the waiting request keeps its run");
        let compute2 = Arc::clone(&compute);
        assert_eq!(cache.get("repo", move || compute2()).await, 2);
    }

    #[tokio::test]
    async fn a_bounded_wait_gives_up_and_the_run_still_serves_others() {
        let cache = Arc::new(Coalescer::new(Duration::from_secs(60), 8));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::from_millis(200)));
        let c1 = Arc::clone(&compute);
        let gave_up = cache
            .get_within("repo", Some(Duration::from_millis(20)), move || c1())
            .await;
        assert_eq!(gave_up, None);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let c2 = Arc::clone(&compute);
        assert_eq!(cache.get("repo", move || c2()).await, 1, "the ttl answer");
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the run was not cancelled");
    }

    #[tokio::test]
    async fn a_panicking_run_does_not_wedge_the_key() {
        let cache: Arc<Coalescer<&str, u64>> = Arc::new(Coalescer::new(Duration::ZERO, 8));
        let tries = counter();
        let flaky = {
            let tries = Arc::clone(&tries);
            move || {
                let tries = Arc::clone(&tries);
                async move {
                    if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                        panic!("first run fails");
                    }
                    7
                }
            }
        };
        assert_eq!(cache.get("repo", flaky).await, 7);
        assert_eq!(tries.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_answer_that_may_not_be_reused_serves_only_its_own_requests() {
        // Even answers are "complete"; odd ones (a timed-out listing) are not.
        let cache = Arc::new(Coalescer::with_reusable(
            Duration::from_secs(60),
            8,
            |answer: &u64| answer % 2 == 0,
        ));
        let runs = counter();
        let compute = Arc::new(slow(&runs, Duration::ZERO));
        let ask = || {
            let compute = Arc::clone(&compute);
            cache.get("repo", move || compute())
        };
        assert_eq!(ask().await, 1, "the run's own request gets its answer");
        assert_eq!(ask().await, 2, "an incomplete answer is never reused");
        assert_eq!(ask().await, 2, "a complete one is");
    }

    #[tokio::test]
    async fn concurrent_builds_drop_excess_snapshots_as_they_finish() {
        let cache = Arc::new(Coalescer::new(Duration::from_secs(60), 3));
        let together = Arc::new(tokio::sync::Barrier::new(8));
        let runs = counter();
        let requests = (0..8).map(|key| {
            let together = together.clone();
            let runs = runs.clone();
            cache.get(key, move || {
                let together = together.clone();
                let runs = runs.clone();
                async move {
                    assert!(
                        runs.fetch_add(1, Ordering::SeqCst) < 8,
                        "an evicted answer was recomputed"
                    );
                    together.wait().await;
                    key
                }
            })
        });
        assert_eq!(
            futures::future::join_all(requests).await,
            (0..8).collect::<Vec<_>>()
        );
        assert!(cache.len() <= 3);
    }

    #[tokio::test]
    async fn idle_keys_past_capacity_are_dropped() {
        let cache = Arc::new(Coalescer::new(Duration::from_secs(60), 3));
        for key in 0..10u32 {
            cache.get(key, move || async move { key }).await;
        }
        assert!(cache.len() <= 3, "{}", cache.len());
    }
}
