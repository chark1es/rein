//! Thread goals (ADR-144): the rules, apart from the thread manager.
//!
//! A goal is set with `/goal <criteria>` and kept on the thread (journaled
//! with its row) until the person clears it. Two drivers pursue it:
//!
//! - **Harness**: Claude Code's CLI has `/goal`. rein sends the command as a
//!   prompt and the CLI's Stop hook keeps the turn going until its own check
//!   says the goal is met. rein follows what the CLI reports.
//! - **Rein**: for Codex and OpenCode (and a Claude Code too old for
//!   `/goal`), rein runs the loop. It prompts the agent with the goal, and
//!   after each turn that ends normally it starts the next one in the same
//!   step, until the agent's reply ends with the met or blocked line, the
//!   turn cap is reached, or the person pauses or stops it.
//!
//! Codex and OpenCode have goal features of their own, but each starts its
//! continuation turns by itself, which rein's adapters do not attribute to a
//! turn yet (only Claude Code reports a turn it started itself, ADR-078), so
//! rein drives the loop for them (see ADR-144).

use chrono::{DateTime, Utc};
use rein_harness::NativeGoalReport;
use rein_protocol::{
    GOAL_OBJECTIVE_MAX, GOAL_TURN_CAP, GoalDriver, GoalHalt, GoalStatus, GoalSupport, HarnessKind,
    ThreadGoal, TurnStatus,
};

/// The line an agent ends its reply with when the goal is met.
pub const MET_LINE: &str = "GOAL MET";
/// The line an agent ends its reply with when it cannot go on; the reason
/// follows the colon.
pub const BLOCKED_LINE: &str = "GOAL BLOCKED:";

/// The most characters of a note kept on a goal.
const NOTE_MAX: usize = 500;

/// Who would drive a goal on `harness`, or `None` when it has no goals.
/// `native` is whether the harness lists its own `/goal` command.
pub fn driver_for(harness: HarnessKind, native: bool) -> Option<GoalDriver> {
    match harness {
        HarnessKind::ClaudeCode if native => Some(GoalDriver::Harness),
        HarnessKind::ClaudeCode | HarnessKind::Codex | HarnessKind::Opencode => {
            Some(GoalDriver::Rein)
        }
        HarnessKind::Antigravity | HarnessKind::Acp => None,
    }
}

/// What a client may offer for a driver.
pub fn support(driver: GoalDriver) -> GoalSupport {
    GoalSupport {
        driver,
        pause: driver == GoalDriver::Rein,
    }
}

/// Checks a new objective; answers it trimmed.
pub fn check_objective(objective: &str) -> Result<String, String> {
    let objective = objective.trim();
    if objective.is_empty() {
        return Err("Say what the goal is: /goal <what done looks like>.".into());
    }
    let length = objective.chars().count();
    if length > GOAL_OBJECTIVE_MAX {
        return Err(format!(
            "The goal is {length} characters; the most is {GOAL_OBJECTIVE_MAX}. Shorten it and send /goal again."
        ));
    }
    Ok(objective.to_owned())
}

/// A new active goal.
pub fn new_goal(objective: String, driver: GoalDriver, now: DateTime<Utc>) -> ThreadGoal {
    ThreadGoal {
        objective,
        status: GoalStatus::Active,
        driver,
        halt: None,
        turns: 0,
        turn_cap: (driver == GoalDriver::Rein).then_some(GOAL_TURN_CAP),
        note: None,
        set_at: now,
        updated_at: now,
    }
}

/// `goal` halted for `halt`.
pub fn halted(
    goal: &ThreadGoal,
    status: GoalStatus,
    halt: GoalHalt,
    now: DateTime<Utc>,
) -> ThreadGoal {
    ThreadGoal {
        status,
        halt: Some(halt),
        updated_at: now,
        ..goal.clone()
    }
}

/// `goal` worked on again, with its turn count started over.
pub fn resumed(goal: &ThreadGoal, now: DateTime<Utc>) -> ThreadGoal {
    ThreadGoal {
        status: GoalStatus::Active,
        halt: None,
        turns: 0,
        note: None,
        updated_at: now,
        ..goal.clone()
    }
}

/// The prompt that starts rein's loop on a goal.
pub fn start_prompt(objective: &str) -> String {
    format!(
        "Goal: {objective}\n\nKeep working until this goal is fully met. rein starts your next turn by itself after each reply, so do not stop to ask whether to continue.\nWhen the goal is met and you have checked it, end your reply with a line that says only {MET_LINE}.\nIf you cannot go on without me, end your reply with a line that starts {BLOCKED_LINE} followed by what you need."
    )
}

/// The prompt that continues rein's loop on a goal.
pub fn continue_prompt(goal: &ThreadGoal) -> String {
    let cap = goal.turn_cap.unwrap_or(GOAL_TURN_CAP);
    format!(
        "Continue working toward the goal (turn {} of {cap}): {}\n\nEnd your reply with a line that says only {MET_LINE} once it is fully met and checked, or with {BLOCKED_LINE} and what you need if you cannot go on without me.",
        goal.turns + 1,
        goal.objective
    )
}

/// What the agent's last message said about the goal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Its last line was [`MET_LINE`].
    Met,
    /// Its last line started [`BLOCKED_LINE`]; the reason follows.
    Blocked(Option<String>),
}

/// Reads the verdict line from the end of the agent's last message. Only the
/// last non-empty line counts, so quoting the instruction mid-reply does not.
pub fn verdict(reply: &str) -> Option<Verdict> {
    let line = reply.lines().rev().find(|line| !line.trim().is_empty())?;
    let line = line
        .trim()
        .trim_matches(|c: char| c == '*' || c == '`' || c == '_')
        .trim();
    if line.eq_ignore_ascii_case(MET_LINE) || line.eq_ignore_ascii_case("GOAL MET.") {
        return Some(Verdict::Met);
    }
    let head = line.get(..BLOCKED_LINE.len())?;
    if head.eq_ignore_ascii_case(BLOCKED_LINE) {
        let reason = line[BLOCKED_LINE.len()..]
            .trim()
            .trim_matches(|c: char| c == '*' || c == '`')
            .trim();
        return Some(Verdict::Blocked((!reason.is_empty()).then(|| clip(reason))));
    }
    None
}

/// How a turn ended, as the goal sees it.
#[derive(Clone, Debug)]
pub struct TurnOutcome<'a> {
    /// The turn's status.
    pub status: TurnStatus,
    /// The agent's last message in the turn.
    pub reply: &'a str,
    /// Whether the agent did anything in the turn (text, a tool, a plan).
    pub worked: bool,
    /// Whether a usage limit armed an automatic resume for this thread.
    pub resume_armed: bool,
}

/// What happens to a goal after a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfterTurn {
    /// The goal now.
    pub goal: ThreadGoal,
    /// The prompt for the next turn, when rein starts one now.
    pub next_prompt: Option<String>,
}

/// The goal after a turn on its thread ended.
///
/// `None` when the turn does not touch the goal: no goal, or one that is not
/// active. Every turn that ends while a goal is active counts toward it,
/// including a person's own message in the middle of the work.
pub fn after_turn(
    goal: &ThreadGoal,
    outcome: &TurnOutcome<'_>,
    now: DateTime<Utc>,
) -> Option<AfterTurn> {
    if !goal.is_active() {
        return None;
    }
    let done = |goal: ThreadGoal| AfterTurn {
        goal,
        next_prompt: None,
    };
    match goal.driver {
        GoalDriver::Harness => Some(done(match outcome.status {
            // The CLI held the turn open until its check passed: a turn that
            // ended normally after the agent worked met the goal.
            TurnStatus::Completed if outcome.worked => ThreadGoal {
                status: GoalStatus::Met,
                halt: None,
                turns: goal.turns + 1,
                updated_at: now,
                ..goal.clone()
            },
            // Claude keeps the goal when a turn is stopped (T3 Code's rule):
            // the next message goes on with it.
            TurnStatus::Completed | TurnStatus::Interrupted => return None,
            TurnStatus::Failed => halted(goal, GoalStatus::Paused, GoalHalt::Failed, now),
            TurnStatus::TokenLimit | TurnStatus::TurnLimit if outcome.resume_armed => return None,
            TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
                halted(goal, GoalStatus::Paused, GoalHalt::UsageLimit, now)
            }
        })),
        GoalDriver::Rein => {
            // A usage limit with a resume armed: the resumed turn goes on with
            // the goal, so nothing changes now.
            if outcome.resume_armed {
                return None;
            }
            let counted = ThreadGoal {
                turns: goal.turns + 1,
                updated_at: now,
                ..goal.clone()
            };
            Some(match outcome.status {
                TurnStatus::Completed => match verdict(outcome.reply) {
                    Some(Verdict::Met) => done(ThreadGoal {
                        status: GoalStatus::Met,
                        note: None,
                        ..counted
                    }),
                    Some(Verdict::Blocked(reason)) => done(ThreadGoal {
                        note: reason,
                        ..halted(&counted, GoalStatus::Stopped, GoalHalt::Blocked, now)
                    }),
                    None if counted.turns >= counted.turn_cap.unwrap_or(GOAL_TURN_CAP) => done(
                        halted(&counted, GoalStatus::Stopped, GoalHalt::TurnCap, now),
                    ),
                    None => AfterTurn {
                        next_prompt: Some(continue_prompt(&counted)),
                        goal: counted,
                    },
                },
                // Stopping pauses a goal rein drives (as Codex's does).
                TurnStatus::Interrupted => done(halted(
                    &counted,
                    GoalStatus::Paused,
                    GoalHalt::Interrupted,
                    now,
                )),
                TurnStatus::Failed => {
                    done(halted(&counted, GoalStatus::Paused, GoalHalt::Failed, now))
                }
                TurnStatus::TokenLimit | TurnStatus::TurnLimit => done(halted(
                    &counted,
                    GoalStatus::Paused,
                    GoalHalt::UsageLimit,
                    now,
                )),
            })
        }
    }
}

/// The goal after the harness's own goal feature reported a change, or
/// `None` when nothing changes. `current` is the thread's goal, if any.
pub fn after_report(
    current: Option<&ThreadGoal>,
    report: NativeGoalReport,
    now: DateTime<Utc>,
) -> Option<Option<ThreadGoal>> {
    match report {
        NativeGoalReport::Set { objective } | NativeGoalReport::Active { objective } => {
            let objective = clip_objective(&objective);
            match current {
                Some(goal)
                    if goal.driver == GoalDriver::Harness
                        && goal.objective == objective
                        && goal.is_active() =>
                {
                    None
                }
                Some(goal) if goal.driver == GoalDriver::Harness && goal.objective == objective => {
                    Some(Some(resumed(goal, now)))
                }
                _ => Some(Some(new_goal(objective, GoalDriver::Harness, now))),
            }
        }
        NativeGoalReport::NotMet { reason } => {
            let goal = current.filter(|goal| goal.driver == GoalDriver::Harness)?;
            Some(Some(ThreadGoal {
                status: GoalStatus::Active,
                halt: None,
                note: reason
                    .map(|reason| clip(&reason))
                    .or_else(|| goal.note.clone()),
                updated_at: now,
                ..goal.clone()
            }))
        }
        NativeGoalReport::Paused { reason } => {
            let goal = current.filter(|goal| goal.driver == GoalDriver::Harness)?;
            Some(Some(ThreadGoal {
                note: reason.map(|reason| clip(&reason)),
                ..halted(goal, GoalStatus::Stopped, GoalHalt::Blocked, now)
            }))
        }
        NativeGoalReport::Cleared => {
            let goal = current.filter(|goal| goal.driver == GoalDriver::Harness)?;
            // A met goal stays on show until the person clears it; the CLI
            // forgetting it says nothing new.
            (goal.status != GoalStatus::Met).then_some(None)
        }
        NativeGoalReport::Dropped { message } => {
            let goal = current.filter(|goal| goal.driver == GoalDriver::Harness)?;
            Some(Some(ThreadGoal {
                note: Some(clip(&message)),
                ..halted(goal, GoalStatus::Stopped, GoalHalt::HarnessError, now)
            }))
        }
    }
}

fn clip(text: &str) -> String {
    text.chars().take(NOTE_MAX).collect()
}

fn clip_objective(text: &str) -> String {
    text.trim().chars().take(GOAL_OBJECTIVE_MAX).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        Utc::now()
    }

    fn outcome(status: TurnStatus, reply: &str) -> TurnOutcome<'_> {
        TurnOutcome {
            status,
            reply,
            worked: true,
            resume_armed: false,
        }
    }

    #[test]
    fn each_harness_gets_its_own_driver() {
        assert_eq!(
            driver_for(HarnessKind::ClaudeCode, true),
            Some(GoalDriver::Harness)
        );
        assert_eq!(
            driver_for(HarnessKind::ClaudeCode, false),
            Some(GoalDriver::Rein)
        );
        assert_eq!(
            driver_for(HarnessKind::Codex, false),
            Some(GoalDriver::Rein)
        );
        assert_eq!(
            driver_for(HarnessKind::Opencode, true),
            Some(GoalDriver::Rein)
        );
        assert_eq!(driver_for(HarnessKind::Acp, true), None);
        assert_eq!(driver_for(HarnessKind::Antigravity, true), None);
        assert!(support(GoalDriver::Rein).pause);
        assert!(!support(GoalDriver::Harness).pause);
    }

    #[test]
    fn only_the_last_line_is_a_verdict() {
        assert_eq!(verdict("All green.\n\nGOAL MET\n"), Some(Verdict::Met));
        assert_eq!(verdict("done\n**GOAL MET**"), Some(Verdict::Met));
        assert_eq!(
            verdict("I need the key.\nGOAL BLOCKED: the API key is missing"),
            Some(Verdict::Blocked(Some("the API key is missing".into())))
        );
        assert_eq!(
            verdict("I will end with GOAL MET when done.\nStill going."),
            None
        );
        assert_eq!(verdict(""), None);
        assert_eq!(verdict("GOAL METRICS"), None);
    }

    #[test]
    fn rein_continues_until_the_agent_says_the_goal_is_met() {
        let goal = new_goal("tests pass".into(), GoalDriver::Rein, at());
        let next = after_turn(&goal, &outcome(TurnStatus::Completed, "fixed one"), at()).unwrap();
        assert_eq!(next.goal.status, GoalStatus::Active);
        assert_eq!(next.goal.turns, 1);
        assert!(next.next_prompt.unwrap().contains("turn 2 of 20"));
        let met = after_turn(
            &next.goal,
            &outcome(TurnStatus::Completed, "ok\nGOAL MET"),
            at(),
        )
        .unwrap();
        assert_eq!(met.goal.status, GoalStatus::Met);
        assert_eq!(met.next_prompt, None);
        assert_eq!(
            after_turn(&met.goal, &outcome(TurnStatus::Completed, "x"), at()),
            None
        );
    }

    #[test]
    fn rein_stops_at_the_turn_cap_and_when_blocked() {
        let mut goal = new_goal("ship".into(), GoalDriver::Rein, at());
        goal.turns = GOAL_TURN_CAP - 1;
        let capped = after_turn(&goal, &outcome(TurnStatus::Completed, "more"), at()).unwrap();
        assert_eq!(capped.goal.status, GoalStatus::Stopped);
        assert_eq!(capped.goal.halt, Some(GoalHalt::TurnCap));
        assert_eq!(capped.next_prompt, None);
        let blocked = after_turn(
            &new_goal("ship".into(), GoalDriver::Rein, at()),
            &outcome(TurnStatus::Completed, "GOAL BLOCKED: needs a token"),
            at(),
        )
        .unwrap();
        assert_eq!(blocked.goal.halt, Some(GoalHalt::Blocked));
        assert_eq!(blocked.goal.note.as_deref(), Some("needs a token"));
    }

    #[test]
    fn stopping_pauses_a_rein_goal_but_keeps_a_claude_goal() {
        let rein = new_goal("ship".into(), GoalDriver::Rein, at());
        let paused = after_turn(&rein, &outcome(TurnStatus::Interrupted, ""), at()).unwrap();
        assert_eq!(paused.goal.status, GoalStatus::Paused);
        assert_eq!(paused.goal.halt, Some(GoalHalt::Interrupted));
        let claude = new_goal("ship".into(), GoalDriver::Harness, at());
        assert_eq!(
            after_turn(&claude, &outcome(TurnStatus::Interrupted, ""), at()),
            None
        );
    }

    #[test]
    fn a_limit_with_a_resume_armed_waits_and_one_without_pauses() {
        let goal = new_goal("ship".into(), GoalDriver::Rein, at());
        let armed = TurnOutcome {
            resume_armed: true,
            ..outcome(TurnStatus::TokenLimit, "")
        };
        assert_eq!(after_turn(&goal, &armed, at()), None);
        let stuck = after_turn(&goal, &outcome(TurnStatus::TokenLimit, ""), at()).unwrap();
        assert_eq!(stuck.goal.status, GoalStatus::Paused);
        assert_eq!(stuck.goal.halt, Some(GoalHalt::UsageLimit));
        // A resume armed while the turn ended normally holds too: the limit
        // ended the work, not the agent.
        let resume_after_completed = TurnOutcome {
            resume_armed: true,
            ..outcome(TurnStatus::Completed, "partial")
        };
        assert_eq!(after_turn(&goal, &resume_after_completed, at()), None);
    }

    #[test]
    fn a_claude_goal_is_met_when_its_turn_ends_after_work() {
        let goal = new_goal("ship".into(), GoalDriver::Harness, at());
        let met = after_turn(&goal, &outcome(TurnStatus::Completed, "done"), at()).unwrap();
        assert_eq!(met.goal.status, GoalStatus::Met);
        let idle = TurnOutcome {
            worked: false,
            ..outcome(TurnStatus::Completed, "")
        };
        assert_eq!(after_turn(&goal, &idle, at()), None);
    }

    #[test]
    fn claude_reports_set_check_and_clear_the_goal() {
        let set = after_report(
            None,
            NativeGoalReport::Set {
                objective: "ship".into(),
            },
            at(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(set.driver, GoalDriver::Harness);
        assert_eq!(set.status, GoalStatus::Active);
        let checked = after_report(
            Some(&set),
            NativeGoalReport::NotMet {
                reason: Some("tests fail".into()),
            },
            at(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(checked.note.as_deref(), Some("tests fail"));
        assert_eq!(
            after_report(Some(&checked), NativeGoalReport::Cleared, at()),
            Some(None)
        );
        // A goal rein drives is not touched by the CLI's reports.
        let rein = new_goal("ship".into(), GoalDriver::Rein, at());
        assert_eq!(
            after_report(Some(&rein), NativeGoalReport::Cleared, at()),
            None
        );
    }

    #[test]
    fn objectives_are_checked() {
        assert!(check_objective("  ").is_err());
        assert_eq!(check_objective(" ship it ").unwrap(), "ship it");
        assert!(check_objective(&"x".repeat(GOAL_OBJECTIVE_MAX + 1)).is_err());
    }
}
