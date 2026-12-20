//! Approval answers this daemon took, remembered so a repeat is answered `Ok`
//! (ADR-210).
//!
//! A client whose connection drops after it wrote an answer cannot tell
//! whether the answer arrived. It asks again on its next socket with the same
//! answer. Without this memory the daemon would refuse the repeat as "not
//! pending", and the person would read "Approve failed" for an answer that
//! went through.
//!
//! Each answer is keyed by thread and approval id. While the first answer is
//! still on its way to the harness it is `Answering`: a repeat waits for it to
//! finish, then reads the outcome. An answer the harness took is `Answered`;
//! one it refused is forgotten, so the repeat answers the card again. Only a
//! bounded number of recent answers are kept, and nothing survives a restart:
//! a repeat after that is refused as before.

use std::collections::{HashMap, VecDeque};

use rein_protocol::{ApprovalDecision, ThreadId};
use tokio::sync::watch;

/// How many recent answers are remembered. A client resends within its own
/// request deadline, so a few hundred covers every card a computer answers
/// in that time.
const REMEMBERED: usize = 256;

type Key = (String, String);

fn key(thread_id: &ThreadId, approval_id: &str) -> Key {
    (thread_id.as_str().to_owned(), approval_id.to_owned())
}

/// What the person chose: a repeat is the same answer only when both match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) decision: ApprovalDecision,
    pub(crate) option_id: Option<String>,
}

enum State {
    /// The first answer is still being delivered. The receiver closes when it
    /// finishes, whichever way.
    Answering(watch::Receiver<()>),
    Answered,
}

struct Entry {
    answer: Answer,
    state: State,
}

/// What a repeated answer finds.
pub(crate) enum Repeat {
    /// Nothing is remembered for this card: it is refused as before.
    Unknown,
    /// The card was answered with another choice.
    Different,
    /// The same answer was taken.
    Answered,
    /// The same answer is still being delivered; wait for the receiver to
    /// close, then ask again.
    Answering(watch::Receiver<()>),
}

#[derive(Default)]
pub(crate) struct ResolvedApprovals {
    entries: HashMap<Key, Entry>,
    order: VecDeque<Key>,
}

impl ResolvedApprovals {
    fn insert(&mut self, key: Key, entry: Entry) {
        if self.entries.insert(key.clone(), entry).is_none() {
            self.order.push_back(key);
            while self.order.len() > REMEMBERED {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
        }
    }

    /// Notes that `answer` is being delivered. Dropping the returned sender
    /// wakes every repeat that waits on it; [`Self::finish`] says how it
    /// ended.
    pub(crate) fn begin(
        &mut self,
        thread_id: &ThreadId,
        approval_id: &str,
        answer: Answer,
    ) -> watch::Sender<()> {
        let (sender, receiver) = watch::channel(());
        self.insert(
            key(thread_id, approval_id),
            Entry {
                answer,
                state: State::Answering(receiver),
            },
        );
        sender
    }

    /// Ends an answer [`Self::begin`] noted: kept as answered, or forgotten
    /// when the harness did not take it.
    pub(crate) fn finish(&mut self, thread_id: &ThreadId, approval_id: &str, answered: bool) {
        let key = key(thread_id, approval_id);
        if answered {
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.state = State::Answered;
            }
        } else if self
            .entries
            .get(&key)
            .is_some_and(|entry| matches!(entry.state, State::Answering(_)))
        {
            self.entries.remove(&key);
            self.order.retain(|kept| kept != &key);
        }
    }

    /// Remembers an answer that was taken (a copy of the card, or an answer
    /// another computer took).
    pub(crate) fn remember(&mut self, thread_id: &ThreadId, approval_id: &str, answer: Answer) {
        self.insert(
            key(thread_id, approval_id),
            Entry {
                answer,
                state: State::Answered,
            },
        );
    }

    /// What a repeat of `answer` for this card finds.
    pub(crate) fn check(&self, thread_id: &ThreadId, approval_id: &str, answer: &Answer) -> Repeat {
        match self.entries.get(&key(thread_id, approval_id)) {
            None => Repeat::Unknown,
            Some(entry) if entry.answer != *answer => Repeat::Different,
            Some(Entry {
                state: State::Answered,
                ..
            }) => Repeat::Answered,
            Some(Entry {
                state: State::Answering(receiver),
                ..
            }) => Repeat::Answering(receiver.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approve() -> Answer {
        Answer {
            decision: ApprovalDecision::Approve,
            option_id: None,
        }
    }

    #[test]
    fn a_repeat_of_the_same_answer_is_answered_and_another_choice_is_not() {
        let thread = ThreadId::new("th_1");
        let mut memory = ResolvedApprovals::default();
        assert!(matches!(
            memory.check(&thread, "ap_1", &approve()),
            Repeat::Unknown
        ));
        memory.remember(&thread, "ap_1", approve());
        assert!(matches!(
            memory.check(&thread, "ap_1", &approve()),
            Repeat::Answered
        ));
        let deny = Answer {
            decision: ApprovalDecision::Deny,
            option_id: None,
        };
        assert!(matches!(
            memory.check(&thread, "ap_1", &deny),
            Repeat::Different
        ));
        let other_option = Answer {
            option_id: Some("b".into()),
            ..approve()
        };
        assert!(matches!(
            memory.check(&thread, "ap_1", &other_option),
            Repeat::Different
        ));
        // Another thread's card with the same id is its own.
        assert!(matches!(
            memory.check(&ThreadId::new("th_2"), "ap_1", &approve()),
            Repeat::Unknown
        ));
    }

    #[tokio::test]
    async fn a_repeat_waits_for_the_answer_in_flight_and_reads_how_it_ended() {
        let thread = ThreadId::new("th_1");
        let mut memory = ResolvedApprovals::default();
        let sender = memory.begin(&thread, "ap_1", approve());
        let Repeat::Answering(mut waiting) = memory.check(&thread, "ap_1", &approve()) else {
            panic!("the answer is in flight");
        };
        memory.finish(&thread, "ap_1", true);
        drop(sender);
        assert!(waiting.changed().await.is_err(), "the wait ends");
        assert!(matches!(
            memory.check(&thread, "ap_1", &approve()),
            Repeat::Answered
        ));

        // A refused answer is forgotten, so the repeat answers the card again.
        let sender = memory.begin(&thread, "ap_2", approve());
        memory.finish(&thread, "ap_2", false);
        drop(sender);
        assert!(matches!(
            memory.check(&thread, "ap_2", &approve()),
            Repeat::Unknown
        ));
    }

    #[test]
    fn only_recent_answers_are_kept() {
        let thread = ThreadId::new("th_1");
        let mut memory = ResolvedApprovals::default();
        for index in 0..=REMEMBERED {
            memory.remember(&thread, &format!("ap_{index}"), approve());
        }
        assert!(matches!(
            memory.check(&thread, "ap_0", &approve()),
            Repeat::Unknown
        ));
        assert!(matches!(
            memory.check(&thread, &format!("ap_{REMEMBERED}"), &approve()),
            Repeat::Answered
        ));
        assert_eq!(memory.entries.len(), REMEMBERED);
        assert_eq!(memory.order.len(), REMEMBERED);
    }
}
