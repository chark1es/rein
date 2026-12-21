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
//! forgotten, so the next copy runs it. An action still running is always
//! kept, however many others arrive meanwhile; only a bounded number of
//! finished actions are kept, and nothing survives a restart.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use rein_protocol::{ProtoError, ResponseBody};
use tokio::sync::watch;

/// How many recent finished actions are remembered. A client resends within
/// its own request deadline, so a few hundred covers every action a computer
/// takes in that time. Actions still running are kept on top of these.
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
    /// Which claim made this entry: a [`Running`] changes or forgets only the
    /// entry it made, never a later claim of the same key.
    claim: u64,
    state: State,
}

/// The recent actions, by `device/action_id`.
#[derive(Default)]
pub(crate) struct ActionLedger {
    entries: HashMap<String, Entry>,
    /// Finished actions, oldest first, with the claim that finished each: only
    /// these are ever evicted.
    finished: VecDeque<(String, u64)>,
    next_claim: u64,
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
    claim: u64,
    finished: bool,
    _wake: watch::Sender<()>,
}

fn lock(ledger: &Mutex<ActionLedger>) -> std::sync::MutexGuard<'_, ActionLedger> {
    ledger.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ActionLedger {
    /// The entry for `key` when `claim` made it.
    fn owned_mut(&mut self, key: &str, claim: u64) -> Option<&mut Entry> {
        self.entries
            .get_mut(key)
            .filter(|entry| entry.claim == claim)
    }

    /// Keeps `outcome` for the claim that made `key`'s entry, then evicts the
    /// oldest finished actions beyond [`REMEMBERED`].
    fn finish(&mut self, key: &str, claim: u64, outcome: &Outcome) {
        let Some(entry) = self.owned_mut(key, claim) else {
            return;
        };
        entry.state = State::Done(Box::new(outcome.clone()));
        self.finished.push_back((key.to_owned(), claim));
        while self.finished.len() > REMEMBERED {
            let Some((oldest, made_by)) = self.finished.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&oldest)
                .is_some_and(|entry| entry.claim == made_by)
            {
                self.entries.remove(&oldest);
            }
        }
    }

    /// Forgets `key` when `claim` made its entry and it is still running.
    fn forget(&mut self, key: &str, claim: u64) {
        if self
            .entries
            .get(key)
            .is_some_and(|entry| entry.claim == claim && matches!(entry.state, State::Running(_)))
        {
            self.entries.remove(key);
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
    let claim = guard.next_claim;
    guard.next_claim = guard.next_claim.wrapping_add(1);
    guard.entries.insert(
        key.clone(),
        Entry {
            fingerprint,
            claim,
            state: State::Running(receiver),
        },
    );
    Claim::Run(Running {
        ledger: Arc::clone(ledger),
        key,
        claim,
        finished: false,
        _wake: sender,
    })
}

impl Running {
    /// Keeps the first copy's answer for every later copy, and wakes the ones
    /// waiting.
    pub(crate) fn finish(mut self, outcome: &Outcome) {
        lock(&self.ledger).finish(&self.key, self.claim, outcome);
        self.finished = true;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.finished {
            lock(&self.ledger).forget(&self.key, self.claim);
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

    #[test]
    fn a_running_action_is_kept_however_many_others_finish_meanwhile() {
        let ledger = ledger();
        let Claim::Run(held) = claim(&ledger, "d/held".into(), "pin".into()) else {
            panic!("the first copy runs");
        };
        for index in 0..=(REMEMBERED * 2) {
            let Claim::Run(running) = claim(&ledger, format!("d/{index}"), "pin".into()) else {
                panic!("each new id runs");
            };
            running.finish(&Ok(ResponseBody::Ack));
        }
        // Still running: a resend waits instead of running it a second time.
        assert!(matches!(
            claim(&ledger, "d/held".into(), "pin".into()),
            Claim::Wait(_)
        ));
        held.finish(&Ok(ResponseBody::Ack));
        assert!(matches!(
            claim(&ledger, "d/held".into(), "pin".into()),
            Claim::Done(ref outcome) if matches!(**outcome, Ok(ResponseBody::Ack))
        ));
        // Finished actions stay bounded.
        assert!(lock(&ledger).entries.len() <= REMEMBERED + 1);
    }

    #[test]
    fn a_claim_never_changes_or_forgets_a_later_claim_of_the_same_id() {
        let ledger = ledger();
        let Claim::Run(first) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the first copy runs");
        };
        // The entry went away without the first claim (as an eviction did),
        // and a resend claimed the id again.
        lock(&ledger).entries.remove("d/a");
        let Claim::Run(second) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("the resend runs");
        };
        // The first, cut off, leaves the second's claim alone.
        drop(first);
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Wait(_)
        ));
        second.finish(&Ok(ResponseBody::Ack));
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Done(_)
        ));

        // A stale first claim that finishes late never replaces the answer.
        lock(&ledger).entries.remove("d/a");
        let Claim::Run(stale) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("runs");
        };
        lock(&ledger).entries.remove("d/a");
        let Claim::Run(current) = claim(&ledger, "d/a".into(), "pin".into()) else {
            panic!("runs");
        };
        stale.finish(&Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::Internal,
            "stale",
            "",
        )));
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Wait(_)
        ));
        current.finish(&Ok(ResponseBody::Ack));
        assert!(matches!(
            claim(&ledger, "d/a".into(), "pin".into()),
            Claim::Done(ref outcome) if matches!(**outcome, Ok(ResponseBody::Ack))
        ));
    }
}
