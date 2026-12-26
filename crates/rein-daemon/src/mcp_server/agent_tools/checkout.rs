//! Tools for where a thread runs: read its git checkout, move it to a new
//! worktree or to another computer, and continue a conversation saved by
//! another tool.
//!
//! No tool here takes a folder. Reads use the folder the thread is recorded
//! in, a new worktree goes where the person's settings put one, and an import
//! names a project by the key a scan returned.
//!
//! The parent module decides which sessions may call these. Each thread named
//! passes [`AgentToolsProvider::authorized_target`], also again when a move
//! that waited for a turn really starts.

mod git_view;
mod handoff;
mod import;
mod relocate;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use rein_protocol::{ThreadId, ThreadSummary};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{AgentToolsProvider, read_tool, structured, write_tool};
use crate::threads::ManagerError;

/// The tools this module answers.
pub(super) const NAMES: &[&str] = &[
    "checkout_status",
    "checkout_worktrees",
    "checkout_branches",
    "thread_move_to_worktree",
    "thread_handoff_targets",
    "thread_handoff",
    "conversation_import_scan",
    "conversation_import",
];

/// The longest prompt a move or an import may start a turn with.
const MAX_PROMPT_CHARS: usize = 100_000;
/// How long a call waits for slow work before it answers "still running":
/// under the 60 seconds after which the strictest harness gives up.
const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(45);
/// Finished moves remembered for `checkout_status`.
const MAX_REMEMBERED: usize = 200;

/// Where a thread's move to a worktree has got.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MoveState {
    /// It starts when the turn that asked for it ends.
    Waiting,
    Moving,
    Moved {
        path: String,
        branch: String,
    },
    /// It did not happen, and why.
    NotMoved(String),
}

impl MoveState {
    fn pending(&self) -> bool {
        matches!(self, Self::Waiting | Self::Moving)
    }

    fn json(&self) -> Value {
        match self {
            Self::Waiting => json!({"state": "waiting_for_turn"}),
            Self::Moving => json!({"state": "moving"}),
            Self::Moved { path, branch } => {
                json!({"state": "moved", "path": path, "branch": branch})
            }
            Self::NotMoved(reason) => json!({"state": "not_moved", "reason": reason}),
        }
    }
}

/// The moves to a worktree asked for since the daemon started. One that was
/// still waiting when it stopped is forgotten: the thread stays where it is.
#[derive(Clone, Default)]
pub(super) struct CheckoutState {
    moves: Arc<Mutex<HashMap<ThreadId, MoveState>>>,
}

impl CheckoutState {
    fn get(&self, thread_id: &ThreadId) -> Option<MoveState> {
        self.lock().get(thread_id).cloned()
    }

    fn set(&self, thread_id: &ThreadId, state: MoveState) {
        self.lock().insert(thread_id.clone(), state);
    }

    /// Starts a move, unless the thread already has one under way.
    fn claim(&self, thread_id: &ThreadId, state: MoveState) -> Result<(), ToolError> {
        let mut moves = self.lock();
        if moves.get(thread_id).is_some_and(MoveState::pending) {
            return Err(ToolError::tool(
                "that thread is already moving to a new worktree; checkout_status shows how far it is",
            ));
        }
        if moves.len() >= MAX_REMEMBERED {
            moves.retain(|_, state| state.pending());
        }
        moves.insert(thread_id.clone(), state);
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, MoveState>> {
        self.moves.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tools' schemas.
pub(super) fn definitions() -> Vec<ToolDefinition> {
    let thread = json!({
        "type": "string",
        "minLength": 1,
        "description": "Omit for this thread."
    });
    let prompt = |what: &str| json!({"type": "string", "minLength": 1, "maxLength": MAX_PROMPT_CHARS, "description": what});
    vec![
        read_tool(
            "checkout_status",
            "Read where a thread works: its folder, the project's main checkout, whether it runs in a separate worktree, its branch and commit, how many files have uncommitted changes, and how far it is from its upstream. Also says whether it can move to a new worktree now and shows a move under way.",
            json!({
                "type": "object",
                "properties": {"thread_id": thread},
                "additionalProperties": false
            }),
        ),
        read_tool(
            "checkout_worktrees",
            "List every git worktree of a thread's project, main checkout first, with its folder, its branch or detached commit, and the threads that run in it.",
            json!({
                "type": "object",
                "properties": {"thread_id": thread},
                "additionalProperties": false
            }),
        ),
        read_tool(
            "checkout_branches",
            "List the branches of a thread's project, newest commit first, and the worktree each is checked out in. Remote branches are as of the last fetch. Pass the returned next_offset for more.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread,
                    "kind": {"type": "string", "enum": ["local", "remote", "all"], "default": "local"},
                    "query": {"type": "string", "minLength": 1, "maxLength": 200, "description": "Only names that contain this."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": git_view::MAX_BRANCHES, "default": git_view::DEFAULT_BRANCHES},
                    "offset": {"type": "integer", "minimum": 0, "default": 0}
                },
                "additionalProperties": false
            }),
        ),
        changing(write_tool(
            "thread_move_to_worktree",
            "Move a thread from its project's checkout to a new git worktree and continue it there. The thread keeps its id, history, model and permissions; its agent restarts in the new folder. Without thread_id this thread moves when your turn ends, and its next turn starts there with prompt: call this last, then end your turn. If a message arrives or the person presses Stop first, it stays. Another thread must be idle and moves now; it runs a turn only when you pass prompt. The old checkout is not changed. To start separate work use threads_launch.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": thread,
                    "branch": {"type": "string", "minLength": 1, "maxLength": 200, "description": "Branch for the worktree, new or not checked out anywhere. Omit for a generated name."},
                    "start_from_origin": {"type": "boolean", "default": false, "description": "Fetch first and start the branch from the remote's default branch instead of the current commit."},
                    "changes": {"type": "string", "enum": ["refuse", "leave", "copy"], "default": "refuse", "description": "Uncommitted changes: refuse the move, leave them in the old checkout, or copy them to the new worktree. Ignored files never move."},
                    "prompt": prompt("What the thread does next, in the new worktree.")
                },
                "additionalProperties": false
            }),
        )),
        read_tool(
            "thread_handoff_targets",
            "List the person's other computers this thread can move to, with the projects of the same repository there, or why one cannot take it.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
        changing(write_tool(
            "thread_handoff",
            "Move THIS conversation to another of the person's computers, with its branch and uncommitted changes. Only the main checkout moves. Additional worktrees stay here and must be clean with commits on remote branches. Only when the person asked for it. It moves when your turn ends and is closed here once the other computer has it; no turn starts there until the person writes. So put what is left to do in your last message, then end your turn. A new message here cancels it.",
            json!({
                "type": "object",
                "properties": {
                    "computer": {"type": "string", "minLength": 1, "description": "Name or id, from thread_handoff_targets."},
                    "project_id": {"type": "string", "minLength": 1, "description": "Needed when that computer has more than one matching project."}
                },
                "required": ["computer"],
                "additionalProperties": false
            }),
        )),
        read_tool(
            "conversation_import_scan",
            "Find conversations that Claude Code and Codex saved on this computer outside rein. Without arguments it lists the projects that have some. With project_key it lists that project's conversations, newest first, with the session_id conversation_import takes; pass the returned next_offset for more. Reads them only.",
            json!({
                "type": "object",
                "properties": {
                    "project_key": {"type": "string", "minLength": 1, "description": "From a call without arguments."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": import::MAX_SESSIONS, "default": import::DEFAULT_SESSIONS},
                    "offset": {"type": "integer", "minimum": 0, "default": 0}
                },
                "additionalProperties": false
            }),
        ),
        changing(write_tool(
            "conversation_import",
            "Import ONE conversation that Claude Code or Codex saved outside rein as a rein thread: the one session_id names, else the project's most recent. The others are left alone. Adds the project if it is new. With prompt it also sends that message to the thread, which continues the conversation; the person should be done with it in the other app. A new thread asks the person for approvals and cannot use the thread coordination tools. Calling again finds the same thread and imports nothing twice, but it sends prompt again. Only when the person asked for it.",
            json!({
                "type": "object",
                "properties": {
                    "project_key": {"type": "string", "minLength": 1, "description": "From conversation_import_scan."},
                    "session_id": {"type": "string", "minLength": 1, "description": "From conversation_import_scan with project_key. Omit for the most recent."},
                    "prompt": prompt("Continues the conversation. Omit to only import it.")
                },
                "required": ["project_key"],
                "additionalProperties": false
            }),
        )),
    ]
}

/// A tool whose effect the agent cannot take back.
fn changing(mut tool: ToolDefinition) -> ToolDefinition {
    tool.annotations = Some(ToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(true),
        idempotent_hint: Some(false),
        ..ToolAnnotations::default()
    });
    tool
}

impl AgentToolsProvider {
    /// Answers one tool of [`NAMES`]. The provider has already decided that
    /// this session may use them.
    pub(super) async fn call_checkout(
        &self,
        scope: &McpScope,
        name: &str,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let caller = Self::calling_thread(scope)?;
        let result = match name {
            "checkout_status" => self.checkout_status(scope, &caller, args).await,
            "checkout_worktrees" => self.checkout_worktrees(scope, &caller, args).await,
            "checkout_branches" => self.checkout_branches(scope, &caller, args).await,
            "thread_move_to_worktree" => self.move_to_worktree(scope, &caller, args).await,
            "thread_handoff_targets" => self.handoff_targets(&caller, args).await,
            "thread_handoff" => self.hand_off(&caller, args).await,
            "conversation_import_scan" => self.import_scan(scope, args).await,
            "conversation_import" => self.import_conversation(scope, &caller, args).await,
            other => Err(ToolError::invalid(format!(
                "`{other}` is not a checkout tool"
            ))),
        };
        // One pass over everything that leaves here: titles, branch names,
        // folders and git's own messages can all hold a secret.
        match result {
            Ok(mut result) => {
                for content in &mut result.content {
                    if let Content::Text { text } = content {
                        *text = self.redactor.redact(text);
                    }
                }
                if let Some(value) = result.structured_content.as_mut() {
                    self.mask(value);
                }
                Ok(result)
            }
            Err(mut error) => {
                error.message = self.redactor.redact(&error.message);
                Err(error)
            }
        }
    }

    fn mask(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.redactor.redact(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.mask(item)),
            Value::Object(map) => map.values_mut().for_each(|item| self.mask(item)),
            _ => {}
        }
    }

    /// The thread a call acts on: the caller, or another it may reach.
    async fn checkout_target(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        named: Option<&str>,
    ) -> Result<ThreadId, ToolError> {
        let target = match named.map(str::trim) {
            None => caller.clone(),
            Some("") => return Err(ToolError::invalid("`thread_id` is empty")),
            Some(id) => ThreadId::new(id),
        };
        if &target != caller && self.settings.settings().thread_coordination != Some(true) {
            return Err(ToolError::tool(
                "Working with another thread requires thread coordination",
            ));
        }
        self.authorized_target(scope, &target).await?;
        Ok(target)
    }

    async fn checkout_summary(&self, thread_id: &ThreadId) -> Result<ThreadSummary, ToolError> {
        self.manager.thread_summary(thread_id).await.ok_or_else(|| {
            ToolError::tool(format!("thread {thread_id} was not found on this computer"))
        })
    }
}

fn parse<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    let args = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(args)
        .map_err(|error| ToolError::invalid(format!("invalid arguments: {error}")))
}

/// A given prompt, trimmed; blank or oversized ones are refused.
fn checked_prompt(prompt: Option<String>) -> Result<Option<String>, ToolError> {
    let Some(prompt) = prompt else {
        return Ok(None);
    };
    let prompt = prompt.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(ToolError::invalid(format!(
            "prompt must be 1 to {MAX_PROMPT_CHARS} characters"
        )));
    }
    Ok(Some(prompt.to_owned()))
}

/// A manager's refusal in one sentence or two.
fn explain(error: ManagerError) -> String {
    match error {
        ManagerError::Refused {
            message,
            hint: Some(hint),
        } => format!("{}. {hint}", message.trim_end_matches('.')),
        other => other.to_string(),
    }
}

/// Says who a message is from: the other agent must not take it for the
/// person's word.
fn attributed(title: &str, caller: &ThreadId, message: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "[Message from the agent in rein thread \"{title}\" ({caller}), not from the person]\n\n{message}"
    )
}
