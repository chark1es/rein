//! Which work an agent step owns, saved with the step.
//!
//! A step owns turns, never a thread. For a thread the step created that is
//! the thread's first turn, so the thread id is enough. For a thread that
//! already existed, or a correction asked for later, it is the turn a named
//! message opened. The name is saved before the message is sent, so a daemon
//! that stops in between finds the message, or its absence, after a restart.

use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_protocol::{HostId, RuntimeMode, SubagentId, ThreadId};
use serde::{Deserialize, Serialize};

use super::store::StepRow;

/// What a step still waits for once its turn has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    /// Turns a watched pull request starts.
    pub pull_request: bool,
    /// Turns that finished background work, a subagent or a wake-up starts.
    pub background: bool,
    /// How long nothing must have started since the last such turn.
    pub quiet: Duration,
}

/// One agent step's work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentWork {
    /// The thread. For work on another computer it only names the work: that
    /// computer's thread has an id of its own.
    pub thread_id: ThreadId,
    /// Names this attempt's messages.
    #[serde(default)]
    pub nonce: String,
    /// The thread existed before the step, so its first message is named too.
    #[serde(default)]
    pub continues: bool,
    /// The linked computer the agent runs on; this one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<HostId>,
    /// That computer said it has the work. Until then a start may or may not
    /// have reached it, so a restarted daemon asks before it sends one again;
    /// from then on the work is never started again.
    #[serde(default)]
    pub acknowledged: bool,
    /// The permission mode, or the most a continued thread may do.
    pub mode: RuntimeMode,
    /// What the step waits for after its turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// How many corrections were asked for.
    #[serde(default)]
    pub round: u32,
    /// The message that asks for the current one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction: Option<String>,
    /// When the refused answer's run ended on another computer. While its
    /// record still says this, the correction has not reached it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<DateTime<Utc>>,
}

impl AgentWork {
    /// Work on a new thread, or on the existing `continues`.
    pub fn new(continues: Option<ThreadId>, mode: RuntimeMode, follow: Option<Follow>) -> Self {
        Self {
            continues: continues.is_some(),
            thread_id: continues.unwrap_or_else(ThreadId::new_uuid_v7),
            nonce: uuid::Uuid::now_v7().simple().to_string(),
            computer: None,
            acknowledged: false,
            mode,
            follow,
            round: 0,
            correction: None,
            rejected: None,
        }
    }

    /// The thread's first turn: what a step saved before this record owns.
    fn first_turn(thread_id: ThreadId) -> Self {
        Self {
            thread_id,
            nonce: String::new(),
            continues: false,
            computer: None,
            acknowledged: false,
            mode: RuntimeMode::ApprovalRequired,
            follow: None,
            round: 0,
            correction: None,
            rejected: None,
        }
    }

    /// The work saved as `text` for `thread_id`.
    pub fn read(thread_id: &str, text: Option<&str>) -> Self {
        text.and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_else(|| Self::first_turn(ThreadId::new(thread_id)))
    }

    /// The work a step's checkpoint names, once it has one.
    pub fn of(step: &StepRow) -> Option<Self> {
        step.thread_id
            .as_deref()
            .map(|thread_id| Self::read(thread_id, step.work.as_deref()))
    }

    /// The record to save.
    pub fn save(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The same work with one more correction asked for.
    pub fn corrected(&self, message: String, rejected: Option<DateTime<Utc>>) -> Self {
        Self {
            round: self.round + 1,
            correction: Some(message),
            rejected,
            ..self.clone()
        }
    }

    /// The name of the message that opens the work's current turn; `None`
    /// when that is the thread's first turn.
    pub fn message_id(&self) -> Option<String> {
        self.named(self.round)
    }

    /// The name of the message that opened the work at all.
    pub fn first_message_id(&self) -> Option<String> {
        self.named(0)
    }

    fn named(&self, round: u32) -> Option<String> {
        (round > 0 || self.continues).then(|| format!("workflow-{}-{round}", self.nonce))
    }

    /// What the current turn is followed through. A correction asks for text
    /// the agent already has, so its answer ends the step.
    pub fn following(&self) -> Option<Follow> {
        self.follow.filter(|_| self.round == 0)
    }

    /// Whether another computer is known to have the work. It answered before
    /// a correction could be asked for.
    pub fn confirmed(&self) -> bool {
        self.acknowledged || self.round > 0
    }

    /// The subagent id the work has on another computer.
    pub fn subagent_id(&self) -> SubagentId {
        let id = self.thread_id.as_str();
        SubagentId::new(format!("sa_{}", id.strip_prefix("th_").unwrap_or(id)))
    }
}

impl StepRow {
    /// The step's thread, when it is one of this computer's.
    pub fn local_thread(&self) -> Option<String> {
        AgentWork::of(self)
            .is_some_and(|work| work.computer.is_none())
            .then(|| self.thread_id.clone())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_from_before_this_record_owns_its_threads_first_turn() {
        let work = AgentWork::read("th_old", None);
        assert_eq!(work.thread_id.as_str(), "th_old");
        assert_eq!(work.message_id(), None);
        assert_eq!(work.computer, None);
    }

    #[test]
    fn messages_are_named_per_round_and_the_record_survives_a_save() {
        let follow = Follow {
            pull_request: true,
            background: false,
            quiet: Duration::from_secs(60),
        };
        let new = AgentWork::new(None, RuntimeMode::FullAccess, Some(follow));
        assert_eq!(new.message_id(), None, "the thread's own first turn");
        assert_eq!(new.following(), Some(follow));

        let thread = ThreadId::new("th_mine");
        let work = AgentWork::new(Some(thread.clone()), RuntimeMode::Plan, Some(follow));
        assert_eq!(work.thread_id, thread);
        let first = work.message_id().expect("a named message");
        let corrected = work.corrected("fix it".into(), None);
        assert_ne!(corrected.message_id(), Some(first.clone()));
        assert_eq!(corrected.first_message_id(), Some(first));
        assert_eq!(corrected.following(), None);
        assert_eq!(
            AgentWork::read("th_mine", Some(&corrected.save())),
            corrected
        );
    }

    #[test]
    fn work_is_unconfirmed_until_the_other_computer_has_answered_for_it() {
        let mut work = AgentWork::new(None, RuntimeMode::ApprovalRequired, None);
        work.computer = Some(HostId::new("host_studio"));
        let id = work.thread_id.clone();
        let saved = |work: &AgentWork| AgentWork::read(id.as_str(), Some(&work.save()));
        assert!(!saved(&work).confirmed());
        // A record from before the field says nothing about it.
        let mut old: serde_json::Value = serde_json::from_str(&work.save()).expect("json");
        old.as_object_mut().expect("object").remove("acknowledged");
        let old = AgentWork::read(id.as_str(), Some(&old.to_string()));
        assert_eq!(old, work);
        assert!(old.corrected("fix it".into(), None).confirmed());
        work.acknowledged = true;
        assert!(saved(&work).confirmed());
        assert_eq!(saved(&work).subagent_id(), work.subagent_id());
    }

    #[test]
    fn work_on_another_computer_has_a_canonical_subagent_id_and_no_thread_here() {
        let mut work = AgentWork::new(None, RuntimeMode::ApprovalRequired, None);
        crate::subagents::worktree::canonical_id(work.subagent_id().as_str()).expect("canonical");
        let mut row = StepRow {
            thread_id: Some(work.thread_id.as_str().to_owned()),
            work: Some(work.save()),
            ..StepRow::default()
        };
        assert!(row.local_thread().is_some());
        work.computer = Some(HostId::new("host_studio"));
        row.work = Some(work.save());
        assert_eq!(row.local_thread(), None);
    }
}
