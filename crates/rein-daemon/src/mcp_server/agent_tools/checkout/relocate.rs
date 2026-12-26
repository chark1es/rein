//! `thread_move_to_worktree`.
//!
//! A thread that moves itself is running the turn that asked, so its move
//! waits for that turn and then runs without a caller. Whatever comes of it
//! is said in the thread, which is where the agent goes on reading.

use std::sync::Arc;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{HarnessKind, HostId, ThreadId, TurnId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    ANSWER_WITHIN, AgentToolsProvider, CheckoutState, MoveState, attributed, checked_prompt,
    explain, parse, structured,
};
use crate::fs::FsService;
use crate::subagents::SubagentManager;
use crate::threads::ThreadManager;
use crate::threads::relocate::{Relocated, Relocation, UncommittedChanges};
use crate::worktrees::WorktreeTracker;
use crate::worktrees::create::is_valid_branch_name;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    thread_id: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    start_from_origin: bool,
    #[serde(default)]
    changes: UncommittedChanges,
    prompt: Option<String>,
}

impl MoveArgs {
    fn relocation(&self) -> Result<Relocation, ToolError> {
        let branch = self.branch.as_deref().map(str::trim);
        if let Some(branch) = branch.filter(|branch| !is_valid_branch_name(branch)) {
            return Err(ToolError::invalid(format!(
                "`{branch}` is not a branch name git accepts"
            )));
        }
        if self.start_from_origin && self.changes == UncommittedChanges::Copy {
            return Err(ToolError::invalid(
                "changes copy needs a branch from the current commit; leave start_from_origin out",
            ));
        }
        Ok(Relocation {
            branch: branch.map(str::to_owned),
            start_from_origin: self.start_from_origin,
            changes: self.changes,
        })
    }
}

/// The services a move uses after the call that asked for it has returned.
#[derive(Clone)]
struct Mover {
    manager: Arc<ThreadManager>,
    subagents: Option<Arc<SubagentManager>>,
    fs: Option<Arc<FsService>>,
    worktrees: Option<Arc<WorktreeTracker>>,
    state: CheckoutState,
    host: HostId,
}

impl Mover {
    /// Refuses while a subagent works for the thread: it would report to an
    /// agent that no longer has its conversation or its folder.
    async fn check_subagents(&self, thread_id: &ThreadId) -> Result<(), String> {
        if let Some(subagents) = &self.subagents {
            let running = subagents.list(Some(thread_id), false).await;
            if !running.is_empty() {
                return Err(
                    "this thread has subagents running. Wait for them or stop them first."
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    /// Moves the idle thread and registers its new folder. `own` is the
    /// harness of a session that moves its own thread: it must still be one
    /// that may.
    async fn relocate(
        &self,
        thread_id: &ThreadId,
        own: Option<HarnessKind>,
        relocation: &Relocation,
    ) -> Result<Relocated, String> {
        self.state.set(thread_id, MoveState::Moving);
        let moved = async {
            if !self
                .manager
                .permits_agent_control(thread_id, &self.host, own.map(|harness| (harness, None)))
                .await
            {
                return Err("an agent may no longer move this thread".to_owned());
            }
            self.check_subagents(thread_id).await?;
            self.manager
                .relocate_thread(thread_id, relocation)
                .await
                .map_err(explain)
        }
        .await;
        match &moved {
            Ok(done) => {
                // Without this the person's file views refuse the folder.
                if let Some(fs) = &self.fs
                    && let Err(error) = fs.allow_root(&done.path)
                {
                    tracing::warn!(path = %done.path, %error, "a moved thread's folder was not authorised");
                }
                if let Some(worktrees) = &self.worktrees {
                    worktrees
                        .register_thread_worktree(thread_id, &done.path)
                        .await;
                    worktrees.invalidate_listing();
                }
                self.state.set(
                    thread_id,
                    MoveState::Moved {
                        path: done.path.clone(),
                        branch: done.branch.clone(),
                    },
                );
            }
            Err(reason) => self
                .state
                .set(thread_id, MoveState::NotMoved(reason.clone())),
        }
        moved
    }

    async fn say(&self, thread_id: &ThreadId, text: String) -> Result<TurnId, String> {
        self.manager
            .send_relocation_notice(thread_id, text)
            .await
            .map(|accepted| accepted.turn_id)
            .map_err(explain)
    }

    /// The move of the calling thread, once `turn` is over.
    async fn after_turn(
        self,
        thread_id: ThreadId,
        harness: HarnessKind,
        turn: TurnId,
        relocation: Relocation,
        prompt: Option<String>,
    ) {
        match self.manager.await_relocation_turn(&thread_id, &turn).await {
            Ok(true) => {}
            Ok(false) => {
                self.state.set(
                    &thread_id,
                    MoveState::NotMoved(
                        "a message arrived or the turn was stopped before the move".to_owned(),
                    ),
                );
                return;
            }
            Err(error) => {
                self.state
                    .set(&thread_id, MoveState::NotMoved(explain(error)));
                return;
            }
        }
        let next = prompt.as_deref().unwrap_or("Continue the task.");
        let text = match self.relocate(&thread_id, Some(harness), &relocation).await {
            Ok(done) => format!("{}\n\n{next}", arrival(&done, relocation.changes)),
            Err(reason) => {
                // Someone else has the thread now, or a limit holds it: a
                // message would only start a turn nobody expects.
                let idle = self
                    .manager
                    .thread_summary(&thread_id)
                    .await
                    .is_some_and(|summary| {
                        summary.active_turn_id.is_none()
                            && summary.queued_count == 0
                            && summary.resume_at.is_none()
                    });
                if !idle || self.manager.stopped_by_person(&thread_id).await {
                    return;
                }
                format!(
                    "[rein did not move this thread to a new worktree: {}. It still runs in the same folder, and nothing there changed.]\n\nDo not start the work that was meant for the new worktree here. Fix the cause and ask for the move again, or tell the person.",
                    reason.trim_end_matches('.')
                )
            }
        };
        if let Err(error) = self.say(&thread_id, text).await {
            tracing::warn!(%thread_id, %error, "a thread was not continued after its move to a worktree");
        }
    }
}

/// What the agent must know when it wakes up in the new folder.
fn arrival(done: &Relocated, changes: UncommittedChanges) -> String {
    let edits = match changes {
        _ if !done.dirty => "",
        UncommittedChanges::Copy => " Its uncommitted changes were copied here.",
        _ => " Its uncommitted changes stayed there and are not here.",
    };
    format!(
        "[rein moved this thread to a new git worktree: {}, on branch {}. Work only there from now on. The old checkout {} is unchanged.{edits} Ignored files, such as installed dependencies and build output, were not carried over.]",
        done.path, done.branch, done.from
    )
}

impl AgentToolsProvider {
    fn mover(&self) -> Mover {
        Mover {
            manager: Arc::clone(&self.manager),
            subagents: self.subagents.clone(),
            fs: self.fs.clone(),
            worktrees: self.worktrees.clone(),
            state: self.checkouts.clone(),
            host: self.host.clone(),
        }
    }

    pub(super) async fn move_to_worktree(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: MoveArgs = parse(args)?;
        let relocation = args.relocation()?;
        let target = self
            .checkout_target(scope, caller, args.thread_id.as_deref())
            .await?;
        let prompt = checked_prompt(args.prompt)?;
        let mover = self.mover();
        mover
            .check_subagents(&target)
            .await
            .map_err(ToolError::tool)?;
        if &target == caller {
            self.move_own(scope, mover, target, relocation, prompt)
                .await
        } else {
            self.move_other(caller, mover, target, relocation, prompt)
                .await
        }
    }

    async fn move_own(
        &self,
        scope: &McpScope,
        mover: Mover,
        thread_id: ThreadId,
        relocation: Relocation,
        prompt: Option<String>,
    ) -> Result<CallToolResult, ToolError> {
        let turn = self
            .checkout_summary(&thread_id)
            .await?
            .active_turn_id
            .ok_or_else(|| ToolError::tool("the turn that asked for the move is over"))?;
        self.manager
            .check_relocation_checkout(&thread_id, Some(&turn), &relocation)
            .await
            .map_err(|error| ToolError::tool(explain(error)))?;
        self.checkouts.claim(&thread_id, MoveState::Waiting)?;
        tokio::spawn(mover.after_turn(thread_id.clone(), scope.harness, turn, relocation, prompt));
        Ok(structured(
            "This thread moves to a new worktree when your turn ends, and continues there with your prompt. End your turn now; edits you make before that are still in the old checkout.",
            json!({"thread_id": thread_id, "worktree_move": MoveState::Waiting.json()}),
        ))
    }

    async fn move_other(
        &self,
        caller: &ThreadId,
        mover: Mover,
        thread_id: ThreadId,
        relocation: Relocation,
        prompt: Option<String>,
    ) -> Result<CallToolResult, ToolError> {
        // ADR-225: after the person's Stop nothing starts there by itself.
        if prompt.is_some() && self.manager.stopped_by_person(&thread_id).await {
            return Err(ToolError::tool(
                "the person stopped that thread and has not written to it since; move it without prompt, or ask them",
            ));
        }
        self.manager
            .check_relocation_checkout(&thread_id, None, &relocation)
            .await
            .map_err(|error| ToolError::tool(explain(error)))?;
        let prompt = match prompt {
            Some(prompt) => {
                let title = self
                    .redactor
                    .title(&self.checkout_summary(caller).await?.title);
                Some(attributed(&title, caller, &prompt))
            }
            None => None,
        };
        self.checkouts.claim(&thread_id, MoveState::Moving)?;
        // Its own task: a checkout can take longer than a tool call may, and
        // a call that is given up must not undo it halfway.
        let work = tokio::spawn({
            let thread_id = thread_id.clone();
            let mover = mover.clone();
            async move {
                let done = mover.relocate(&thread_id, None, &relocation).await?;
                let turn = match prompt {
                    Some(prompt) => {
                        let text = format!("{}\n\n{prompt}", arrival(&done, relocation.changes));
                        Some(mover.say(&thread_id, text).await)
                    }
                    None => None,
                };
                Ok::<_, String>((done, turn))
            }
        });
        let (done, turn) = match tokio::time::timeout(ANSWER_WITHIN, work).await {
            Ok(Ok(outcome)) => outcome.map_err(ToolError::tool)?,
            Ok(Err(_)) => {
                let reason = "the move stopped before it finished";
                mover
                    .state
                    .set(&thread_id, MoveState::NotMoved(reason.to_owned()));
                return Err(ToolError::tool(reason));
            }
            Err(_) => {
                return Ok(structured(
                    "Still moving. Do not ask again: checkout_status with this thread_id shows when it is done.",
                    json!({"thread_id": thread_id, "worktree_move": MoveState::Moving.json()}),
                ));
            }
        };
        let said = match &turn {
            Some(Ok(_)) => "It started a turn there.".to_owned(),
            Some(Err(error)) => format!("Its turn did not start: {error}"),
            None => "Its next message continues there.".to_owned(),
        };
        let left = if done.dirty {
            " The old checkout still has its uncommitted changes."
        } else {
            ""
        };
        Ok(structured(
            format!(
                "Moved {thread_id} to {} on branch {}.{left} {said}",
                done.path, done.branch
            ),
            json!({
                "thread_id": thread_id,
                "previous_path": done.from,
                "path": done.path,
                "branch": done.branch,
                "old_checkout_dirty": done.dirty,
                "turn_id": turn.as_ref().and_then(|turn| turn.as_ref().ok()),
                "turn_error": turn.as_ref().and_then(|turn| turn.as_ref().err()),
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Result<Relocation, ToolError> {
        parse::<MoveArgs>(&value)?.relocation()
    }

    #[test]
    fn a_folder_or_a_bad_branch_is_never_accepted() {
        assert!(args(json!({"path": "/etc"})).is_err());
        for branch in ["", "-f", "../up", "a..b", "a b", "x.lock"] {
            assert!(args(json!({"branch": branch})).is_err(), "{branch:?}");
        }
        let plain = args(json!({})).unwrap();
        assert_eq!(plain.branch, None);
        assert_eq!(plain.changes, UncommittedChanges::Refuse);
        assert_eq!(
            args(json!({"branch": " fix/login "})).unwrap().branch,
            Some("fix/login".to_owned())
        );
    }

    #[test]
    fn a_copy_needs_the_current_commit() {
        assert!(args(json!({"changes": "copy"})).is_ok());
        assert!(args(json!({"changes": "leave", "start_from_origin": true})).is_ok());
        assert!(args(json!({"changes": "copy", "start_from_origin": true})).is_err());
        assert!(args(json!({"changes": "discard"})).is_err());
    }

    #[test]
    fn the_agent_is_told_where_its_changes_are() {
        let mut done = Relocated {
            from: "/code/api".into(),
            path: "/trees/api/fix".into(),
            branch: "fix".into(),
            dirty: true,
        };
        assert!(arrival(&done, UncommittedChanges::Copy).contains("copied here"));
        assert!(arrival(&done, UncommittedChanges::Leave).contains("stayed there"));
        done.dirty = false;
        assert!(!arrival(&done, UncommittedChanges::Leave).contains("uncommitted"));
    }
}
