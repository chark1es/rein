//! Claude Code's own `/goal`, read from its transcript (ADR-144).
//!
//! In print mode the CLI reports a goal only as transcript lines: a synthetic
//! assistant reply when `/goal` changes it, a synthetic user message when its
//! Stop hook finds the goal unmet and keeps the agent working, and an
//! informational system line when it drops the goal after an error. These
//! were read as failures before (a synthetic reply is otherwise the CLI's
//! error report), so `/goal` showed an error row.

use crate::NativeGoalReport;

const SET: &str = "Goal set: ";
const ACTIVE: &str = "Goal active: ";
const PAUSED: &str = "Goal paused: ";
const CLEARED: &str = "Goal cleared: ";
const NONE_SET: &str = "No goal set";
const DROPPED: &str = "Goal cleared after an unrecoverable error";
const STOP_HOOK: &str = "Stop hook feedback:\n";
const REASON_LINES: [&str; 2] = ["Claude's reason: ", "Last check: "];

/// A synthetic assistant reply that is a goal change, or `None` for any
/// other reply (a real error or quota report).
pub(super) fn from_reply(text: &str) -> Option<NativeGoalReport> {
    let text = text.trim();
    if let Some(objective) = text.strip_prefix(SET) {
        let objective = objective.trim();
        return (!objective.is_empty()).then(|| NativeGoalReport::Set {
            objective: objective.to_owned(),
        });
    }
    if text.starts_with(CLEARED) || text.starts_with(NONE_SET) {
        return Some(NativeGoalReport::Cleared);
    }
    if let Some(rest) = text.strip_prefix(PAUSED) {
        return Some(NativeGoalReport::Paused {
            reason: reason_line(rest),
        });
    }
    if let Some(rest) = text.strip_prefix(ACTIVE) {
        // `<objective> (not yet evaluated)` or `<objective> (3 turns)`.
        let first = rest.lines().next().unwrap_or_default().trim();
        let objective = match first.rfind(" (") {
            Some(at) if first.ends_with(')') => &first[..at],
            _ => first,
        };
        return (!objective.is_empty()).then(|| NativeGoalReport::Active {
            objective: objective.to_owned(),
        });
    }
    None
}

/// An informational system line that drops the goal.
pub(super) fn from_system(content: &str) -> Option<NativeGoalReport> {
    let content = content.trim();
    content
        .starts_with(DROPPED)
        .then(|| NativeGoalReport::Dropped {
            message: content.to_owned(),
        })
}

/// A synthetic user message: the goal Stop hook's feedback when the goal is
/// not met yet, `[<objective>]: <reason>`. Only feedback that names the goal
/// in that prefix is the goal's check (T3 Code's rule): a project's own Stop
/// hook (a lint gate) says something else and stays an ordinary message.
///
/// `known` is the objective the session's last goal report named; with it
/// the prefix must name exactly that goal. Without it (a session resumed
/// after a restart) the objective is read from the prefix, and the daemon
/// compares it with the thread's goal.
pub(super) fn from_hook_feedback(text: &str, known: Option<&str>) -> Option<NativeGoalReport> {
    let feedback = text.strip_prefix(STOP_HOOK)?.trim_start();
    let inside = feedback.strip_prefix('[')?;
    let (objective, reason) = match known {
        Some(objective) => {
            let rest = inside.strip_prefix(objective)?.strip_prefix("]:")?;
            (objective, rest)
        }
        None => inside.split_once("]:")?,
    };
    let objective = objective.trim();
    if objective.is_empty() {
        return None;
    }
    let reason = reason.trim();
    Some(NativeGoalReport::NotMet {
        objective: objective.to_owned(),
        reason: (!reason.is_empty()).then(|| reason.to_owned()),
    })
}

fn reason_line(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        REASON_LINES
            .iter()
            .find_map(|prefix| line.trim().strip_prefix(prefix))
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_replies_are_read_as_goal_changes() {
        assert_eq!(
            from_reply("Goal set: all tests in packages/api pass"),
            Some(NativeGoalReport::Set {
                objective: "all tests in packages/api pass".into()
            })
        );
        assert_eq!(
            from_reply("Goal cleared: all tests pass"),
            Some(NativeGoalReport::Cleared)
        );
        assert_eq!(
            from_reply("No goal set. Usage: `/goal <condition>`"),
            Some(NativeGoalReport::Cleared)
        );
        assert_eq!(
            from_reply("Goal active: ship it (3 turns)"),
            Some(NativeGoalReport::Active {
                objective: "ship it".into()
            })
        );
        assert_eq!(
            from_reply("Goal active: ship it (not yet evaluated)"),
            Some(NativeGoalReport::Active {
                objective: "ship it".into()
            })
        );
        assert_eq!(
            from_reply(
                "Goal paused: ship it\nClaude's reason: needs the API key\nSend a message to continue, or run /goal clear."
            ),
            Some(NativeGoalReport::Paused {
                reason: Some("needs the API key".into())
            })
        );
    }

    #[test]
    fn other_synthetic_replies_are_not_goals() {
        assert_eq!(from_reply("API Error: 500"), None);
        assert_eq!(from_reply("Claude AI usage limit reached|1700000000"), None);
        assert_eq!(from_reply("Goal set:   "), None);
    }

    #[test]
    fn hook_feedback_names_why_the_goal_is_not_met() {
        assert_eq!(
            from_hook_feedback("Stop hook feedback:\n[ship it]: two tests still fail", None),
            Some(NativeGoalReport::NotMet {
                objective: "ship it".into(),
                reason: Some("two tests still fail".into())
            })
        );
        assert_eq!(
            from_hook_feedback(
                "Stop hook feedback:\n[a [b]: c]: still red",
                Some("a [b]: c")
            ),
            Some(NativeGoalReport::NotMet {
                objective: "a [b]: c".into(),
                reason: Some("still red".into())
            })
        );
        assert_eq!(from_hook_feedback("hello", None), None);
    }

    #[test]
    fn another_stop_hooks_feedback_is_not_the_goals_check() {
        // A project's lint gate: no objective prefix at all.
        assert_eq!(
            from_hook_feedback(
                "Stop hook feedback:\nlint failed in src/a.rs",
                Some("ship it")
            ),
            None
        );
        // Feedback naming another objective while this goal is known.
        assert_eq!(
            from_hook_feedback("Stop hook feedback:\n[deploy]: not yet", Some("ship it")),
            None
        );
        assert_eq!(
            from_hook_feedback("Stop hook feedback:\nlint failed", None),
            None
        );
    }

    #[test]
    fn an_unrecoverable_error_drops_the_goal() {
        assert!(matches!(
            from_system("Goal cleared after an unrecoverable error (billing)"),
            Some(NativeGoalReport::Dropped { .. })
        ));
        assert_eq!(from_system("Compacting"), None);
    }
}
