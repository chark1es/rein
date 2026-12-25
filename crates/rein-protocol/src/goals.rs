//! Thread goals (ADR-144): `/goal <criteria>` keeps the agent working across
//! turns until the goal is met, as T3 Code's composer goals.
//!
//! The daemon owns a thread's goal. Claude Code pursues one itself when its
//! CLI has a `/goal` command; for every other harness that supports goals
//! rein drives the loop, one turn after another, until the agent says the
//! goal is met, it is blocked, or a turn cap stops it.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Longest goal objective, in characters. Codex's own limit, so a goal fits
/// every harness that might pursue it.
pub const GOAL_OBJECTIVE_MAX: usize = 4_000;

/// How many turns rein runs for one goal before it stops and asks the person
/// (ADR-144). Resuming the goal starts the count again.
pub const GOAL_TURN_CAP: u32 = 20;

/// Who keeps the agent working toward the goal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GoalDriver {
    /// The harness's own goal feature (Claude Code's `/goal`): it keeps the
    /// turn going until its own check says the goal is met.
    Harness,
    /// rein: after each turn it starts the next one, until the agent reports
    /// the goal met or blocked, or the turn cap is reached.
    Rein,
}

/// Where a goal stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// Being worked on.
    Active,
    /// Kept, but nothing works on it until the person resumes it.
    Paused,
    /// The agent reported the goal met.
    Met,
    /// Ended without being met: the turn cap, or the agent reported it
    /// cannot go on. Resuming starts it again.
    Stopped,
}

/// Why a goal is paused or stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GoalHalt {
    /// The person paused it.
    Paused,
    /// The person stopped the running turn.
    Interrupted,
    /// A turn failed.
    Failed,
    /// A usage limit ended the turn and nothing will resume it by itself.
    UsageLimit,
    /// rein ran [`GOAL_TURN_CAP`] turns without the goal being met.
    TurnCap,
    /// The agent reported it cannot go on without the person.
    Blocked,
    /// The harness dropped the goal after an error it cannot recover from.
    HarnessError,
    /// rein restarted while the goal was active and nothing was left to
    /// continue it. Resuming keeps its turn count.
    Restarted,
    /// The person moved the thread to another harness while the goal was
    /// active. Resuming pursues it on the new one.
    HarnessSwitched,
}

/// A thread's goal as its summary carries it (ADR-144).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadGoal {
    /// This goal's identity: a new one each time a goal is set or resumed,
    /// so a prompt rein queued for an earlier one is never delivered for it.
    /// An older daemon's goal has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub id: Option<String>,
    /// What "done" means, in the person's words.
    pub objective: String,
    /// Where it stands.
    pub status: GoalStatus,
    /// Who keeps the agent working on it.
    pub driver: GoalDriver,
    /// Why it is paused or stopped; `None` while active or met.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub halt: Option<GoalHalt>,
    /// Turns finished toward it since it was set or last resumed.
    #[serde(default)]
    pub turns: u32,
    /// The most turns rein runs for it, when rein drives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_cap: Option<u32>,
    /// The latest word on progress: the harness's last check ("not met
    /// because…") or what the agent said blocks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<String>,
    /// When it was set.
    pub set_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
}

impl ThreadGoal {
    /// Whether something works on the goal now or will after this turn.
    pub fn is_active(&self) -> bool {
        self.status == GoalStatus::Active
    }

    /// Whether `/goal pause` and `/goal resume` apply: only rein can pause a
    /// goal, since Claude Code's `/goal` has no pause.
    pub fn can_pause(&self) -> bool {
        self.driver == GoalDriver::Rein
    }
}

/// A `/goal` command, as the composer or a client sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalCommand {
    /// `/goal`: answer with the current goal.
    Show,
    /// `/goal <objective>`: set a goal, replacing any current one, and start
    /// working on it.
    Set {
        /// What "done" means.
        objective: String,
    },
    /// `/goal clear`: remove the goal.
    Clear,
    /// `/goal pause`: keep the goal but stop working on it.
    Pause,
    /// `/goal resume`: work on a paused or stopped goal again.
    Resume,
}

impl GoalCommand {
    /// Reads a `/goal` message, as T3 Code does: `/goal` alone (or `edit`)
    /// shows, `clear`, `pause` and `resume` are controls, and anything else
    /// is a new objective. `None` for any other text.
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.trim().strip_prefix("/goal")?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let argument = rest.trim();
        Some(match argument.to_lowercase().as_str() {
            "" | "edit" => Self::Show,
            "clear" => Self::Clear,
            "pause" => Self::Pause,
            "resume" => Self::Resume,
            _ => Self::Set {
                objective: argument.to_owned(),
            },
        })
    }

    /// Whether this command stops a running turn (T3 Code's rule): a new
    /// goal or a resume always does; a clear or a pause only while the goal
    /// is the work under way; showing never does.
    pub fn stops_running_turn(&self, current: Option<&ThreadGoal>) -> bool {
        match self {
            Self::Set { .. } | Self::Resume => true,
            Self::Clear | Self::Pause => current.is_some_and(ThreadGoal::is_active),
            Self::Show => false,
        }
    }
}

/// What a computer can do with goals for one thread or harness, answered
/// with its commands (ADR-144). An older daemon sends none, so a client
/// hides `/goal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GoalSupport {
    /// Who would drive a goal set now.
    pub driver: GoalDriver,
    /// Whether `/goal pause` and `/goal resume` work.
    pub pause: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_commands_parse_like_t3() {
        assert_eq!(GoalCommand::parse("/goal"), Some(GoalCommand::Show));
        assert_eq!(GoalCommand::parse("  /goal edit "), Some(GoalCommand::Show));
        assert_eq!(GoalCommand::parse("/goal CLEAR"), Some(GoalCommand::Clear));
        assert_eq!(GoalCommand::parse("/goal pause"), Some(GoalCommand::Pause));
        assert_eq!(
            GoalCommand::parse("/goal resume"),
            Some(GoalCommand::Resume)
        );
        assert_eq!(
            GoalCommand::parse("/goal all tests in\npackages/api pass"),
            Some(GoalCommand::Set {
                objective: "all tests in\npackages/api pass".into()
            })
        );
        assert_eq!(GoalCommand::parse("/goals"), None);
        assert_eq!(GoalCommand::parse("please /goal x"), None);
        assert_eq!(GoalCommand::parse("/compact"), None);
    }

    #[test]
    fn only_a_new_goal_or_resume_always_stops_the_running_turn() {
        let at = Utc::now();
        let mut goal = ThreadGoal {
            id: None,
            objective: "ship".into(),
            status: GoalStatus::Active,
            driver: GoalDriver::Rein,
            halt: None,
            turns: 0,
            turn_cap: Some(GOAL_TURN_CAP),
            note: None,
            set_at: at,
            updated_at: at,
        };
        let set = GoalCommand::Set {
            objective: "x".into(),
        };
        assert!(set.stops_running_turn(None));
        assert!(GoalCommand::Resume.stops_running_turn(Some(&goal)));
        assert!(GoalCommand::Clear.stops_running_turn(Some(&goal)));
        assert!(GoalCommand::Pause.stops_running_turn(Some(&goal)));
        assert!(!GoalCommand::Show.stops_running_turn(Some(&goal)));
        goal.status = GoalStatus::Paused;
        assert!(!GoalCommand::Clear.stops_running_turn(Some(&goal)));
        assert!(!GoalCommand::Clear.stops_running_turn(None));
    }

    #[test]
    fn a_summary_goal_round_trips_and_omits_empty_fields() {
        let at = Utc::now();
        let goal = ThreadGoal {
            id: Some("goal_1".into()),
            objective: "ship".into(),
            status: GoalStatus::Paused,
            driver: GoalDriver::Harness,
            halt: Some(GoalHalt::Interrupted),
            turns: 2,
            turn_cap: None,
            note: None,
            set_at: at,
            updated_at: at,
        };
        let value = serde_json::to_value(&goal).unwrap();
        assert_eq!(value["status"], "paused");
        assert_eq!(value["halt"], "interrupted");
        assert!(value.get("turn_cap").is_none());
        let back: ThreadGoal = serde_json::from_value(value).unwrap();
        assert_eq!(back, goal);
    }
}
