//! `thread_handoff_targets` and `thread_handoff`: the calling thread's move to
//! another of the person's computers (ADR-176).
//!
//! The move itself is the one the app offers, with its Labs switch on both
//! computers, its repository match and its confirmed receipt. It carries no
//! prompt, so nothing runs there until the person writes.

use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use rein_protocol::{MoveFailure, MoveTarget, ThreadId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AgentToolsProvider, MoveState, explain, parse, structured};
use crate::subagents::SubagentManager;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffArgs {
    computer: String,
    project_id: Option<String>,
}

/// Why a computer cannot take the thread, for text.
fn reason(failure: &MoveFailure) -> &'static str {
    match failure {
        MoveFailure::Offline => "it cannot be reached",
        MoveFailure::Update => "rein there needs an update",
        MoveFailure::Disabled => "thread moves are off there (Settings → Labs)",
        MoveFailure::SourceDisabled => "thread moves are off on this computer (Settings → Labs)",
        MoveFailure::Repository => "it has no project of this repository",
        MoveFailure::Dirty => "its checkout has uncommitted changes",
        MoveFailure::SecondaryCheckout => {
            "finish any Git operations in the thread’s other worktrees here, then commit and push local changes before moving"
        }
        MoveFailure::Detached => "this checkout is on no branch",
        MoveFailure::Upstream => "this branch shares no commit with a remote branch",
        MoveFailure::Submodules => "the repository uses submodules",
        MoveFailure::Lfs => "the repository uses Git LFS",
        MoveFailure::Size => "the changes are too large to send",
        MoveFailure::Git => "git could not read or restore the checkout",
        MoveFailure::GitTimeout => "git took too long",
        MoveFailure::Harness => "this thread's agent cannot move",
        MoveFailure::HarnessMissing => "this thread's agent is not installed there",
        MoveFailure::HarnessTimeout => "its agent did not answer in time",
        MoveFailure::Busy => "this thread still has work running",
        MoveFailure::DestinationBusy => "it is receiving other threads",
        MoveFailure::NotRoot => "this thread does not run at the top of a git checkout",
        MoveFailure::Interrupted => "the check was interrupted",
        MoveFailure::Unknown => "it gave a reason this version of rein does not know",
    }
}

/// The computer and project a call means, out of what is really there.
fn choose<'a>(
    targets: &'a [MoveTarget],
    computer: &str,
    project_id: Option<&str>,
) -> Result<(&'a MoveTarget, &'a str), ToolError> {
    let computer = computer.trim();
    let named: Vec<&MoveTarget> = targets
        .iter()
        .filter(|target| target.computer.as_str() == computer)
        .collect();
    let named = if named.is_empty() {
        targets
            .iter()
            .filter(|target| target.name.eq_ignore_ascii_case(computer))
            .collect()
    } else {
        named
    };
    let target = match named.as_slice() {
        [target] => *target,
        [] => {
            let known: Vec<&str> = targets.iter().map(|target| target.name.as_str()).collect();
            return Err(ToolError::tool(if known.is_empty() {
                "no other computer of the person is online with a project of this repository"
                    .to_owned()
            } else {
                format!(
                    "no computer named `{computer}` can take this thread; there is {}",
                    known.join(", ")
                )
            }));
        }
        _ => {
            return Err(ToolError::invalid(format!(
                "more than one computer is named `{computer}`; pass its id"
            )));
        }
    };
    if let Some(failure) = &target.reason {
        return Err(ToolError::tool(format!(
            "{} cannot take this thread: {}",
            target.name,
            reason(failure)
        )));
    }
    let list = || {
        target
            .projects
            .iter()
            .map(|project| format!("{} ({})", project.id, project.path))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let project = match (project_id.map(str::trim), target.projects.as_slice()) {
        (Some(wanted), projects) => projects
            .iter()
            .find(|project| project.id == wanted)
            .ok_or_else(|| {
                ToolError::tool(format!(
                    "{} has no matching project `{wanted}`; it has {}",
                    target.name,
                    list()
                ))
            })?,
        (None, [project]) => project,
        (None, []) => {
            return Err(ToolError::tool(format!(
                "{} has no project of this repository",
                target.name
            )));
        }
        (None, _) => {
            return Err(ToolError::invalid(format!(
                "{} has more than one project of this repository; pass project_id: {}",
                target.name,
                list()
            )));
        }
    };
    Ok((target, project.id.as_str()))
}

impl AgentToolsProvider {
    fn mover_of_threads(&self) -> Result<&SubagentManager, ToolError> {
        self.subagents
            .as_deref()
            .ok_or_else(|| ToolError::tool("this build of rein cannot reach other computers"))
    }

    async fn move_targets(&self, thread_id: &ThreadId) -> Result<Vec<MoveTarget>, ToolError> {
        self.mover_of_threads()?
            .thread_move_options(thread_id)
            .await
            .map_err(|failure| {
                ToolError::tool(format!("this thread cannot move: {}", reason(&failure)))
            })
    }

    pub(super) async fn handoff_targets(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let NoArgs {} = parse(args)?;
        let targets = self.move_targets(caller).await?;
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        for target in &targets {
            let blocked = target.reason.as_ref().map(reason);
            lines.push(match blocked {
                Some(why) => format!("{} — cannot take it: {why}", target.name),
                None => format!(
                    "{} — {}",
                    target.name,
                    target
                        .projects
                        .iter()
                        .map(|project| project.path.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
            rows.push(json!({
                "computer": target.computer,
                "name": target.name,
                "projects": target.projects,
                "blocked_by": blocked,
            }));
        }
        Ok(structured(
            if lines.is_empty() {
                "No other computer is online with a project of this repository.".to_owned()
            } else {
                lines.join("\n")
            },
            json!({"computers": rows}),
        ))
    }

    pub(super) async fn hand_off(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: HandoffArgs = parse(args)?;
        let service = self.mover_of_threads()?;
        if self
            .checkouts
            .get(caller)
            .is_some_and(|state| MoveState::pending(&state))
        {
            return Err(ToolError::tool(
                "this thread is about to move to a new worktree, so it cannot also move to another computer",
            ));
        }
        // Each of these would make the move fail once the turn is over, when
        // nobody is left to hear it.
        if self.checkout_summary(caller).await?.queued_count > 0 {
            return Err(ToolError::tool(
                "a message is queued in this thread, so it would not move; answer that first",
            ));
        }
        if !service.list(Some(caller), false).await.is_empty() {
            return Err(ToolError::tool(
                "this thread has subagents running; wait for them or stop them first",
            ));
        }
        let targets = self.move_targets(caller).await?;
        let (target, project_id) = choose(&targets, &args.computer, args.project_id.as_deref())?;
        let summary = service
            .move_thread_to_computer(
                caller.clone(),
                target.computer.clone(),
                project_id.to_owned(),
            )
            .await
            .map_err(|error| ToolError::tool(explain(error)))?;
        Ok(structured(
            format!(
                "This thread moves to {} when your turn ends. Say in your last message what is left to do, then end your turn. If the move fails the thread stays here and shows why.",
                target.name
            ),
            json!({
                "thread_id": caller,
                "computer": target.computer,
                "name": target.name,
                "project_id": project_id,
                "computer_move": summary.computer_move,
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use rein_protocol::{HostId, MoveProject};

    use super::*;

    fn target(id: &str, name: &str, projects: &[&str], failure: Option<MoveFailure>) -> MoveTarget {
        MoveTarget {
            computer: HostId::new(id),
            name: name.into(),
            projects: projects
                .iter()
                .map(|id| MoveProject {
                    id: (*id).into(),
                    path: format!("/code/{id}"),
                })
                .collect(),
            reason: failure,
        }
    }

    #[test]
    fn a_computer_is_found_by_id_or_name_and_must_be_able_to_take_the_thread() {
        let targets = [
            target("host_1", "Studio", &["api"], None),
            target("host_2", "Laptop", &[], Some(MoveFailure::Disabled)),
            target("host_3", "Twin", &["a"], None),
            target("host_4", "twin", &["b"], None),
        ];
        assert_eq!(choose(&targets, "host_1", None).unwrap().1, "api");
        assert_eq!(choose(&targets, " studio ", None).unwrap().1, "api");
        assert_eq!(choose(&targets, "host_4", None).unwrap().1, "b");
        let refused = |computer| choose(&targets, computer, None).unwrap_err().message;
        assert!(refused("Laptop").contains("off there"));
        assert!(refused("Twin").contains("more than one"));
        assert!(refused("Desktop").contains("Studio"));
        assert!(choose(&[], "Studio", None).is_err());
    }

    #[test]
    fn a_project_is_asked_for_only_when_there_is_a_choice() {
        let targets = [target("host_1", "Studio", &["api", "api-two"], None)];
        let asked = choose(&targets, "Studio", None).unwrap_err().message;
        assert!(asked.contains("api-two"), "{asked}");
        assert_eq!(
            choose(&targets, "Studio", Some("api-two")).unwrap().1,
            "api-two"
        );
        assert!(choose(&targets, "Studio", Some("other")).is_err());
    }
}
