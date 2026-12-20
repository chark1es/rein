//! A daemon's activity frames, handled off its socket's read loop (ADR-218).
//!
//! Every activity frame used to cost two database round trips (is the
//! machine switched on, and the push de-duplication claim) awaited inside the
//! socket's read loop, so while Postgres was slow nothing else that daemon
//! sent was read: every thread stream, terminal and preview from that
//! computer stalled with it. Now the read loop only parses the frame and
//! leaves it here; one task per daemon socket does the database work.
//!
//! The queue keeps the latest state per thread, the rule the daemon's own
//! outbox uses: a frame waiting behind a slow database is replaced by a newer
//! one for the same thread. It holds at most [`ACTIVITY_QUEUE_THREADS`]
//! threads; past that the oldest waiting frame goes.
//!
//! The task also caps how many frames each computer turns into alerts
//! ([`crate::config::RateLimits::activity_per_minute`], t3code #50824). Over
//! the cap it waits for the window to reset while frames keep coalescing, so a
//! thread that flaps between states costs one alert per window, not one per
//! frame. The daemon needs no change and is told once per window.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use rein_protocol::AgentActivity;
use tokio::sync::Notify;

use crate::rate_limit::RateLimiter;

/// The most threads one daemon socket may have activity waiting for.
pub const ACTIVITY_QUEUE_THREADS: usize = 256;

/// The window [`crate::config::RateLimits::activity_per_minute`] counts in.
pub const ACTIVITY_WINDOW: Duration = Duration::from_secs(60);

/// The rate-limiter bucket for activity frames.
const ACTIVITY_BUCKET: &str = "relay_activity";

#[derive(Debug, Default)]
struct State {
    waiting: VecDeque<AgentActivity>,
    closed: bool,
}

/// One daemon socket's activity frames waiting for the database.
#[derive(Debug, Default)]
pub struct ActivityQueue {
    state: Mutex<State>,
    wake: Notify,
}

impl ActivityQueue {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Leaves one frame for the task. Never waits. A frame for a thread that
    /// already has one waiting replaces it in its place.
    pub fn push(&self, activity: AgentActivity) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        if let Some(waiting) = state
            .waiting
            .iter_mut()
            .find(|waiting| waiting.thread_id == activity.thread_id)
        {
            *waiting = activity;
        } else {
            if state.waiting.len() >= ACTIVITY_QUEUE_THREADS {
                state.waiting.pop_front();
                tracing::warn!("a daemon's activity queue is full; dropped its oldest frame");
            }
            state.waiting.push_back(activity);
        }
        drop(state);
        self.wake.notify_one();
    }

    /// No more frames are taken. With `discard`, the waiting ones are dropped
    /// too (the socket's sign-in ended); otherwise the task finishes them.
    pub fn close(&self, discard: bool) {
        let mut state = self.state();
        state.closed = true;
        if discard {
            state.waiting.clear();
        }
        drop(state);
        self.wake.notify_one();
    }

    /// How many frames wait.
    pub fn len(&self) -> usize {
        self.state().waiting.len()
    }

    /// Whether no frame waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Waits until a frame waits (`true`) or the queue is closed and empty
    /// (`false`).
    async fn ready(&self) -> bool {
        loop {
            let notified = self.wake.notified();
            {
                let state = self.state();
                if !state.waiting.is_empty() {
                    return true;
                }
                if state.closed {
                    return false;
                }
            }
            notified.await;
        }
    }

    fn pop(&self) -> Option<AgentActivity> {
        self.state().waiting.pop_front()
    }
}

/// Runs one socket's frames through `process`, at most `limit` per
/// [`ACTIVITY_WINDOW`] for `key` (zero for no cap), until the queue is closed
/// and empty. `on_limited` is called once each time the cap is reached, with
/// how long until the window resets.
pub async fn drain<L, LF, P, F>(
    queue: &ActivityQueue,
    rate: &RateLimiter,
    key: &str,
    limit: u32,
    mut on_limited: L,
    mut process: P,
) where
    L: FnMut(Duration) -> LF,
    LF: Future<Output = ()>,
    P: FnMut(AgentActivity) -> F,
    F: Future<Output = ()>,
{
    while queue.ready().await {
        let now = tokio::time::Instant::now().into_std();
        if let Err(retry) = rate.try_check_at(ACTIVITY_BUCKET, key, limit, ACTIVITY_WINDOW, now) {
            on_limited(retry).await;
            // Frames keep arriving and coalescing meanwhile; the latest
            // per thread goes once the window has room.
            tokio::time::sleep(retry).await;
            continue;
        }
        if let Some(activity) = queue.pop() {
            process(activity).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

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

    #[test]
    fn a_newer_frame_for_a_waiting_thread_replaces_it_in_place() {
        let queue = ActivityQueue::default();
        queue.push(activity("a", "1"));
        queue.push(activity("b", "1"));
        queue.push(activity("a", "2"));
        assert_eq!(queue.len(), 2);
        let first = queue.pop().unwrap();
        assert_eq!(
            (first.thread_id.as_str(), first.transition.as_str()),
            ("a", "2")
        );
        assert_eq!(queue.pop().unwrap().thread_id.as_str(), "b");
    }

    #[test]
    fn the_queue_holds_a_bounded_number_of_threads() {
        let queue = ActivityQueue::default();
        for n in 0..ACTIVITY_QUEUE_THREADS + 10 {
            queue.push(activity(&format!("t{n}"), "1"));
        }
        assert_eq!(queue.len(), ACTIVITY_QUEUE_THREADS);
        assert_eq!(queue.pop().unwrap().thread_id.as_str(), "t10");
    }

    #[tokio::test(start_paused = true)]
    async fn a_flood_past_the_cap_sends_the_cap_then_each_threads_latest_once() {
        // 500 frames from 5 flapping threads in 25 s, capped at 120 a
        // minute: 120 go through, the rest coalesce to one latest frame per
        // thread, sent when the window resets.
        let queue = Arc::new(ActivityQueue::default());
        let rate = Arc::new(RateLimiter::new());
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let limited = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let task = tokio::spawn({
            let (queue, rate, seen, limited) = (
                Arc::clone(&queue),
                Arc::clone(&rate),
                Arc::clone(&seen),
                Arc::clone(&limited),
            );
            async move {
                drain(
                    &queue,
                    &rate,
                    "machine",
                    120,
                    |retry| {
                        limited.lock().unwrap().push(retry);
                        std::future::ready(())
                    },
                    |activity| {
                        let seen = Arc::clone(&seen);
                        async move {
                            // A database round trip per frame.
                            tokio::time::sleep(Duration::from_millis(1)).await;
                            seen.lock().unwrap().push((
                                activity.thread_id.as_str().to_owned(),
                                activity.transition.clone(),
                            ));
                        }
                    },
                )
                .await
            }
        });
        // A frame every 50 ms for 25 s: the database keeps up, so only the
        // cap holds them back.
        for n in 0..500 {
            queue.push(activity(&format!("t{}", n % 5), &n.to_string()));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(seen.lock().unwrap().len(), 120, "the cap did not hold");
        assert!(queue.len() <= 5, "the waiting frames did not coalesce");
        assert_eq!(limited.lock().unwrap().len(), 1, "told once per window");

        tokio::time::sleep(ACTIVITY_WINDOW).await;
        queue.close(false);
        task.await.unwrap();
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

    #[tokio::test]
    async fn a_closed_queue_finishes_its_frames_unless_discarded() {
        let rate = RateLimiter::new();
        let queue = ActivityQueue::default();
        queue.push(activity("a", "1"));
        queue.close(false);
        queue.push(activity("b", "1"));
        let mut seen = Vec::new();
        drain(
            &queue,
            &rate,
            "k",
            0,
            |_| std::future::ready(()),
            |activity| {
                seen.push(activity.thread_id.as_str().to_owned());
                std::future::ready(())
            },
        )
        .await;
        assert_eq!(seen, ["a"]);

        let queue = ActivityQueue::default();
        queue.push(activity("a", "1"));
        queue.close(true);
        let mut seen = 0;
        drain(
            &queue,
            &rate,
            "k",
            0,
            |_| std::future::ready(()),
            |_| {
                seen += 1;
                std::future::ready(())
            },
        )
        .await;
        assert_eq!(seen, 0);
    }
}
