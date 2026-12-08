//! Which threads' transcripts one connection follows (ADR-114).
//!
//! A phone that shows one thread used to receive and decode every token of
//! every thread on the daemon. After `WatchThreads`, the journal forwarder
//! leaves out the transcript detail (`message_delta`, `tool_call`,
//! `item_completed`, `plan`) of threads outside the set. Everything else
//! still goes to every connection: summaries, turn starts and ends,
//! approvals, limits, errors, guests and subagents, which the list, alerts and
//! panels read for threads that are not open.
//!
//! The client resumes from the highest sequence it has seen, so a left-out
//! event must still move that cursor, or a reconnect would replay (or refuse
//! as too long) a gap made of detail it never wanted. A `watermark` frame
//! does that, at most once per [`WATERMARK_EVERY`]: the cursor may trail by
//! the last fraction of a second, which a resume then replays.

use std::collections::HashSet;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use rein_protocol::{Event, ServerFrame, ThreadId};

use super::forward::ForwardFrame;

/// The shortest time between two watermarks on one connection.
pub(super) const WATERMARK_EVERY: Duration = Duration::from_millis(250);

/// One connection's followed threads; `None` follows every thread.
#[derive(Debug, Default)]
pub(super) struct ThreadWatch {
    threads: RwLock<Option<HashSet<ThreadId>>>,
    last_watermark: Mutex<Option<Instant>>,
}

impl ThreadWatch {
    /// Replaces the followed set.
    pub(super) fn set(&self, threads: Vec<ThreadId>) {
        *self
            .threads
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(threads.into_iter().collect());
    }

    /// Whether this connection receives `event`.
    fn follows(&self, event: &Event) -> bool {
        let Some(thread_id) = transcript_detail_of(event) else {
            return true;
        };
        self.threads
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_none_or(|threads| threads.contains(thread_id))
    }

    /// The frame the journal forwarder sends for one event: the event itself,
    /// a watermark in its place, or nothing (a watermark went out recently).
    pub(super) fn frame(&self, seq: u64, event: Event, now: Instant) -> Option<ForwardFrame> {
        if self.follows(&event) {
            return Some(ForwardFrame::durable(
                ServerFrame::Event { seq, event },
                seq,
            ));
        }
        let mut last = self
            .last_watermark
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|at| now.duration_since(at) < WATERMARK_EVERY) {
            return None;
        }
        *last = Some(now);
        Some(ForwardFrame::durable(ServerFrame::Watermark { seq }, seq))
    }
}

/// The thread whose transcript detail `event` is, for the event kinds a
/// connection may leave out; `None` for every event that always goes out.
fn transcript_detail_of(event: &Event) -> Option<&ThreadId> {
    match event {
        Event::MessageDelta { thread_id, .. }
        | Event::ItemCompleted { thread_id, .. }
        | Event::ToolCall { thread_id, .. }
        | Event::Plan { thread_id, .. } => Some(thread_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(thread: &str) -> Event {
        Event::MessageDelta {
            thread_id: ThreadId::new(thread),
            turn_id: rein_protocol::TurnId::new("turn"),
            item_id: "item".to_owned(),
            text: "token".to_owned(),
        }
    }

    fn kind(frame: Option<ForwardFrame>) -> &'static str {
        match frame.map(|forwarded| forwarded.frame) {
            Some(ServerFrame::Event { .. }) => "event",
            Some(ServerFrame::Watermark { .. }) => "watermark",
            Some(_) => "other",
            None => "nothing",
        }
    }

    #[test]
    fn a_connection_that_names_no_threads_follows_all_of_them() {
        let watch = ThreadWatch::default();
        assert_eq!(kind(watch.frame(1, delta("b"), Instant::now())), "event");
    }

    #[test]
    fn leaves_out_other_threads_detail_with_one_watermark_per_interval() {
        let watch = ThreadWatch::default();
        watch.set(vec![ThreadId::new("a")]);
        let start = Instant::now();
        assert_eq!(kind(watch.frame(1, delta("a"), start)), "event");
        assert_eq!(kind(watch.frame(2, delta("b"), start)), "watermark");
        assert_eq!(kind(watch.frame(3, delta("b"), start)), "nothing");
        assert_eq!(
            kind(watch.frame(4, delta("b"), start + WATERMARK_EVERY)),
            "watermark"
        );
    }

    #[test]
    fn always_sends_what_lists_and_alerts_read() {
        let watch = ThreadWatch::default();
        watch.set(Vec::new());
        let started = Event::TurnStarted {
            thread_id: ThreadId::new("b"),
            turn_id: rein_protocol::TurnId::new("turn"),
            started_at: chrono::Utc::now(),
            harness: None,
        };
        assert_eq!(kind(watch.frame(1, started, Instant::now())), "event");
    }
}
