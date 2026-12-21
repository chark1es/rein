//! A daemon's activity frames, handled off its socket's read loop (ADR-218).
//!
//! Every activity frame used to cost two database round trips (is the
//! machine switched on, and the push de-duplication claim) awaited inside the
//! socket's read loop, so while Postgres was slow nothing else that daemon
//! sent was read: every thread stream, terminal and preview from that
//! computer stalled with it. Now the read loop only parses the frame and
//! leaves it here; one task per computer does the database work.
//!
//! There is one queue per computer, not per socket, and at most one task
//! drains it. A daemon that reconnects while its old socket's frames still
//! wait (a slow database, or the cap below) adds its new frames to the same
//! queue, so a newer state for a thread replaces the older one waiting, and
//! frames are handled strictly in the order they were read. Two queues for
//! one computer let an old socket's stale "needs approval" land after the new
//! socket's "working", and every reconnect added another queue.
//!
//! The queue keeps each thread's latest finish and, after it, its latest other
//! state: a finish is never replaced by the next turn's start, which the alerts
//! need to see after it. It is bounded in frames ([`ACTIVITY_QUEUE_THREADS`])
//! and in bytes ([`ACTIVITY_QUEUE_BYTES`], replacements included); past either
//! the oldest waiting frame goes. Each frame is bounded before it is queued
//! ([`bounded`]): ids longer than [`ACTIVITY_ID_BYTES`] are refused, and the
//! title and project are cut to [`ACTIVITY_TEXT_BYTES`], far more than an
//! alert shows.
//!
//! The task also caps how many frames each computer turns into alerts
//! ([`crate::config::RateLimits::activity_per_minute`], t3code #50824). Over
//! the cap it waits for the window to reset while frames keep coalescing, so a
//! thread that flaps between states costs one alert per window, not one per
//! frame. The daemon needs no change and is told once per window.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rein_protocol::AgentActivity;
use uuid::Uuid;

use crate::rate_limit::RateLimiter;

/// The most frames one computer may have waiting (a thread holds at most two:
/// a finish and the state after it).
pub const ACTIVITY_QUEUE_THREADS: usize = 256;

/// The most bytes of activity one computer may have waiting, counted by
/// [`cost`].
pub const ACTIVITY_QUEUE_BYTES: usize = 128 * 1024;

/// The largest activity payload the relay reads; a larger frame is refused
/// before it is parsed. Generous, because a thread's title is the daemon's to
/// choose; the payload is dropped once parsed and [`bounded`] decides what is
/// kept.
pub const ACTIVITY_PAYLOAD_BYTES: usize = 64 * 1024;

/// The longest thread id or transition id an activity frame may carry.
pub const ACTIVITY_ID_BYTES: usize = 128;

/// The longest title or project name kept from an activity frame. An alert
/// shows at most 120 characters of either.
pub const ACTIVITY_TEXT_BYTES: usize = 1024;

/// What one queued frame is counted as, beyond its strings.
const ACTIVITY_OVERHEAD_BYTES: usize = 128;

/// The window [`crate::config::RateLimits::activity_per_minute`] counts in.
pub const ACTIVITY_WINDOW: Duration = Duration::from_secs(60);

/// The rate-limiter bucket for activity frames.
const ACTIVITY_BUCKET: &str = "relay_activity";

/// Why an activity frame was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The payload is larger than [`ACTIVITY_PAYLOAD_BYTES`].
    TooLarge,
    /// A thread or transition id is longer than [`ACTIVITY_ID_BYTES`].
    IdTooLong,
}

/// Checks a daemon's activity payload's size before it is parsed.
pub fn payload_fits(payload: &[u8]) -> Result<(), Refused> {
    if payload.len() > ACTIVITY_PAYLOAD_BYTES {
        return Err(Refused::TooLarge);
    }
    Ok(())
}

/// Refuses an activity whose ids are too long and cuts its title and project
/// to [`ACTIVITY_TEXT_BYTES`], so what waits is small whatever was sent.
pub fn bounded(mut activity: AgentActivity) -> Result<AgentActivity, Refused> {
    if activity.thread_id.as_str().len() > ACTIVITY_ID_BYTES
        || activity.transition.len() > ACTIVITY_ID_BYTES
    {
        return Err(Refused::IdTooLong);
    }
    cut(&mut activity.thread_title, ACTIVITY_TEXT_BYTES);
    cut(&mut activity.project_name, ACTIVITY_TEXT_BYTES);
    activity.thread_title.shrink_to_fit();
    activity.project_name.shrink_to_fit();
    Ok(activity)
}

/// Cuts `text` to at most `max` bytes, on a character boundary.
fn cut(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// What one waiting activity counts against [`ACTIVITY_QUEUE_BYTES`].
pub fn cost(activity: &AgentActivity) -> usize {
    ACTIVITY_OVERHEAD_BYTES
        + activity.thread_id.as_str().len()
        + activity.thread_title.len()
        + activity.project_name.len()
        + activity.transition.len()
}

/// One activity frame waiting for the database, with who sent it.
#[derive(Debug)]
pub struct Waiting {
    pub activity: AgentActivity,
    pub user_id: Uuid,
    pub machine_id: Option<Uuid>,
    /// The socket it was read from, told if the cap holds it back.
    pub connection: Uuid,
}

#[derive(Debug, Default)]
struct State {
    waiting: VecDeque<(Waiting, usize)>,
    bytes: usize,
    /// The socket that sent the newest frame.
    last_connection: Option<Uuid>,
    /// A task is draining this queue.
    running: bool,
}

/// One computer's activity frames waiting for the database.
#[derive(Debug, Default)]
pub struct ActivityQueue {
    state: Mutex<State>,
}

impl ActivityQueue {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Leaves one frame. Returns whether a task must be started.
    ///
    /// A thread keeps at most its latest finish and, after it, its latest
    /// other state (ADR-218, amended 2026-12-21). A finish replaces whatever
    /// the thread had waiting, in the place of the first; another state
    /// replaces the thread's waiting non-finish in its place, or goes behind
    /// a waiting finish. A finish followed by the next turn's `working` used
    /// to leave only `working`, so the finish never reached the alerts: an
    /// iPhone, which gets no `working`, was told nothing.
    fn push(&self, waiting: Waiting) -> bool {
        let mut state = self.state();
        let cost = cost(&waiting.activity);
        state.last_connection = Some(waiting.connection);
        let thread = waiting.activity.thread_id.clone();
        let same = |held: &Waiting| held.activity.thread_id == thread;
        if waiting.activity.state.is_terminal() {
            if let Some(index) = state.waiting.iter().position(|(held, _)| same(held)) {
                let old = std::mem::replace(&mut state.waiting[index], (waiting, cost)).1;
                state.bytes = state.bytes - old + cost;
                // Anything else the thread had waiting is older than this
                // finish, and replaced by it.
                let mut dropped = 0;
                let mut position = 0;
                state.waiting.retain(|(held, held_cost)| {
                    let keep = position <= index || !same(held);
                    position += 1;
                    if !keep {
                        dropped += held_cost;
                    }
                    keep
                });
                state.bytes -= dropped;
            } else {
                state.waiting.push_back((waiting, cost));
                state.bytes += cost;
            }
        } else if let Some(index) = state
            .waiting
            .iter()
            .position(|(held, _)| same(held) && !held.activity.state.is_terminal())
        {
            let old = std::mem::replace(&mut state.waiting[index], (waiting, cost)).1;
            state.bytes = state.bytes - old + cost;
        } else {
            state.waiting.push_back((waiting, cost));
            state.bytes += cost;
        }
        while state.waiting.len() > 1
            && (state.waiting.len() > ACTIVITY_QUEUE_THREADS || state.bytes > ACTIVITY_QUEUE_BYTES)
        {
            if let Some((_, dropped)) = state.waiting.pop_front() {
                state.bytes -= dropped;
                tracing::warn!("a computer's activity queue is full; dropped its oldest frame");
            }
        }
        !std::mem::replace(&mut state.running, true)
    }

    fn pop(&self) -> Option<Waiting> {
        let mut state = self.state();
        let (waiting, cost) = state.waiting.pop_front()?;
        state.bytes -= cost;
        Some(waiting)
    }

    fn last_connection(&self) -> Option<Uuid> {
        self.state().last_connection
    }

    /// How many frames wait.
    pub fn len(&self) -> usize {
        self.state().waiting.len()
    }

    /// Whether no frame waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes waiting frames count, by [`cost`].
    pub fn bytes(&self) -> usize {
        self.state().bytes
    }
}

/// Every computer's activity queue, by computer (ADR-218).
#[derive(Debug, Default)]
pub struct ActivityHub {
    queues: Mutex<HashMap<String, Arc<ActivityQueue>>>,
}

impl ActivityHub {
    fn queues(&self) -> MutexGuard<'_, HashMap<String, Arc<ActivityQueue>>> {
        self.queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Leaves a frame on `key`'s queue. Returns the queue when no task drains
    /// it yet: the caller starts one with [`drain`].
    pub fn push(&self, key: &str, waiting: Waiting) -> Option<Arc<ActivityQueue>> {
        let mut queues = self.queues();
        let queue = Arc::clone(queues.entry(key.to_owned()).or_default());
        queue.push(waiting).then_some(queue)
    }

    /// Drops the frames `connection` left on `key`'s queue that still wait,
    /// for a socket whose sign-in ended or whose device is gone.
    pub fn discard(&self, key: &str, connection: Uuid) {
        let queues = self.queues();
        let Some(queue) = queues.get(key) else {
            return;
        };
        let mut state = queue.state();
        state
            .waiting
            .retain(|(waiting, _)| waiting.connection != connection);
        state.bytes = state.waiting.iter().map(|(_, cost)| cost).sum();
    }

    /// Ends `queue`'s task if nothing waits; the queue is forgotten with it.
    /// Taken under the hub's lock, so a frame pushed meanwhile either is seen
    /// here or starts a new task.
    fn retire(&self, key: &str, queue: &Arc<ActivityQueue>) -> bool {
        let mut queues = self.queues();
        let mut state = queue.state();
        if !state.waiting.is_empty() {
            return false;
        }
        state.running = false;
        drop(state);
        if queues
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, queue))
        {
            queues.remove(key);
        }
        true
    }

    /// The queue for `key`, if one exists, for tests.
    pub fn queue(&self, key: &str) -> Option<Arc<ActivityQueue>> {
        self.queues().get(key).cloned()
    }

    /// How many computers have a queue.
    pub fn len(&self) -> usize {
        self.queues().len()
    }

    /// Whether no computer has a queue.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Runs `key`'s frames through `process`, at most `limit` per
/// [`ACTIVITY_WINDOW`] (zero for no cap), until nothing waits. `on_limited`
/// is called once each time the cap is reached, with how long until the
/// window resets and the socket that sent the newest frame.
pub async fn drain<L, LF, P, F>(
    hub: &ActivityHub,
    key: &str,
    queue: Arc<ActivityQueue>,
    rate: &RateLimiter,
    limit: u32,
    mut on_limited: L,
    mut process: P,
) where
    L: FnMut(Duration, Option<Uuid>) -> LF,
    LF: Future<Output = ()>,
    P: FnMut(Waiting) -> F,
    F: Future<Output = ()>,
{
    loop {
        if queue.is_empty() && hub.retire(key, &queue) {
            return;
        }
        let now = tokio::time::Instant::now().into_std();
        if let Err(retry) = rate.try_check_at(ACTIVITY_BUCKET, key, limit, ACTIVITY_WINDOW, now) {
            on_limited(retry, queue.last_connection()).await;
            // Frames keep arriving and coalescing meanwhile; the latest
            // per thread goes once the window has room.
            tokio::time::sleep(retry).await;
            continue;
        }
        // Only this task pops, so the frame seen above is still there.
        if let Some(waiting) = queue.pop() {
            process(waiting).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each rate-limit notice a drain sends: the retry delay and the socket it went to.
    type LimitedLog = Arc<Mutex<Vec<(Duration, Option<Uuid>)>>>;

    fn activity(thread: &str, transition: &str) -> AgentActivity {
        AgentActivity {
            thread_id: rein_protocol::ThreadId::new(thread),
            thread_title: "A thread".into(),
            project_name: "rein".into(),
            state: rein_protocol::AgentAlertState::Approval,
            at: chrono::Utc::now(),
            transition: transition.into(),
        }
    }

    fn waiting(thread: &str, transition: &str, connection: Uuid) -> Waiting {
        Waiting {
            activity: activity(thread, transition),
            user_id: Uuid::nil(),
            machine_id: None,
            connection,
        }
    }

    #[test]
    fn a_newer_frame_for_a_waiting_thread_replaces_it_in_place() {
        let queue = ActivityQueue::default();
        let socket = Uuid::now_v7();
        assert!(
            queue.push(waiting("a", "1", socket)),
            "the first starts a task"
        );
        assert!(!queue.push(waiting("b", "1", socket)));
        assert!(!queue.push(waiting("a", "2", socket)));
        assert_eq!(queue.len(), 2);
        let first = queue.pop().unwrap().activity;
        assert_eq!(
            (first.thread_id.as_str(), first.transition.as_str()),
            ("a", "2")
        );
        assert_eq!(queue.pop().unwrap().activity.thread_id.as_str(), "b");
        assert_eq!(queue.bytes(), 0);
    }

    fn in_state(
        thread: &str,
        transition: &str,
        state: rein_protocol::AgentAlertState,
        connection: Uuid,
    ) -> Waiting {
        let mut frame = waiting(thread, transition, connection);
        frame.activity.state = state;
        frame
    }

    fn drained(queue: &ActivityQueue) -> Vec<(String, String)> {
        std::iter::from_fn(|| queue.pop())
            .map(|frame| {
                (
                    frame.activity.thread_id.as_str().to_owned(),
                    frame.activity.transition,
                )
            })
            .collect()
    }

    #[test]
    fn a_waiting_finish_is_kept_ahead_of_the_next_turn() {
        use rein_protocol::AgentAlertState::{Approval, Completed, Failed, Working};
        let queue = ActivityQueue::default();
        let socket = Uuid::now_v7();
        queue.push(in_state("a", "ask", Approval, socket));
        queue.push(in_state("b", "1", Approval, socket));
        // The finish replaces the request in its place; the next turn's
        // start and request go behind it, the later replacing the earlier.
        queue.push(in_state("a", "done", Completed, socket));
        queue.push(in_state("a", "run", Working, socket));
        queue.push(in_state("a", "ask-2", Approval, socket));
        assert_eq!(queue.len(), 3);
        assert_eq!(
            queue.bytes(),
            [("a", "done"), ("b", "1"), ("a", "ask-2")]
                .iter()
                .map(|(thread, transition)| cost(&activity(thread, transition)))
                .sum::<usize>()
        );
        assert_eq!(
            drained(&queue),
            [("a", "done"), ("b", "1"), ("a", "ask-2")]
                .map(|(thread, transition)| (thread.to_owned(), transition.to_owned()))
        );
        assert_eq!(queue.bytes(), 0);

        // A later finish replaces everything the thread had waiting.
        queue.push(in_state("a", "done", Completed, socket));
        queue.push(in_state("a", "run", Working, socket));
        queue.push(in_state("a", "failed", Failed, socket));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.bytes(), cost(&activity("a", "failed")));
        assert_eq!(drained(&queue), [("a".to_owned(), "failed".to_owned())]);
    }

    #[tokio::test]
    async fn a_finish_and_the_next_turn_both_reach_a_busy_worker() {
        use rein_protocol::AgentAlertState::{Completed, Working};
        let hub = Arc::new(ActivityHub::default());
        let rate = Arc::new(RateLimiter::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let socket = Uuid::now_v7();
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let (started, busy) = tokio::sync::oneshot::channel::<()>();
        let queue = hub
            .push("m", in_state("other", "1", Completed, socket))
            .expect("a task starts");
        let task = {
            let (hub, rate, seen) = (Arc::clone(&hub), Arc::clone(&rate), Arc::clone(&seen));
            let mut gate = Some((started, held));
            tokio::spawn(async move {
                drain(
                    &hub,
                    "m",
                    queue,
                    &rate,
                    0,
                    |_, _| std::future::ready(()),
                    |frame| {
                        let gate = gate.take();
                        let seen = Arc::clone(&seen);
                        async move {
                            // The first lookup stalls (a slow database).
                            if let Some((started, held)) = gate {
                                let _ = started.send(());
                                let _ = held.await;
                            }
                            seen.lock().unwrap().push((
                                frame.activity.thread_id.as_str().to_owned(),
                                frame.activity.transition,
                            ));
                        }
                    },
                )
                .await
            })
        };
        busy.await.unwrap();
        // While it stalls, a thread finishes and its next turn starts.
        assert!(
            hub.push("m", in_state("th", "done", Completed, socket))
                .is_none()
        );
        assert!(
            hub.push("m", in_state("th", "run", Working, socket))
                .is_none()
        );
        let _ = release.send(());
        task.await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            [("other", "1"), ("th", "done"), ("th", "run")]
                .map(|(thread, transition)| (thread.to_owned(), transition.to_owned())),
            "the finish was lost to the next turn's start"
        );
    }

    #[test]
    fn the_queue_holds_a_bounded_number_of_threads() {
        let queue = ActivityQueue::default();
        let socket = Uuid::now_v7();
        for n in 0..ACTIVITY_QUEUE_THREADS + 10 {
            queue.push(waiting(&format!("t{n}"), "1", socket));
        }
        assert_eq!(queue.len(), ACTIVITY_QUEUE_THREADS);
        assert_eq!(queue.pop().unwrap().activity.thread_id.as_str(), "t10");
    }

    #[test]
    fn oversized_but_valid_frames_are_cut_refused_or_counted_against_the_byte_budget() {
        // A payload past the limit is never parsed.
        assert_eq!(
            payload_fits(&vec![b' '; ACTIVITY_PAYLOAD_BYTES + 1]),
            Err(Refused::TooLarge)
        );
        assert_eq!(payload_fits(&vec![b' '; ACTIVITY_PAYLOAD_BYTES]), Ok(()));
        // Long ids are refused; long text is cut on a character boundary.
        let mut long_id = activity(&"t".repeat(ACTIVITY_ID_BYTES + 1), "1");
        assert_eq!(bounded(long_id.clone()).unwrap_err(), Refused::IdTooLong);
        long_id.thread_id = rein_protocol::ThreadId::new("t");
        long_id.transition = "x".repeat(ACTIVITY_ID_BYTES + 1);
        assert_eq!(bounded(long_id).unwrap_err(), Refused::IdTooLong);
        let mut wordy = activity("t", "1");
        wordy.thread_title = "é".repeat(ACTIVITY_TEXT_BYTES);
        wordy.project_name = "p".repeat(ACTIVITY_PAYLOAD_BYTES);
        let wordy = bounded(wordy).unwrap();
        assert!(wordy.thread_title.len() <= ACTIVITY_TEXT_BYTES);
        assert!(wordy.thread_title.chars().all(|c| c == 'é'));
        assert_eq!(wordy.project_name.len(), ACTIVITY_TEXT_BYTES);

        // The largest frames that pass still fit the byte budget: the
        // oldest go first, and a replacement is counted at its new size.
        let queue = ActivityQueue::default();
        let socket = Uuid::now_v7();
        let big = |n: usize| {
            let mut big = activity(&format!("{n:0>width$}", width = ACTIVITY_ID_BYTES), "1");
            big.thread_title = "x".repeat(ACTIVITY_TEXT_BYTES);
            big.project_name = "y".repeat(ACTIVITY_TEXT_BYTES);
            Waiting {
                activity: bounded(big).unwrap(),
                user_id: Uuid::nil(),
                machine_id: None,
                connection: socket,
            }
        };
        for n in 0..ACTIVITY_QUEUE_THREADS {
            queue.push(big(n));
            assert!(queue.bytes() <= ACTIVITY_QUEUE_BYTES);
        }
        let per = cost(&big(0).activity);
        assert_eq!(queue.len(), ACTIVITY_QUEUE_BYTES / per);
        assert_eq!(queue.bytes(), queue.len() * per);
        // Replacing the newest with a small frame frees its bytes.
        let newest = ACTIVITY_QUEUE_THREADS - 1;
        queue.push(waiting(
            &format!("{newest:0>width$}", width = ACTIVITY_ID_BYTES),
            "2",
            socket,
        ));
        assert_eq!(queue.len(), ACTIVITY_QUEUE_BYTES / per);
        assert!(queue.bytes() < (ACTIVITY_QUEUE_BYTES / per) * per);
    }

    #[test]
    fn one_queue_per_computer_and_a_retired_queue_is_forgotten() {
        let hub = ActivityHub::default();
        let (old, new) = (Uuid::now_v7(), Uuid::now_v7());
        let queue = hub
            .push("m", waiting("a", "1", old))
            .expect("a task starts");
        assert!(
            hub.push("m", waiting("a", "2", new)).is_none(),
            "a reconnect added a second task for the same computer"
        );
        assert!(hub.push("other", waiting("a", "1", new)).is_some());
        assert_eq!(hub.len(), 2);
        assert!(!hub.retire("m", &queue), "retired with a frame waiting");
        assert_eq!(queue.pop().unwrap().activity.transition, "2");
        assert!(hub.retire("m", &queue));
        assert!(hub.queue("m").is_none());
        // The next frame starts a fresh task.
        assert!(hub.push("m", waiting("a", "3", new)).is_some());
    }

    #[test]
    fn discarding_drops_only_that_sockets_frames() {
        let hub = ActivityHub::default();
        let (old, new) = (Uuid::now_v7(), Uuid::now_v7());
        hub.push("m", waiting("a", "1", old));
        hub.push("m", waiting("b", "1", new));
        hub.push("m", waiting("c", "1", old));
        hub.discard("m", old);
        let queue = hub.queue("m").unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.bytes(), cost(&activity("b", "1")));
        assert_eq!(queue.pop().unwrap().activity.thread_id.as_str(), "b");
    }

    /// Runs `hub`'s queue for `key` to the end, recording what goes through.
    fn spawn_drain(
        hub: &Arc<ActivityHub>,
        key: &'static str,
        queue: Arc<ActivityQueue>,
        rate: &Arc<RateLimiter>,
        limit: u32,
        seen: &Arc<Mutex<Vec<(String, String)>>>,
        limited: &LimitedLog,
    ) -> tokio::task::JoinHandle<()> {
        let (hub, rate, seen, limited) = (
            Arc::clone(hub),
            Arc::clone(rate),
            Arc::clone(seen),
            Arc::clone(limited),
        );
        tokio::spawn(async move {
            drain(
                &hub,
                key,
                queue,
                &rate,
                limit,
                |retry, connection| {
                    limited.lock().unwrap().push((retry, connection));
                    std::future::ready(())
                },
                |waiting| {
                    let seen = Arc::clone(&seen);
                    async move {
                        // A database round trip per frame.
                        tokio::time::sleep(Duration::from_millis(1)).await;
                        seen.lock().unwrap().push((
                            waiting.activity.thread_id.as_str().to_owned(),
                            waiting.activity.transition.clone(),
                        ));
                    }
                },
            )
            .await
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_flood_past_the_cap_sends_the_cap_then_each_threads_latest_once() {
        // 500 frames from 5 flapping threads in 25 s, capped at 120 a
        // minute: 120 go through, the rest coalesce to one latest frame per
        // thread, sent when the window resets.
        let hub = Arc::new(ActivityHub::default());
        let rate = Arc::new(RateLimiter::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let limited = Arc::new(Mutex::new(Vec::new()));
        let socket = Uuid::now_v7();
        let mut task: Option<tokio::task::JoinHandle<()>> = None;
        // A frame every 50 ms for 25 s: the database keeps up, so only the
        // cap holds them back. A task that emptied its queue ends; the next
        // frame starts another, never two at once.
        for n in 0..500 {
            let frame = waiting(&format!("t{}", n % 5), &n.to_string(), socket);
            if let Some(queue) = hub.push("machine", frame) {
                assert!(
                    task.as_ref().is_none_or(|task| task.is_finished()),
                    "two tasks drained one computer's queue"
                );
                task = Some(spawn_drain(
                    &hub, "machine", queue, &rate, 120, &seen, &limited,
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(seen.lock().unwrap().len(), 120, "the cap did not hold");
        assert!(
            hub.queue("machine").unwrap().len() <= 5,
            "the waiting frames did not coalesce"
        );
        {
            let limited = limited.lock().unwrap();
            assert_eq!(limited.len(), 1, "told once per window");
            assert_eq!(limited[0].1, Some(socket), "the sender is told");
        }

        tokio::time::sleep(ACTIVITY_WINDOW).await;
        task.unwrap().await.unwrap();
        assert!(hub.is_empty(), "the drained queue was kept");
        let seen = seen.lock().unwrap();
        // Every thread's last state got through.
        for thread in 0..5 {
            let last = (495 + thread).to_string();
            assert_eq!(
                seen.iter()
                    .rev()
                    .find(|(id, _)| *id == format!("t{thread}"))
                    .map(|(_, transition)| transition.as_str()),
                Some(last.as_str())
            );
        }
        assert_eq!(seen.len(), 125, "the cap, then one latest frame per thread");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_while_throttled_leaves_only_the_newest_state() {
        // The old socket's "approval" waits behind the cap when the daemon
        // reconnects and reports the thread "working". One queue for the
        // computer means the newer state replaces the older one, and only
        // it is turned into an alert once the window has room.
        let hub = Arc::new(ActivityHub::default());
        let rate = Arc::new(RateLimiter::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let limited = Arc::new(Mutex::new(Vec::new()));
        let (old, new) = (Uuid::now_v7(), Uuid::now_v7());
        let queue = hub.push("m", waiting("busy", "fill", old)).unwrap();
        assert!(hub.push("m", waiting("th", "approval", old)).is_none());
        let task = spawn_drain(&hub, "m", queue, &rate, 1, &seen, &limited);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(seen.lock().unwrap().len(), 1, "the window's one frame");
        assert_eq!(limited.lock().unwrap().len(), 1, "the cap holds the frame");
        // The old socket ends normally; the daemon is back on a new one.
        assert!(
            hub.push("m", waiting("th", "working", new)).is_none(),
            "the reconnect started a second task"
        );

        tokio::time::sleep(ACTIVITY_WINDOW).await;
        task.await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(
            *seen,
            [
                ("busy".to_owned(), "fill".to_owned()),
                ("th".to_owned(), "working".to_owned())
            ],
            "a stale state reached the alerts"
        );
        assert_eq!(limited.lock().unwrap()[0].1, Some(old));
    }

    #[tokio::test]
    async fn a_task_ends_once_its_queue_is_empty() {
        let hub = Arc::new(ActivityHub::default());
        let rate = Arc::new(RateLimiter::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let limited = Arc::new(Mutex::new(Vec::new()));
        let socket = Uuid::now_v7();
        let queue = hub.push("k", waiting("a", "1", socket)).unwrap();
        hub.push("k", waiting("b", "1", socket));
        spawn_drain(&hub, "k", queue, &rate, 0, &seen, &limited)
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(hub.is_empty());
    }
}
