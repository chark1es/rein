//! Which threads' transcripts one connection follows (ADR-114).
//!
//! A phone that shows one thread used to receive and decode every token of
//! every thread on the daemon. Once a client names the threads it follows
//! (`WatchThreads`, or `thread_ids` on `Subscribe`), the journal forwarder
//! and the subscribe replay leave out the transcript detail
//! ([`crate::journal::TRANSCRIPT_DETAIL_TYPES`]: `message_delta`,
//! `tool_call`, `item_completed`, `plan`) of threads outside the set.
//! Everything else still goes to every connection: summaries, turn starts and
//! ends, approvals, limits, errors, guests and subagents, which the list,
//! alerts and panels read for threads that are not open.
//!
//! The client resumes from the highest sequence it has seen, so a left-out
//! live event must still move that cursor, or a reconnect would replay a gap
//! made of detail it never wanted. A `watermark` frame does that. The
//! forwarder sends at most one per [`WATERMARK_EVERY`], timed from the last
//! one it actually queued, so the cursor may trail by the last fraction of a
//! second, which a resume then replays (filtered the same way).

use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rein_protocol::{Event, ServerFrame, ThreadId};

use super::forward::ForwardFrame;
use crate::journal::transcript_detail_of;

/// The shortest time between two watermarks queued on one connection.
pub(super) const WATERMARK_EVERY: Duration = Duration::from_millis(250);

/// One connection's followed threads; `None` follows every thread.
#[derive(Debug, Default)]
pub(super) struct ThreadWatch {
    threads: RwLock<Option<Arc<HashSet<ThreadId>>>>,
}

impl ThreadWatch {
    /// Replaces the followed set.
    pub(super) fn set(&self, threads: Vec<ThreadId>) {
        *self
            .threads
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(threads.into_iter().collect()));
    }

    /// The followed set, or `None` while the connection follows every thread.
    pub(super) fn followed(&self) -> Option<Arc<HashSet<ThreadId>>> {
        self.threads
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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
    /// or a watermark in its place, which the forwarder rate-limits when it
    /// queues it ([`WATERMARK_EVERY`]).
    pub(super) fn frame(&self, seq: u64, event: impl std::borrow::Borrow<Event>) -> ForwardFrame {
        if self.follows(event.borrow()) {
            ForwardFrame::durable(
                ServerFrame::Event {
                    seq,
                    event: event.borrow().clone(),
                },
                seq,
            )
        } else {
            ForwardFrame::watermark(seq)
        }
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

    fn kind(forwarded: ForwardFrame) -> &'static str {
        match forwarded.frame {
            ServerFrame::Event { .. } => "event",
            ServerFrame::Watermark { .. } => "watermark",
            _ => "other",
        }
    }

    #[test]
    fn a_connection_that_names_no_threads_follows_all_of_them() {
        let watch = ThreadWatch::default();
        assert!(watch.followed().is_none());
        assert_eq!(kind(watch.frame(1, delta("b"))), "event");
    }

    #[test]
    fn leaves_out_other_threads_detail_as_watermarks() {
        let watch = ThreadWatch::default();
        watch.set(vec![ThreadId::new("a")]);
        assert_eq!(kind(watch.frame(1, delta("a"))), "event");
        assert_eq!(kind(watch.frame(2, delta("b"))), "watermark");
        assert!(
            watch
                .followed()
                .is_some_and(|threads| threads.contains(&ThreadId::new("a")))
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
        assert_eq!(kind(watch.frame(1, started)), "event");
    }
}
