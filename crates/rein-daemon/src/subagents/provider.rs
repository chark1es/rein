//! The `rein__*` MCP tools a parent agent uses to delegate work (ADR-038).
//!
//! The hub mints one token per harness session and passes the session's scope
//! to every provider call. The thread id in that scope is the whole
//! authorization model for delegation: a child may only be spawned by, listed
//! for, or cancelled from the thread that owns the token. The tools therefore
//! never take a parent thread from the model.
//!
//! Waits are clamped ([`MAX_RESULT_WAIT`]) below the strictest harness MCP
//! client deadline, so a healthy `get_subagent_result` always answers instead
//! of the transport timing out underneath it; the caller polls again when the
//! child is slow. A long answer is paged ([`RESULT_PAGE_BYTES`]) so it always
//! fits the hub's output cap.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rein_mcp::provider::{ToolCallContext, ToolError, ToolProvider};
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use rein_protocol::{
    HarnessKind, HostId, RuntimeMode, SpawnSubagentRequest, SubagentBudget, SubagentContext,
    SubagentId, SubagentIsolation, SubagentLaunch, SubagentView, ThreadId,
};
use serde_json::{Value, json};

use super::launch::{display_name, mode_name};
use super::{SubagentError, SubagentManager};

/// Default bounded wait for [`SubagentProvider`]'s result tool.
const DEFAULT_RESULT_WAIT: Duration = Duration::from_secs(30);
/// Longest wait the result tool accepts.
///
/// OpenCode's MCP client gives up on a tool call after 60 seconds, and a call
/// that times out there returns nothing: the agent sees a transport error and
/// may spawn the child again. 45 seconds answers every harness in time, with
/// "still running", so the agent polls again (as T3 Code bounds its waits).
const MAX_RESULT_WAIT: Duration = Duration::from_secs(45);
/// How much of a child's answer one `get_subagent_result` returns. The page
/// travels three times (as text, and as `result` both beside and inside the
/// structured view, which older readers expect), and together they stay below
/// the hub's cap on built-in tool output; were escaping to push them over,
/// the hub drops the structured copy and the text page still fits whole.
const RESULT_PAGE_BYTES: usize = 24 * 1024;

/// The `rein` subagent tool set.
pub struct SubagentProvider {
    manager: Arc<SubagentManager>,
}

impl SubagentProvider {
    /// Creates the provider around the daemon-wide supervisor.
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }

    fn manager(&self) -> &SubagentManager {
        &self.manager
    }
}

#[async_trait]
impl ToolProvider for SubagentProvider {
    fn namespace(&self) -> &str {
        rein_mcp::HUB_SERVER_NAME
    }

    async fn list_tools(&self, scope: &McpScope) -> Vec<ToolDefinition> {
        let at_once = match self.manager().inner.active_limit().await {
            Some(limit) => format!(
                " This computer limits how many subagents a thread may have at work at once: {limit} \
                 when this list was made; subagent_capabilities says the limit now. At the limit, \
                 wait for one with get_subagent_result before you start another."
            ),
            None => String::new(),
        };
        // Delegation only makes sense for a thread-scoped harness session;
        // a CLI client testing tools can still see the definitions.
        let _ = scope;
        let computers = self.manager().computers();
        let host_description = if computers.is_empty() {
            "Another computer on this account to run the child on, by name or host id. \
             Omit it (or name this computer) to run here. No other computer is linked right now."
                .to_owned()
        } else {
            format!(
                "Another computer on this account to run the child on, by host id or name (an \
                 exact id wins; a name two computers share is refused); omit it, or name this \
                 computer, to run here. The child runs there as a thread of its own, in that \
                 computer's checkout of this repository when it has one. Computers: {}.",
                computers
                    .iter()
                    .map(|(name, host, online)| format!(
                        "{name} ({host}, {})",
                        if *online { "online" } else { "offline" }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        vec![
            read_only_tool(
                "subagent_capabilities",
                "List what spawn_subagent can run: this computer and each of the account's other \
                 computers (reachable or not), their installed harnesses and configured ACP \
                 agents, the permission modes each can run in, and its models with the effort \
                 levels and fast tier they take, from the harnesses' own lists. Call it before \
                 choosing a harness, agent, model, effort or computer other than your own.",
                json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            ),
            tool(
                "spawn_subagent",
                &format!(
                    "Start one child agent with only `task`; it does not see this conversation. \
                     Choose its harness, model, effort, fast tier, computer and isolation, or \
                     leave them out for the defaults; call subagent_capabilities first for \
                     anything other than your own harness and model. Separate checkout per \
                     child: isolation 'worktree'. It runs in this thread's permission mode \
                     unless you give it a stricter `mode` or `plan`, and its approvals appear on \
                     this thread. Pass a request_id to make a retry safe. Returns at once with \
                     the subagent id; get_subagent_result waits for its result.{at_once}"
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "task": {
                            "type": "string",
                            "description": "The complete task for the child. It does not see this conversation."
                        },
                        "harness": {
                            "type": "string",
                            "enum": ["claude-code", "codex", "opencode", "antigravity", "acp"],
                            "description": "Harness to run the child on; defaults to this thread's harness, or to acp when you name an agent."
                        },
                        "agent": {
                            "type": "string",
                            "description": "Which configured ACP agent runs the child: an agent id from subagent_capabilities for that computer. Only with harness acp. Its models, modes and effort levels are its own."
                        },
                        "title": {
                            "type": "string",
                            "maxLength": 200,
                            "description": "A short title for the child's thread, one line; omit it to use the task's first line."
                        },
                        "role": {
                            "type": "string",
                            "maxLength": 200,
                            "description": "What the child is for, one line (\"security reviewer\"). It is told this with its task."
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["approval_required", "auto_accept_edits", "full_access"],
                            "description": "The most the child may do without asking, on follow-ups too. Never more than this turn may do: a wider mode is refused. Omit it for this turn's own."
                        },
                        "plan": {
                            "type": "boolean",
                            "description": "Run the child in plan mode: it reads and plans, and changes nothing. Only where subagent_capabilities lists the plan mode."
                        },
                        "request_id": {
                            "type": "string",
                            "maxLength": 128,
                            "description": "Your own unique id for this request, such as a UUID. Send the same id and arguments again after an unclear failure, and you get the child it already started instead of a second one."
                        },
                        "model": {
                            "type": "string",
                            "description": "A model id from subagent_capabilities for that harness and computer; omit it to use this thread's model (on this computer and this thread's harness; another harness here runs its own default, and another computer runs its own default). `default` runs the harness's own default model."
                        },
                        "effort": {
                            "type": "string",
                            "description": "Reasoning effort, one of the model's levels in subagent_capabilities; omit it for this thread's (on this thread's harness; on another computer only when you name a model other than `default`) or the harness's default."
                        },
                        "fast": {
                            "type": "boolean",
                            "description": "The harness's fast tier, where subagent_capabilities does not say the model lacks it; omit it for this thread's setting (on this thread's harness; on another computer only when you name a model other than `default`) or off."
                        },
                        "host": {
                            "type": "string",
                            "description": host_description
                        },
                        "workspace": {
                            "type": "string",
                            "description": "With host: a project's name or path on that computer to run in, or \":new\" for a new folder there. Without it the child runs in that computer's checkout of this repository, else in a new folder there."
                        },
                        "isolation": {
                            "type": "string",
                            "enum": ["shared", "worktree"],
                            "description": "shared (default) runs in this workspace; worktree gets its own git worktree on a new branch. Ask that child to commit its work: the branch is what it hands back, and uncommitted changes are only in its checkout."
                        },
                        "context": {
                            "type": "object",
                            "description": "Optional handoff: {kind:'summary',summary} or {kind:'files',paths,summary?}.",
                            "properties": {
                                "kind": {"type": "string", "enum": ["none", "summary", "files"]},
                                "summary": {"type": "string"},
                                "paths": {"type": "array", "items": {"type": "string"}}
                            },
                            "required": ["kind"]
                        },
                        "budget": {
                            "type": "object",
                            "description": "Optional caps; omitted fields use daemon defaults.",
                            "properties": {
                                "max_turns": {"type": "integer", "minimum": 1},
                                "max_wall_time_secs": {"type": "integer", "minimum": 1},
                                "max_tokens": {"type": "integer", "minimum": 1}
                            }
                        }
                    },
                    "required": ["task"],
                    "additionalProperties": false
                }),
            ),
            read_only_tool(
                "get_subagent_status",
                "Read one subagent you started: its state, budget counters, last activity and, \
                 once it finished, its result. Returns at once; use get_subagent_result to wait.",
                json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": {"type": "string", "description": "Id returned by spawn_subagent."}
                    },
                    "required": ["subagent_id"],
                    "additionalProperties": false
                }),
            ),
            read_only_tool(
                "get_subagent_result",
                "Wait up to wait_secs (at most 45) for a subagent you started to finish, then \
                 return its handoff: result text, usage and changed files. A question or approval \
                 it raises shows on this thread for the person. A timed-out wait says \
                 wait_timed_out and does not stop the child; call again to keep waiting. When it \
                 finishes while this thread is idle, this thread is told, so you can also end \
                 your turn instead of polling. A long result comes in pages: call again with \
                 next_offset to read on.",
                json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": {"type": "string", "description": "Id returned by spawn_subagent."},
                        "wait_secs": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 45,
                            "description": "Bounded wait in seconds (default 30, max 45)."
                        },
                        "offset": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "Where to start reading a long result text, in bytes: the next_offset of the previous page (default 0)."
                        }
                    },
                    "required": ["subagent_id"],
                    "additionalProperties": false
                }),
            ),
            tool(
                "cancel_subagent",
                "Stop one subagent you started: interrupt its turn and stop it on its computer. \
                 One that never completed a turn loses its worktree and branch; any other keeps \
                 its branch. A finished subagent keeps its result.",
                json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": {"type": "string", "description": "Id returned by spawn_subagent."}
                    },
                    "required": ["subagent_id"],
                    "additionalProperties": false
                }),
            ),
            tool(
                "follow_up_subagent",
                "Send a finished subagent a follow-up message. Its thread continues where it \
                 stopped, with a fresh budget, on the same harness and computer; poll \
                 get_subagent_result for the new answer. Fails while it is still working.",
                json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": {"type": "string", "description": "Id returned by spawn_subagent."},
                        "message": {
                            "type": "string",
                            "description": "What the subagent should do next. It remembers its own conversation, not this one."
                        }
                    },
                    "required": ["subagent_id", "message"],
                    "additionalProperties": false
                }),
            ),
            read_only_tool(
                "list_subagents",
                "List this thread's subagents, newest first.",
                json!({
                    "type": "object",
                    "properties": {
                        "include_finished": {
                            "type": "boolean",
                            "description": "Include subagents that already finished (default false)."
                        }
                    },
                    "additionalProperties": false
                }),
            ),
        ]
    }

    async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        context.check_cancelled()?;
        let parent = caller_thread(context)?;
        match tool {
            "subagent_capabilities" => {
                let parent_meta = self.manager.inner.threads.thread_meta(&parent).await;
                let computers = self.manager().capabilities().await;
                let parent_json = parent_meta.as_ref().map(|meta| {
                    json!({
                        "thread_id": parent,
                        "harness": meta.harness.slug(),
                        "agent": meta.agent_id,
                        "model": meta.model,
                        "effort": meta.reasoning_effort,
                        "fast": meta.fast,
                        "runtime_mode": meta.runtime_mode,
                        "host": meta.host,
                    })
                });
                let (limit, active) = self.manager().inner.active_places(&parent).await;
                let structured = json!({
                    "max_active_subagents": limit,
                    "active_subagents": active,
                    "parent": parent_json,
                    "runtime_mode": parent_meta.as_ref().map(|meta| meta.runtime_mode),
                    "computers": computers,
                });
                let mut lines = vec![format!(
                    "Children run in this thread's permission mode ({}) or a stricter one.",
                    parent_meta
                        .as_ref()
                        .map_or("unknown", |meta| mode_name(meta.runtime_mode))
                )];
                if let Some(limit) = limit {
                    lines.push(format!(
                        "This thread may have {} at work at once, on all computers together; \
                         {active} at work now.",
                        super::limit::subagents(limit.into())
                    ));
                }
                for computer in &computers {
                    let place = if computer.here {
                        "this computer".to_owned()
                    } else {
                        format!("{} (host {})", computer.name, computer.host)
                    };
                    if !computer.reachable {
                        lines.push(format!(
                            "{place}: not reachable now ({})",
                            computer.error.as_deref().unwrap_or("no answer")
                        ));
                        continue;
                    }
                    for harness in &computer.harnesses {
                        let models: Vec<String> = harness
                            .models
                            .iter()
                            .map(|model| {
                                let mut text = model.id.clone();
                                if model.default {
                                    text.push_str(" (default)");
                                }
                                if !model.efforts.is_empty() {
                                    text.push_str(&format!(" effort: {}", model.efforts.join("/")));
                                }
                                if model.fast == Some(true) {
                                    text.push_str(" fast");
                                }
                                text
                            })
                            .collect();
                        let agent = harness
                            .agent
                            .as_ref()
                            .map(|agent| format!(" agent {agent}"))
                            .unwrap_or_default();
                        let plan = if harness.modes.contains(&RuntimeMode::Plan) {
                            " (plan mode)"
                        } else {
                            ""
                        };
                        lines.push(format!(
                            "{place} · {}{agent}{plan}: {}",
                            harness.harness,
                            if models.is_empty() {
                                format!("models {}", harness.models_status)
                            } else {
                                models.join(", ")
                            }
                        ));
                    }
                }
                Ok(result_with(structured, lines.join("\n"), false))
            }
            "spawn_subagent" => {
                let request = spawn_request(&parent, &arguments)?;
                let view = self
                    .manager()
                    .spawn_admitted(request, context.admission.clone())
                    .await
                    .map_err(to_tool_error)?;
                Ok(view_result(&view, "spawned"))
            }
            "get_subagent_status" => {
                let id = subagent_id(&arguments)?;
                let view = self
                    .manager()
                    .get(&id)
                    .await
                    .ok_or_else(|| not_found(&id))?;
                ensure_parent(&view, &parent)?;
                Ok(view_result(&view, "status"))
            }
            "get_subagent_result" => {
                let id = subagent_id(&arguments)?;
                let wait = result_wait(&arguments)?;
                let offset = arguments
                    .get("offset")
                    .and_then(Value::as_u64)
                    .map_or(0, |offset| usize::try_from(offset).unwrap_or(usize::MAX));
                context
                    .report_progress(
                        0.0,
                        Some(1.0),
                        Some(format!("waiting up to {}s for {id}", wait.as_secs())),
                    )
                    .await;
                let view = self
                    .manager()
                    .wait(&id, wait)
                    .await
                    .map_err(to_tool_error)?;
                ensure_parent(&view, &parent)?;
                // The parent agent has the result now: the child's end does
                // not wake it again.
                if view.is_terminal() {
                    self.manager().note_result_read(&id).await;
                }
                Ok(result_view(&view, offset))
            }
            "cancel_subagent" => {
                let id = subagent_id(&arguments)?;
                let existing = self
                    .manager()
                    .get(&id)
                    .await
                    .ok_or_else(|| not_found(&id))?;
                ensure_parent(&existing, &parent)?;
                let view = self.manager().cancel(&id).await.map_err(to_tool_error)?;
                Ok(view_result(&view, "cancelled"))
            }
            "follow_up_subagent" => {
                let id = subagent_id(&arguments)?;
                let message = arguments
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|message| !message.is_empty())
                    .ok_or_else(|| {
                        ToolError::invalid("follow_up_subagent requires a non-empty \"message\"")
                    })?
                    .to_owned();
                let existing = self
                    .manager()
                    .get(&id)
                    .await
                    .ok_or_else(|| not_found(&id))?;
                ensure_parent(&existing, &parent)?;
                let view = self
                    .manager()
                    .follow_up(&id, &message, Some(context.admission.clone()))
                    .await
                    .map_err(to_tool_error)?;
                Ok(view_result(&view, "following up"))
            }
            "list_subagents" => {
                let include_finished = arguments
                    .get("include_finished")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let views = self.manager().list(Some(&parent), include_finished).await;
                Ok(views_result(&views))
            }
            other => Err(ToolError::protocol(
                rein_mcp::jsonrpc::METHOD_NOT_FOUND,
                format!("unknown rein tool \"{other}\""),
            )),
        }
    }
}

fn tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    ToolDefinition::new(name, Some(description.into()), schema)
}

fn read_only_tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    let mut definition = tool(name, description, schema);
    definition.annotations = Some(ToolAnnotations {
        read_only_hint: Some(true),
        idempotent_hint: Some(true),
        ..ToolAnnotations::default()
    });
    definition
}

fn caller_thread(context: &ToolCallContext) -> Result<ThreadId, ToolError> {
    context.scope.thread_id.clone().ok_or_else(|| {
        ToolError::invalid(
            "delegation needs a session bound to a thread; open the thread that should delegate",
        )
    })
}

fn spawn_request(parent: &ThreadId, arguments: &Value) -> Result<SpawnSubagentRequest, ToolError> {
    let task = arguments
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|task| !task.is_empty())
        .ok_or_else(|| ToolError::invalid("spawn_subagent requires a non-empty \"task\""))?
        .to_owned();
    let harness = arguments
        .get("harness")
        .and_then(Value::as_str)
        .map(parse_harness)
        .transpose()?;
    let model = arguments
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let host = text("host").map(HostId::new);
    let workspace = text("workspace");
    if workspace.is_some() && host.is_none() {
        return Err(ToolError::invalid(
            "workspace names a folder on another computer; pass host too",
        ));
    }
    let isolation = match arguments.get("isolation").and_then(Value::as_str) {
        None | Some("shared") => SubagentIsolation::Shared,
        Some("worktree") => SubagentIsolation::Worktree,
        Some(other) => {
            return Err(ToolError::invalid(format!(
                "isolation must be \"shared\" or \"worktree\", not \"{other}\""
            )));
        }
    };
    let fast = match arguments.get("fast") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(fast)) => Some(*fast),
        Some(_) => return Err(ToolError::invalid("fast must be true or false")),
    };
    let plan = match arguments.get("plan") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(plan)) => *plan,
        Some(_) => return Err(ToolError::invalid("plan must be true or false")),
    };
    // Never dropped when it is not a string: a caller that asked for less
    // must not get more.
    let mode = match arguments.get("mode") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_mode(value)?),
    };
    for key in ["agent", "title", "role", "request_id"] {
        if arguments
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return Err(ToolError::invalid(format!("{key} must be a string")));
        }
    }
    Ok(SpawnSubagentRequest {
        parent_thread: parent.clone(),
        task,
        harness,
        host,
        workspace,
        model,
        reasoning_effort: text("effort"),
        fast,
        isolation,
        context: parse_context(arguments.get("context"))?,
        budget: parse_budget(arguments.get("budget"))?,
        launch: SubagentLaunch {
            title: text("title"),
            role: text("role"),
            mode,
            plan,
            agent_id: text("agent"),
            request_id: text("request_id"),
        },
    })
}

fn parse_mode(value: &Value) -> Result<RuntimeMode, ToolError> {
    match value.as_str() {
        Some("approval_required") => Ok(RuntimeMode::ApprovalRequired),
        Some("auto_accept_edits") => Ok(RuntimeMode::AutoAcceptEdits),
        Some("full_access") => Ok(RuntimeMode::FullAccess),
        Some("plan") => Err(ToolError::invalid(
            "plan is not a mode; pass plan: true instead",
        )),
        _ => Err(ToolError::invalid(format!(
            "unknown mode {value}; use approval_required, auto_accept_edits or full_access"
        ))),
    }
}

fn parse_harness(value: &str) -> Result<HarnessKind, ToolError> {
    match value {
        "claude-code" | "claude_code" | "claude" => Ok(HarnessKind::ClaudeCode),
        "codex" => Ok(HarnessKind::Codex),
        "opencode" => Ok(HarnessKind::Opencode),
        "antigravity" => Ok(HarnessKind::Antigravity),
        "acp" => Ok(HarnessKind::Acp),
        other => Err(ToolError::invalid(format!(
            "unknown harness \"{other}\"; use claude-code, codex, opencode, antigravity or acp"
        ))),
    }
}

fn parse_context(value: Option<&Value>) -> Result<SubagentContext, ToolError> {
    let Some(value) = value else {
        return Ok(SubagentContext::None);
    };
    if value.is_null() {
        return Ok(SubagentContext::None);
    }
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("context needs a \"kind\" of none, summary or files"))?;
    match kind {
        "none" => Ok(SubagentContext::None),
        "summary" => {
            let summary = value
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ToolError::invalid("context.kind \"summary\" needs a \"summary\" string")
                })?;
            Ok(SubagentContext::Summary {
                summary: summary.to_owned(),
            })
        }
        "files" => {
            let paths = value
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ToolError::invalid("context.kind \"files\" needs a \"paths\" array")
                })?
                .iter()
                .map(|path| {
                    path.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ToolError::invalid("context.paths entries must be strings"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let summary = value
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(SubagentContext::Files { paths, summary })
        }
        other => Err(ToolError::invalid(format!(
            "unknown context kind \"{other}\"; use none, summary or files"
        ))),
    }
}

fn parse_budget(value: Option<&Value>) -> Result<SubagentBudget, ToolError> {
    let Some(value) = value else {
        return Ok(SubagentBudget::default());
    };
    if value.is_null() {
        return Ok(SubagentBudget::default());
    }
    let number = |field: &str| -> Result<Option<u64>, ToolError> {
        match value.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(number) => number.as_u64().map(Some).ok_or_else(|| {
                ToolError::invalid(format!("budget.{field} must be a positive integer"))
            }),
        }
    };
    let max_turns = number("max_turns")?
        .map(|turns| {
            u32::try_from(turns).map_err(|_| ToolError::invalid("budget.max_turns is too large"))
        })
        .transpose()?;
    Ok(SubagentBudget {
        max_turns,
        max_wall_time_secs: number("max_wall_time_secs")?,
        max_tokens: number("max_tokens")?,
    })
}

fn subagent_id(arguments: &Value) -> Result<SubagentId, ToolError> {
    let value = arguments
        .get("subagent_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            ToolError::invalid("this tool requires \"subagent_id\", the id spawn_subagent returned")
        })?;
    Ok(SubagentId::new(value))
}

fn result_wait(arguments: &Value) -> Result<Duration, ToolError> {
    let seconds = arguments
        .get("wait_secs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_RESULT_WAIT.as_secs());
    let wait = Duration::from_secs(seconds.min(MAX_RESULT_WAIT.as_secs()));
    Ok(wait)
}

fn ensure_parent(view: &SubagentView, parent: &ThreadId) -> Result<(), ToolError> {
    if &view.parent_thread_id == parent {
        return Ok(());
    }
    Err(ToolError::invalid(format!(
        "subagent {} belongs to another thread",
        view.subagent_id
    )))
}

fn not_found(id: &SubagentId) -> ToolError {
    ToolError::invalid(format!(
        "subagent {id} does not exist; call list_subagents to see this thread's children"
    ))
}

fn to_tool_error(error: SubagentError) -> ToolError {
    if let SubagentError::AtLimit { limit, active } = error {
        return ToolError::invalid(format!(
            "nothing was started: this thread has {} at work and this computer allows {limit} at \
             once. Wait for one to finish with get_subagent_result (list_subagents lists them), \
             then try again",
            super::limit::subagents(active)
        ));
    }
    ToolError::invalid(format!("{error}; {}", error.hint()))
}

fn view_result(view: &SubagentView, action: &str) -> CallToolResult {
    let structured = json!({
        "action": action,
        "subagent": view,
    });
    let text = format!(
        "{} {} — {} on {:?} (state: {:?}, {} turns, {} tokens, {}ms)",
        action,
        view.subagent_id,
        display_name(view),
        view.harness,
        view.state,
        view.progress.turns_started,
        view.progress.tokens,
        view.progress.elapsed_ms,
    );
    result_with(structured, text, false)
}

fn views_result(views: &[SubagentView]) -> CallToolResult {
    let structured = json!({ "subagents": views });
    if views.is_empty() {
        return result_with(structured, "this thread has no subagents".to_owned(), false);
    }
    let mut lines = Vec::with_capacity(views.len());
    for view in views {
        lines.push(format!(
            "{} [{:?}] {:?} on {:?} — {}",
            view.subagent_id,
            view.state,
            view.harness,
            view.host,
            display_name(view),
        ));
    }
    result_with(structured, lines.join("\n"), false)
}

fn result_view(view: &SubagentView, offset: usize) -> CallToolResult {
    // As T3 Code's wait: a timed-out wait says so, and the child keeps going.
    let page = view
        .result
        .as_ref()
        .map(|result| page_of(&result.text, offset));
    let mut paged = view.clone();
    if let (Some(result), Some(page)) = (paged.result.as_mut(), page.as_ref()) {
        result.text = page.text.to_owned();
    }
    let structured = json!({
        "subagent": paged,
        "wait_timed_out": !view.is_terminal(),
        "result": paged.result,
        "text_offset": page.as_ref().map(|page| page.start),
        "text_bytes": view.result.as_ref().map(|result| result.text.len()),
        "next_offset": page.as_ref().and_then(|page| page.next),
    });
    let text = match (view.result.as_ref(), page.as_ref()) {
        (Some(result), Some(page)) if view.state == rein_protocol::SubagentState::Completed => {
            if result.text.trim().is_empty() {
                format!("{} completed without a text result", view.subagent_id)
            } else {
                page.with_footer(result.text.len())
            }
        }
        (Some(result), _) if result.error.is_some() => format!(
            "{} finished as {:?}: {}",
            view.subagent_id,
            view.state,
            result.error.as_deref().unwrap_or("no detail")
        ),
        (Some(result), Some(page)) if !result.text.trim().is_empty() => format!(
            "{} finished as {:?}:\n\n{}",
            view.subagent_id,
            view.state,
            page.with_footer(result.text.len())
        ),
        (Some(_), _) => format!(
            "{} finished as {:?} with no text result",
            view.subagent_id, view.state
        ),
        _ => format!(
            "{} is still {:?}; the wait timed out and it keeps running. Do other work, or call \
             get_subagent_result again to keep waiting",
            view.subagent_id, view.state
        ),
    };
    result_with(structured, text, false)
}

/// One page of a child's answer.
struct Page<'a> {
    text: &'a str,
    start: usize,
    next: Option<usize>,
}

impl Page<'_> {
    /// The page, with where to read on when more follows.
    fn with_footer(&self, total: usize) -> String {
        match self.next {
            Some(next) => format!(
                "{}\n\n[rein: bytes {}–{} of {total}. Call get_subagent_result with offset={next} \
                 to read on.]",
                self.text, self.start, next
            ),
            None if self.start > 0 => format!(
                "{}\n\n[rein: bytes {}–{total} of {total}, the end of the result.]",
                self.text, self.start
            ),
            None => self.text.to_owned(),
        }
    }
}

/// The [`RESULT_PAGE_BYTES`] of `text` from `offset`, both ends moved back to
/// a character boundary. An offset past the end reads as an empty last page.
fn page_of(text: &str, offset: usize) -> Page<'_> {
    let floor = |mut at: usize| {
        at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let start = floor(offset);
    let mut end = floor(start.saturating_add(RESULT_PAGE_BYTES));
    if end == start && start < text.len() {
        // A page always moves forward, even past one wide character.
        end = (start + 1..=text.len())
            .find(|at| text.is_char_boundary(*at))
            .unwrap_or(text.len());
    }
    Page {
        text: &text[start..end],
        start,
        next: (end < text.len()).then_some(end),
    }
}

fn result_with(structured: Value, text: String, is_error: bool) -> CallToolResult {
    CallToolResult {
        content: vec![Content::text(text)],
        structured_content: Some(structured),
        is_error,
        meta: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_arguments_become_a_request() {
        let request = spawn_request(
            &ThreadId::new("th_1"),
            &json!({
                "task": "  reply with pong  ",
                "harness": "codex",
                "isolation": "worktree",
                "context": {"kind": "files", "paths": ["src/lib.rs"]},
                "budget": {"max_turns": 2}
            }),
        )
        .unwrap();
        assert_eq!(request.task, "reply with pong");
        assert_eq!(request.harness, Some(HarnessKind::Codex));
        assert_eq!(request.isolation, SubagentIsolation::Worktree);
        assert_eq!(request.context.paths(), ["src/lib.rs".to_owned()]);
        assert_eq!(request.budget.max_turns, Some(2));
    }

    #[test]
    fn launch_arguments_become_the_childs_limits() {
        let parent = ThreadId::new("th_1");
        let request = spawn_request(
            &parent,
            &json!({
                "task": "read the diff",
                "title": " Diff review ",
                "role": "reviewer",
                "mode": "approval_required",
                "plan": true,
                "agent": "deepseek",
                "request_id": "req-1"
            }),
        )
        .unwrap();
        assert_eq!(
            request.launch,
            SubagentLaunch {
                title: Some("Diff review".into()),
                role: Some("reviewer".into()),
                mode: Some(RuntimeMode::ApprovalRequired),
                plan: true,
                agent_id: Some("deepseek".into()),
                request_id: Some("req-1".into()),
            }
        );
        assert!(
            spawn_request(&parent, &json!({"task": "x"}))
                .unwrap()
                .launch
                .is_empty()
        );

        // A limit that cannot be read is refused, never ignored.
        for (arguments, named) in [
            (json!({"task": "x", "mode": "strict"}), "unknown mode"),
            (json!({"task": "x", "mode": 1}), "unknown mode"),
            (json!({"task": "x", "mode": "plan"}), "plan: true"),
            (json!({"task": "x", "plan": "yes"}), "plan must be"),
            (json!({"task": "x", "request_id": 7}), "request_id must be"),
        ] {
            let error = spawn_request(&parent, &arguments).unwrap_err();
            assert!(error.message.contains(named), "{}", error.message);
        }
    }

    #[test]
    fn bad_harness_and_budget_are_rejected_with_a_hint() {
        let error = spawn_request(
            &ThreadId::new("th_1"),
            &json!({"task": "x", "harness": "gpt"}),
        )
        .unwrap_err();
        assert!(error.message.contains("unknown harness"));

        let error = spawn_request(
            &ThreadId::new("th_1"),
            &json!({"task": "x", "budget": {"max_turns": -1}}),
        )
        .unwrap_err();
        assert!(error.message.contains("max_turns"));
    }

    #[test]
    fn result_waits_are_bounded() {
        let wait = result_wait(&json!({"wait_secs": 10_000})).unwrap();
        assert_eq!(wait, MAX_RESULT_WAIT);
        assert_eq!(result_wait(&json!({})).unwrap(), DEFAULT_RESULT_WAIT);
    }

    #[test]
    fn a_result_wait_answers_inside_opencodes_sixty_second_deadline() {
        // OpenCode cuts an MCP tool call at 60 s and the agent then sees a
        // transport error instead of "still running".
        let wait = result_wait(&json!({"wait_secs": 180})).unwrap();
        assert!(wait <= Duration::from_secs(45), "waits {wait:?}");
    }

    fn finished_view(text: String) -> SubagentView {
        let mut view = SubagentView {
            subagent_id: SubagentId::new("sa_1"),
            parent_thread_id: ThreadId::new("th_parent"),
            child_thread_id: Some(ThreadId::new("th_child")),
            task: "t".into(),
            harness: HarnessKind::Codex,
            host: HostId::new("host_local"),
            model: "m".into(),
            isolation: SubagentIsolation::Shared,
            workspace_path: "/tmp".into(),
            branch: None,
            depth: 1,
            state: rein_protocol::SubagentState::Completed,
            agent_state: rein_protocol::AgentState::Done,
            progress: Default::default(),
            budget: Default::default(),
            context: Default::default(),
            credential: rein_protocol::SubagentCredential {
                label: "parent".into(),
                shared_with_parent: true,
            },
            created_at: chrono::Utc::now(),
            started_at: None,
            finished_at: None,
            result: None,
            remote: None,
            nested: None,
            launch: Default::default(),
        };
        view.result = Some(rein_protocol::SubagentResult {
            text,
            ..Default::default()
        });
        view
    }

    #[test]
    fn a_long_result_comes_in_pages_that_fit_the_hub_cap() {
        let text = "é".repeat(RESULT_PAGE_BYTES + 7); // two pages and a bit, in bytes
        let view = finished_view(text.clone());
        let mut read = String::new();
        let mut offset = 0;
        for _ in 0..6 {
            let result = result_view(&view, offset);
            let structured = result.structured_content.clone().expect("structured");
            let page = structured["result"]["text"]
                .as_str()
                .expect("page")
                .to_owned();
            let size = serde_json::to_vec(&structured).unwrap().len() + result.text_bytes();
            assert!(
                size <= rein_mcp::hub::PROVIDER_MAX_OUTPUT_BYTES,
                "a page of {size} bytes would be cut"
            );
            read.push_str(&page);
            match structured["next_offset"].as_u64() {
                Some(next) => {
                    assert!(result.text_output().contains(&format!("offset={next}")));
                    offset = next as usize;
                }
                None => break,
            }
        }
        assert_eq!(read, text, "the pages add up to the whole result");
        // A short result reads whole, with no footer.
        let short = result_view(&finished_view("done".into()), 0);
        assert_eq!(short.text_output(), "done");
    }
}
