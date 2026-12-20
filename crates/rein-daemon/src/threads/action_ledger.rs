//! Thread actions a client sent wrapped in `once`, remembered by action id
//! (ADR-210).
//!
//! A client whose connection drops after it wrote an action cannot tell
//! whether the action arrived. It sends the same action again on its next
//! socket, with the same action id. The first copy that arrives runs; every
//! later copy gets that copy's answer and runs nothing. So a resent rename or
//! mode change never lands on top of a change another device made after the
//! first copy did.
//!
//! While the first copy runs, a later one waits for it. A copy whose run was
//! cut off before it answered (its connection went away mid-request) is
//! forgotten, so the next copy runs it. Only a bounded number of recent
//! actions are kept, and nothing survives a restart.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use rein_protocol::{ProtoError, ResponseBody};
use tokio::sync::watch;

/// How many recent actions are remembered. A client resends within its own
/// request deadline, so a few hundred covers every action a computer takes in
/// that time.
const REMEMBERED: usize = 512;

/// What the first copy answered.
pub(crate) type Outcome = Result<ResponseBody, ProtoError>;

enum State {
    /// The first copy is running; the receiver closes when it finishes or is
    /// cut off.
    Running(watch::Receiver<()>),
    Done(Box<Outcome>),
}

struct Entry {
    /// The request, as the first copy wrote it: another request under the
    /// same id is refused, never answered with this one's outcome.
    fingerprint: String,
    state: State,
}

/// The recent actions, by `device/action_id`.
#[derive(Default)]
pub(crate) struct ActionLedger {
    entries: HashMap<String, Entry>,
    order: VecDeque<String>,
}

/// What a copy of an action finds.
pub(crate) enum Claim {
    /// It is the first: run it, then [`Running::finish`] with the answer.
    Run(Running),
    /// An earlier copy ran: answer with what it answered.
    Done(Box<Outcome>),
    /// An earlier copy is still running: wait for the receiver to close, then
    /// claim again.
    Wait(watch::Receiver<()>),
    /// The id was used for another request.
    Mismatch,
}

/// The first copy of an action, while it runs. Dropped without
/// [`Self::finish`], the action is forgotten so a later copy runs it.
pub(crate) struct Running {
    ledger: Arc<Mutex<ActionLedger>>,
    key: String,
    finished: bool,
    _wake: watch::Sender<()>,
}

fn lock(ledger: &Mutex<ActionLedger>) -> std::sync::MutexGuard<'_, ActionLedger> {
    ledger.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ActionLedger {
    fn insert(&mut self, key: String, entry: Entry) {
        if self.entries.insert(key.clone(), entry).is_none() {
            self.order.push_back(key);
            while self.order.len() > REMEMBERED {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
        }
    }

    fn forget(&mut self, key: &str) {
        if self.entries.remove(key).is_some() {
            self.order.retain(|kept| kept != key);
        }
    }
}

/// Claims one copy of the action `key` (the sending device and its action
/// id) whose request serialises to `fingerprint`.
pub(crate) fn claim(ledger: &Arc<Mutex<ActionLedger>>, key: String, fingerprint: String) -> Claim {
    let mut guard = lock(ledger);
    if let Some(entry) = guard.entries.get(&key) {
        if entry.fingerprint != fingerprint {
            return Claim::Mismatch;
        }
        return match &entry.state {
            State::Done(outcome) => Claim::Done(outcome.clone()),
            State::Running(receiver) => Claim::Wait(receiver.clone()),
        };
    }
    let (sender, receiver) = watch::channel(());
    guard.insert(
        key.clone(),
        Entry {
            fingerprint,
            state: State::Running(receiver),
        },
    );
    Claim::Run(Running {
        ledger: Arc::clone(ledger),
        key,
        finished: false,
        _wake: sender,
    })
}

impl Running {
    /// Keeps the first copy's answer for every later copy, and wakes the ones
    /// waiting.
    pub(crate) fn finish(mut self, outcome: &Outcome) {
        if let Some(entry) = lock(&self.ledger).entries.get_mut(&self.key) {
            entry.state = State::Done(Box::new(outcome.clone()));
        }
        self.finished = true;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.finished {
            lock(&self.ledger).forget(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> Arc<Mutex<ActionLedger>> {
        Arc::new(Mutex::new(ActionLedger::default()))
    }

    #[test]
    fn a_later_copy_gets_the_first_answer_and_runs_nothing() {
        let ledger = ledger();
        let Claim::Run(first) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the first copy runs");
        };
        first.finish(&Ok(ResponseBody::Ack));
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Done(ref outcome) if matches!(**outcome, Ok(ResponseBody::Ack))
        ));
        // Another request under the same id is refused.
        assert!(matches!(
            claim(&ledger, "d/a".into(), "unpin".into()),
            Claim::Mismatch
        ));
        // Another device's id is its own.
        assert!(matches!(
            claim(&ledger, "e/a".into(), "pin".into()),
            Claim::Run(_)
        ));
    }

    #[tokio::test]
    async fn a_copy_that_arrives_while_the_first_runs_waits_for_its_answer() {
        let ledger = ledger();
        let Claim::Run(first) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the first copy runs");
        };
        let Claim::Wait(mut waiting) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the second copy waits");
        };
        first.finish(&Ok(ResponseBody::Ack));
        // Closed once the first finished.
        assert!(waiting.changed().await.is_err());
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Done(ref outcome) if matches!(**outcome, Ok(ResponseBody::Ack))
        ));
    }

    #[test]
    fn a_first_copy_cut_off_before_it_answered_lets_the_next_one_run() {
        let ledger = ledger();
        let Claim::Run(first) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the first copy runs");
        };
        drop(first);
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Run(_)
        ));
    }

    #[test]
    fn only_the_most_recent_actions_are_kept() {
        let ledger = ledger();
        for index in 0..=REMEMBERED {
            let Claim::Run(running) = claim(&ledger, format!("d/{index}"), "pin".into()) else {
                panic!("each new id runs");
            };
            running.finish(&Ok(ResponseBody::Ack));
        }
        assert!(matches!(
            claim(&ledger, "d/0".into(), "pin".into()),
            Claim::Run(_)
        ));
        assert!(matches!(
            claim(&ledger, format!("d/{REMEMBERED}"), "pin".into()),
            Claim::Done(_)
        ));
    }
}
