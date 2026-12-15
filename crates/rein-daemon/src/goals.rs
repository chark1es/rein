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
//! rein drives the loop for them (see ADR-144). Native Codex and OpenCode
//! goals are a follow-up.
//!
//! A goal waits with its thread: while the thread waits on something
//! (ADR-078: a watched pull request, a `background_wait` task, a wake-up, a
//! subagent, Claude's background work), a turn that ends counts nothing,
//! starts nothing and never meets the goal. The turn the wait wakes, or one
//! rein starts once it is released, drives the goal on.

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

/// Whether a thread can have a goal: one a person works in, not a subagent's
/// thread or a side chat, which answer to their thread.
pub fn takes_goals(meta: &crate::journal::ThreadMeta) -> bool {
    meta.parent_thread_id.is_none() && meta.subagent_id.is_none() && meta.side_chat_of.is_none()
}

/// A new goal identity.
pub fn new_goal_id() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

const GOAL_ITEM_PREFIX: &str = "item_goal_";

/// The transcript id of a prompt rein writes for the goal `goal_id`: the
/// prompt carries its goal's identity in the queue and in the transcript, so
/// an obsolete one is never delivered and a client shows it as rein's.
pub fn prompt_item_id(goal_id: &str) -> String {
    format!(
        "{GOAL_ITEM_PREFIX}{goal_id}_{}",
        uuid::Uuid::now_v7().simple()
    )
}

/// The goal a prompt rein wrote belongs to, or `None` for any other item.
pub fn goal_of_item(item_id: &str) -> Option<&str> {
    item_id
        .strip_prefix(GOAL_ITEM_PREFIX)?
        .split_once('_')
        .map(|(goal_id, _)| goal_id)
}

const GOAL_CONTROL_PREFIX: &str = "item_goalctl_";

/// The transcript id of a command rein sends to the harness's own goal
/// feature for the goal `goal_id` (Claude Code's `/goal clear`). Unlike a
/// goal's prompt, it is never obsolete: the harness must hear it whatever
/// the thread's goal is by the time it runs.
pub fn control_item_id(goal_id: &str) -> String {
    format!(
        "{GOAL_CONTROL_PREFIX}{goal_id}_{}",
        uuid::Uuid::now_v7().simple()
    )
}

/// Whether `item_id` names a command for the harness's own goal feature.
pub fn is_control_item(item_id: &str) -> bool {
    item_id.starts_with(GOAL_CONTROL_PREFIX)
}

/// The goal a command for the harness's own goal feature was sent for, or
/// `None` for any other item.
pub fn goal_of_control_item(item_id: &str) -> Option<&str> {
    item_id
        .strip_prefix(GOAL_CONTROL_PREFIX)?
        .split_once('_')
        .map(|(goal_id, _)| goal_id)
}

/// Whether the harness itself still holds `goal`, so clearing it must reach
/// the harness: Claude Code's own goal, unless it is met (the CLI forgets a
/// met goal) or Claude dropped it after an error it cannot recover from.
pub fn harness_holds(goal: &ThreadGoal) -> bool {
    goal.driver == GoalDriver::Harness
        && goal.status != GoalStatus::Met
        && goal.halt != Some(GoalHalt::HarnessError)
}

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
        id: Some(new_goal_id()),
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

/// `goal` worked on again under a new identity, with its turn count started
/// over. A goal a restart halted keeps its count: the person did not stop
/// it, so the cap still counts the turns it already had.
pub fn resumed(goal: &ThreadGoal, now: DateTime<Utc>) -> ThreadGoal {
    ThreadGoal {
        id: Some(new_goal_id()),
        status: GoalStatus::Active,
        halt: None,
        turns: if goal.halt == Some(GoalHalt::Restarted) {
            goal.turns
        } else {
            0
        },
        note: None,
        updated_at: now,
        ..goal.clone()
    }
}

/// `goal` once its thread moved to another harness, or `None` when nothing
/// changes (a met goal is a record). The old harness's session, and any goal
/// it kept, is gone, so rein drives the goal from here: an active one is
/// paused for the person to resume on the new harness.
pub fn after_switch(goal: &ThreadGoal, now: DateTime<Utc>) -> Option<ThreadGoal> {
    if goal.status == GoalStatus::Met {
        return None;
    }
    let moved = ThreadGoal {
        driver: GoalDriver::Rein,
        turn_cap: Some(goal.turn_cap.unwrap_or(GOAL_TURN_CAP)),
        updated_at: now,
        ..goal.clone()
    };
    Some(if goal.is_active() {
        halted(&moved, GoalStatus::Paused, GoalHalt::HarnessSwitched, now)
    } else {
        moved
    })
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
/// last non-empty line counts, so quoting the instruction mid-reply does not,
/// and only as prose: a line in a code block (fenced or indented) or wrapped
/// in inline code is an example, not the agent's verdict. Bold still counts.
pub fn verdict(reply: &str) -> Option<Verdict> {
    let lines: Vec<&str> = reply.lines().collect();
    let last = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let raw = lines[last];
    // An indented line is a code block in Markdown.
    if raw.starts_with("    ") || raw.starts_with('\t') {
        return None;
    }
    // A line inside a fence: an odd number of fence lines before it.
    let fences = lines[..last]
        .iter()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("```") || line.starts_with("~~~")
        })
        .count();
    if fences % 2 == 1 {
        return None;
    }
    let line = raw.trim();
    if line.starts_with('`') {
        return None;
    }
    let line = line.trim_matches(|c: char| c == '*' || c == '_').trim();
    if line.eq_ignore_ascii_case(MET_LINE) || line.eq_ignore_ascii_case("GOAL MET.") {
        return Some(Verdict::Met);
    }
    let head = line.get(..BLOCKED_LINE.len())?;
    if head.eq_ignore_ascii_case(BLOCKED_LINE) {
        let reason = line[BLOCKED_LINE.len()..]
            .trim()
            .trim_matches(|c: char| c == '*' || c == '_')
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
    /// Whether the thread waits on something now (ADR-078): a watched pull
    /// request, a `background_wait` task, a wake-up, a subagent, or the
    /// harness's own background work.
    pub held: bool,
    /// Whether the turn raised a failure row, though it ended normally.
    pub failure: bool,
}

/// What happens to a goal after a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfterTurn {
    /// The goal now.
    pub goal: ThreadGoal,
    /// The prompt for the next turn, when rein starts one now.
    pub next_prompt: Option<String>,
    /// The thread waits on something, so the goal waits too: nothing was
    /// counted, and the turn the wait wakes (or one rein starts once it is
    /// released) drives it on.
    pub held: bool,
}

/// The goal after a turn on its thread ended.
///
/// `None` when the turn does not touch the goal: no goal, or one that is not
/// active. Every turn that ends while a goal is active counts toward it,
/// including a person's own message in the middle of the work, unless the
/// thread waits on something: then the goal waits with it.
pub fn after_turn(
    goal: &ThreadGoal,
    outcome: &TurnOutcome<'_>,
    now: DateTime<Utc>,
) -> Option<AfterTurn> {
    if !goal.is_active() {
        return None;
    }
    // A usage limit with a resume armed: the resumed turn goes on with the
    // goal, so nothing changes now. Checked before the turn's status, since
    // Claude reports its limit as a failed turn.
    if outcome.resume_armed {
        return None;
    }
    let done = |goal: ThreadGoal| AfterTurn {
        goal,
        next_prompt: None,
        held: false,
    };
    let hold = || AfterTurn {
        goal: goal.clone(),
        next_prompt: None,
        held: true,
    };
    match goal.driver {
        GoalDriver::Harness => Some(done(match outcome.status {
            // The thread waits on background work Claude's goal check defers
            // to: the goal is not met yet, whatever the turn said.
            TurnStatus::Completed if outcome.held => return None,
            // The CLI held the turn open until its check passed: a turn that
            // ended normally with a reply after the agent worked met the goal
            // (T3 Code's rule: a qualifying root reply and nothing in the
            // background).
            TurnStatus::Completed
                if outcome.worked && !outcome.failure && !outcome.reply.trim().is_empty() =>
            {
                ThreadGoal {
                    status: GoalStatus::Met,
                    halt: None,
                    turns: goal.turns + 1,
                    updated_at: now,
                    ..goal.clone()
                }
            }
            // Claude keeps the goal when a turn is stopped (T3 Code's rule):
            // the next message goes on with it.
            TurnStatus::Completed | TurnStatus::Interrupted => return None,
            TurnStatus::Failed => halted(goal, GoalStatus::Paused, GoalHalt::Failed, now),
            TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
                halted(goal, GoalStatus::Paused, GoalHalt::UsageLimit, now)
            }
        })),
        GoalDriver::Rein => {
            if outcome.held && outcome.status == TurnStatus::Completed {
                return Some(hold());
            }
            let counted = ThreadGoal {
                turns: goal.turns + 1,
                updated_at: now,
                ..goal.clone()
            };
            Some(match outcome.status {
                // A turn that did nothing, or raised a failure while ending
                // normally, would only repeat: pause rather than go on.
                TurnStatus::Completed if !outcome.worked || outcome.failure => {
                    done(halted(&counted, GoalStatus::Paused, GoalHalt::Failed, now))
                }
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
                        held: false,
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
        NativeGoalReport::NotMet { objective, reason } => {
            // Only the check of this goal while it is pursued: a met goal is
            // not taken back, and feedback naming another objective (a
            // project's own Stop hook) says nothing about it.
            let goal = current.filter(|goal| {
                goal.driver == GoalDriver::Harness
                    && goal.is_active()
                    && goal.objective == clip_objective(&objective)
            })?;
            Some(Some(ThreadGoal {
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
            held: false,
            failure: false,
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
                objective: "ship".into(),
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
    fn a_verdict_in_a_code_example_does_not_count() {
        // GPT P2: inline code and indented or fenced code are examples.
        assert_eq!(verdict("End with this line:\n`GOAL MET`"), None);
        assert_eq!(verdict("Like so:\n\n    GOAL BLOCKED: reason"), None);
        assert_eq!(verdict("Like so:\n\tGOAL MET"), None);
        assert_eq!(verdict("Example:\n```\nGOAL MET\n"), None);
        assert_eq!(verdict("Example:\n```\nGOAL MET\n```"), None);
        // Prose after a closed fence still counts, and so does bold.
        assert_eq!(
            verdict("```\ncargo test\n```\nAll green.\nGOAL MET"),
            Some(Verdict::Met)
        );
        assert_eq!(verdict("__GOAL MET__"), Some(Verdict::Met));
    }

    #[test]
    fn a_held_thread_holds_the_goal_without_counting_or_meeting_it() {
        let held = TurnOutcome {
            held: true,
            ..outcome(TurnStatus::Completed, "pushed; waiting on CI\nGOAL MET")
        };
        let rein = new_goal("ship".into(), GoalDriver::Rein, at());
        let step = after_turn(&rein, &held, at()).unwrap();
        assert!(step.held);
        assert_eq!(step.goal, rein, "a held turn changed the goal");
        assert_eq!(step.next_prompt, None);
        // Claude's goal is not met while its check defers to background work.
        let claude = new_goal("ship".into(), GoalDriver::Harness, at());
        assert_eq!(after_turn(&claude, &held, at()), None);
    }

    #[test]
    fn an_empty_or_failing_turn_pauses_a_rein_goal() {
        let goal = new_goal("ship".into(), GoalDriver::Rein, at());
        let empty = TurnOutcome {
            worked: false,
            ..outcome(TurnStatus::Completed, "")
        };
        let paused = after_turn(&goal, &empty, at()).unwrap();
        assert_eq!(paused.goal.status, GoalStatus::Paused);
        assert_eq!(paused.goal.halt, Some(GoalHalt::Failed));
        assert_eq!(paused.next_prompt, None);
        let failing = TurnOutcome {
            failure: true,
            ..outcome(TurnStatus::Completed, "the tool crashed")
        };
        let paused = after_turn(&goal, &failing, at()).unwrap();
        assert_eq!(paused.goal.halt, Some(GoalHalt::Failed));
    }

    #[test]
    fn claudes_limit_reported_as_a_failed_turn_waits_for_the_armed_resume() {
        // The parser reports Claude's usage limit as a limit, then a failed
        // turn; with the resume armed the goal waits for it (GPT P1).
        let goal = new_goal("ship".into(), GoalDriver::Harness, at());
        let limited = TurnOutcome {
            resume_armed: true,
            ..outcome(TurnStatus::Failed, "")
        };
        assert_eq!(after_turn(&goal, &limited, at()), None);
    }

    #[test]
    fn a_claude_goal_needs_a_reply_to_be_met() {
        let goal = new_goal("ship".into(), GoalDriver::Harness, at());
        let silent = outcome(TurnStatus::Completed, "  ");
        assert_eq!(after_turn(&goal, &silent, at()), None);
    }

    #[test]
    fn a_stop_hooks_feedback_never_takes_back_a_met_goal_or_another_objective() {
        let mut goal = new_goal("ship".into(), GoalDriver::Harness, at());
        let other = NativeGoalReport::NotMet {
            objective: "lint".into(),
            reason: Some("lint failed".into()),
        };
        assert_eq!(after_report(Some(&goal), other, at()), None);
        goal.status = GoalStatus::Met;
        let late = NativeGoalReport::NotMet {
            objective: "ship".into(),
            reason: Some("not yet".into()),
        };
        assert_eq!(after_report(Some(&goal), late, at()), None);
    }

    #[test]
    fn a_goal_a_restart_halted_keeps_its_count_on_resume() {
        let mut goal = new_goal("ship".into(), GoalDriver::Rein, at());
        goal.turns = 7;
        let restarted = halted(&goal, GoalStatus::Paused, GoalHalt::Restarted, at());
        let resumed_goal = resumed(&restarted, at());
        assert_eq!(resumed_goal.turns, 7);
        assert_ne!(resumed_goal.id, goal.id, "a resume keeps the old identity");
        let paused = halted(&goal, GoalStatus::Paused, GoalHalt::Paused, at());
        assert_eq!(resumed(&paused, at()).turns, 0);
    }

    #[test]
    fn a_goal_prompt_names_its_goal() {
        let item = prompt_item_id("abc123");
        assert_eq!(goal_of_item(&item), Some("abc123"));
        assert_ne!(item, prompt_item_id("abc123"));
        assert_eq!(goal_of_item("item_user_1"), None);
    }

    #[test]
    fn a_goal_command_names_its_goal() {
        let item = control_item_id("abc123");
        assert_eq!(goal_of_control_item(&item), Some("abc123"));
        assert_eq!(goal_of_item(&item), None);
        assert_eq!(goal_of_control_item(&prompt_item_id("abc123")), None);
    }

    #[test]
    fn only_a_goal_claude_still_holds_needs_its_clear() {
        let goal = new_goal("ship".into(), GoalDriver::Harness, at());
        assert!(harness_holds(&goal));
        assert!(harness_holds(&halted(
            &goal,
            GoalStatus::Stopped,
            GoalHalt::Blocked,
            at()
        )));
        assert!(!harness_holds(&halted(
            &goal,
            GoalStatus::Stopped,
            GoalHalt::HarnessError,
            at()
        )));
        assert!(!harness_holds(&ThreadGoal {
            status: GoalStatus::Met,
            ..goal.clone()
        }));
        assert!(!harness_holds(&new_goal(
            "ship".into(),
            GoalDriver::Rein,
            at()
        )));
    }

    #[test]
    fn objectives_are_checked() {
        assert!(check_objective("  ").is_err());
        assert_eq!(check_objective(" ship it ").unwrap(), "ship it");
        assert!(check_objective(&"x".repeat(GOAL_OBJECTIVE_MAX + 1)).is_err());
    }
}
