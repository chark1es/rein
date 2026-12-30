//! rein's own tools for agents it runs.
//!
//! By default a session acts only on the thread named in its token. The
//! optional coordination tools have a separate machine-level grant and
//! check both the calling turn and any target thread. Tools read live state
//! (`PrLinkService`, the thread journal, the forge and the scheduler), never a
//! cache of their own.
//!
//! The wait tools (ADR-078) let an agent end its turn without the thread
//! reading as finished: `watch_pull_request`, `background_wait` and
//! `schedule_wakeup` each leave a wait that keeps the thread Waiting until the
//! thing it waits on wakes it, is cleared, or expires.

mod appearance;
mod checkout;
mod claude_workflow;
mod controls;
mod coordination;
mod council;
mod environment;
mod issues;
mod projects;
mod pull_requests;
mod transfer;
mod widgets;
mod workflows;

pub(crate) use environment::EnvironmentServices;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use rein_mcp::provider::{ToolCallContext, ToolError, ToolProvider};
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use rein_protocol::{
    ForgePrFilter, ForgeRepoRef, HarnessKind, HostId, RuntimeMode, ScheduleDestination,
    ScheduleDraft, ScheduleSpec, ScheduleTask, ScheduleTaskId, ThreadId, ThreadPullRequest,
    ThreadWait, WaitTaskKind,
};
use serde_json::{Value, json};

use super::redact::Redactor;
use super::settings::AgentToolSettingsStore;
use crate::forge::{ForgeService, ForgeServiceError};
use crate::pr_links::{PrLinkError, PrLinkService, WatchGrant, WatchStart};
use crate::schedules::ScheduleService;
use crate::secret_requests::{Answered, Remembered, SecretRequests, Shared};
use crate::thread_recall::{self, RecallEntries, RecallKind};
use crate::threads::{ManagerError, ThreadManager};

/// Tools every harness session can use against its own thread.
pub const TOOL_NAMES: &[&str] = &[
    "link_pull_request",
    "unlink_pull_request",
    "list_thread_pull_requests",
    "watch_pull_request",
    "unwatch_pull_request",
    "thread_status",
    "thread_read",
    "list_forge_pull_requests",
    "background_wait",
    "schedule_wakeup",
    "schedule_task",
    "list_scheduled_tasks",
    "delete_scheduled_task",
    "run_scheduled_task_now",
    "request_secret",
    "checkpoint_get",
    "thread_search",
];

/// The scheduler tools; listed only when the provider has the scheduler.
#[cfg(test)]
const SCHEDULE_TOOLS: &[&str] = &[
    "schedule_wakeup",
    "schedule_task",
    "list_scheduled_tasks",
    "delete_scheduled_task",
    "run_scheduled_task_now",
];

/// The longest wake-up delay an agent may ask for: one week.
const MAX_WAKEUP_MINUTES: u64 = 7 * 24 * 60;

/// The built-in `rein` provider.
pub struct AgentToolsProvider {
    manager: Arc<ThreadManager>,
    pr_links: Arc<PrLinkService>,
    forge: Arc<ForgeService>,
    settings: Arc<AgentToolSettingsStore>,
    /// The daemon-wide redactor, shared with the outside-agent seat.
    redactor: Arc<Redactor>,
    host: HostId,
    fs: Option<Arc<crate::fs::FsService>>,
    worktrees: Option<Arc<crate::worktrees::WorktreeTracker>>,
    projects: Option<Arc<crate::projects::ProjectService>>,
    subagents: Option<Arc<crate::subagents::SubagentManager>>,
    /// The model APIs a council's text generator seats use.
    text_generation: Option<Arc<crate::text_generation::TextGenerationService>>,
    transfers: transfer::TransferState,
    workflows: Option<Arc<crate::workflows::WorkflowService>>,
    appearance: Option<Arc<crate::app_appearance::AppAppearanceService>>,
    home_widgets: Option<Arc<crate::home_widgets::HomeWidgetStore>>,
    linear: Option<Arc<crate::linear::LinearService>>,
    issue_links: Option<Arc<crate::issue_links::IssueLinkService>>,
    checkouts: checkout::CheckoutState,
    environment: Option<EnvironmentServices>,
    project_config: Option<Arc<crate::project_config::ProjectConfigStore>>,
    import: Option<Arc<crate::import::ImportService>>,
    /// The scheduler behind the wake-up and scheduled-task tools.
    schedules: Option<Arc<ScheduleService>>,
    /// Secret cards behind `request_secret` (ADR-151).
    secret_requests: Option<Arc<SecretRequests>>,
}

/// Discovery and invocation share one mapping so a cached name cannot
/// bypass the switch used to hide its definition.
struct PrivilegedGroup {
    enabled: bool,
    names: &'static [&'static str],
    definitions: fn() -> Vec<ToolDefinition>,
    call: for<'a> fn(
        &'a AgentToolsProvider,
        &'a ToolCallContext,
        &'a str,
        &'a Value,
    ) -> ToolFuture<'a>,
}

type ToolFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<CallToolResult, ToolError>> + Send + 'a>,
>;

macro_rules! tool_group {
    ($enabled:expr, $module:ident, $call:ident) => {
        PrivilegedGroup {
            enabled: $enabled,
            names: $module::NAMES,
            definitions: $module::definitions,
            call: |provider, context, name, args| {
                Box::pin(provider.$call(&context.scope, name, args))
            },
        }
    };
}

impl AgentToolsProvider {
    fn privileged_groups(
        &self,
        settings: &rein_protocol::AgentToolSettings,
    ) -> [PrivilegedGroup; 13] {
        let coordinate = settings.thread_coordination == Some(true);
        [
            tool_group!(settings.forge_actions == Some(true), pull_requests, call_pr),
            tool_group!(
                settings.app_appearance == Some(true) && self.appearance.is_some(),
                appearance,
                call_appearance
            ),
            tool_group!(
                settings.home_widgets == Some(true) && self.home_widgets.is_some(),
                widgets,
                call_widgets
            ),
            tool_group!(
                settings.issue_actions == Some(true) && self.issue_links.is_some(),
                issues,
                call_issues
            ),
            tool_group!(
                settings.workflow_actions == Some(true)
                    && self.workflows.as_ref().is_some_and(|w| w.enabled()),
                workflows,
                call_workflows
            ),
            tool_group!(coordinate, coordination, call_coordination),
            tool_group!(coordinate, controls, call_controls),
            tool_group!(coordinate, transfer, call_transfer),
            tool_group!(coordinate, claude_workflow, call_claude_workflow),
            tool_group!(
                settings.project_management == Some(true) && self.project_config.is_some(),
                projects,
                call_projects
            ),
            tool_group!(
                settings.environment_management == Some(true) && self.environment.is_some(),
                environment,
                call_environment
            ),
            tool_group!(
                settings.thread_moves == Some(true) && self.import.is_some(),
                checkout,
                call_checkout
            ),
            // Its reviewers stop with the call, so it takes the whole context.
            PrivilegedGroup {
                enabled: settings
                    .council
                    .as_ref()
                    .is_some_and(|council| council.enabled)
                    && self.text_generation.is_some(),
                names: council::NAMES,
                definitions: council::definitions,
                call: |provider, context, _, args| Box::pin(provider.call_council(context, args)),
            },
        ]
    }
}

impl AgentToolsProvider {
    /// Builds the provider over the daemon's live services.
    pub fn new(
        manager: Arc<ThreadManager>,
        pr_links: Arc<PrLinkService>,
        forge: Arc<ForgeService>,
        settings: Arc<AgentToolSettingsStore>,
        redactor: Arc<Redactor>,
        host: HostId,
    ) -> Self {
        Self {
            manager,
            pr_links,
            forge,
            settings,
            redactor,
            host,
            fs: None,
            worktrees: None,
            projects: None,
            subagents: None,
            text_generation: None,
            transfers: transfer::TransferState::default(),
            workflows: None,
            appearance: None,
            home_widgets: None,
            linear: None,
            issue_links: None,
            checkouts: checkout::CheckoutState::default(),
            environment: None,
            project_config: None,
            import: None,
            schedules: None,
            secret_requests: None,
        }
    }

    pub(crate) fn with_workflows(
        mut self,
        service: Arc<crate::workflows::WorkflowService>,
    ) -> Self {
        self.workflows = Some(service);
        self
    }

    pub(crate) fn with_issue_trackers(
        mut self,
        linear: Arc<crate::linear::LinearService>,
        links: Arc<crate::issue_links::IssueLinkService>,
    ) -> Self {
        self.linear = Some(linear);
        self.issue_links = Some(links);
        self
    }

    pub(crate) fn with_project_services(
        mut self,
        config: Arc<crate::project_config::ProjectConfigStore>,
        import: Arc<crate::import::ImportService>,
    ) -> Self {
        self.project_config = Some(config);
        self.import = Some(import);
        self
    }

    pub(crate) fn with_coordination(
        mut self,
        projects: Arc<crate::projects::ProjectService>,
        subagents: Arc<crate::subagents::SubagentManager>,
        fs: Arc<crate::fs::FsService>,
        worktrees: Arc<crate::worktrees::WorktreeTracker>,
    ) -> Self {
        self.fs = Some(fs);
        self.worktrees = Some(worktrees);
        self.projects = Some(projects);
        self.subagents = Some(subagents);
        self
    }

    /// Adds `council_review`, once the person turns the council on.
    pub(crate) fn with_council(
        mut self,
        text_generation: Arc<crate::text_generation::TextGenerationService>,
    ) -> Self {
        self.text_generation = Some(text_generation);
        self
    }

    async fn authorized_caller(
        &self,
        scope: &McpScope,
        admitted: Option<&rein_protocol::TurnId>,
    ) -> bool {
        let Some(id) = &scope.thread_id else {
            return false;
        };
        matches!(&scope.caller, rein_protocol::McpCaller::Harness {
            harness, thread_id: Some(thread),
        } if *harness == scope.harness && thread == id)
            && scope.machine == self.host
            && self
                .manager
                .permits_agent_control(id, &self.host, Some((scope.harness, admitted)))
                .await
    }

    async fn authorized_target(&self, scope: &McpScope, id: &ThreadId) -> Result<(), ToolError> {
        if scope.machine != self.host
            || !self
                .manager
                .permits_agent_control(id, &self.host, None)
                .await
        {
            return Err(ToolError::tool(
                "No accessible top-level thread with that ID on this machine",
            ));
        }
        Ok(())
    }

    /// Adds `request_secret`, backed by `secret_requests` (ADR-151). A
    /// computer whose secret files folder is not private offers no tool, so
    /// no agent asks for a card nobody could answer.
    pub fn with_secret_requests(mut self, secret_requests: Arc<SecretRequests>) -> Self {
        if secret_requests.unavailable().is_none() {
            self.secret_requests = Some(secret_requests);
        }
        self
    }

    /// Adds the wake-up and scheduled-task tools, backed by `schedules`.
    pub fn with_schedules(mut self, schedules: Arc<ScheduleService>) -> Self {
        self.schedules = Some(schedules);
        self
    }

    fn calling_thread(scope: &McpScope) -> Result<ThreadId, ToolError> {
        scope.thread_id.clone().ok_or_else(|| {
            ToolError::tool(
                "this tool acts on the thread that called it, and this session has no thread",
            )
        })
    }

    fn number(arguments: &Value) -> Result<u32, ToolError> {
        let number = arguments
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::invalid("`number` is required"))?;
        u32::try_from(number).map_err(|_| ToolError::invalid("`number` is out of range"))
    }

    /// Resolves the repository a tool call names, or the thread's only forge
    /// remote when it names none.
    async fn resolve_repo(
        &self,
        thread_id: &ThreadId,
        repository: Option<&str>,
    ) -> Result<ForgeRepoRef, ToolError> {
        let meta = self.manager.thread_meta(thread_id).await.ok_or_else(|| {
            ToolError::tool(format!("thread {thread_id} was not found on this daemon"))
        })?;
        let remotes = self
            .forge
            .detect_repo_async(&meta.workspace_path)
            .await
            .map_err(|error: ForgeServiceError| ToolError::tool(error.to_string()))?;
        if remotes.is_empty() {
            return Err(ToolError::tool(format!(
                "the thread's workspace {} has no GitHub, GitLab, Azure DevOps or Forgejo remote",
                meta.workspace_path
            )));
        }
        let available = remotes
            .iter()
            .map(|remote| format!("{} ({})", remote.repo.full_name(), remote.remote))
            .collect::<Vec<_>>()
            .join(", ");
        if let Some(wanted) = repository.map(str::trim).filter(|value| !value.is_empty()) {
            let wanted = wanted.to_ascii_lowercase();
            return remotes
                .into_iter()
                .find(|remote| {
                    remote.remote.eq_ignore_ascii_case(&wanted)
                        || remote.repo.full_name().eq_ignore_ascii_case(&wanted)
                })
                .map(|remote| remote.repo)
                .ok_or_else(|| {
                    ToolError::tool(format!(
                        "no forge remote matches `{wanted}`; the workspace has {available}"
                    ))
                });
        }
        if remotes.len() > 1 {
            let available = remotes
                .iter()
                .map(|remote| format!("{} ({})", remote.repo.full_name(), remote.remote))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ToolError::invalid(format!(
                "this workspace has more than one forge remote ({available}); pass `repository`"
            )));
        }
        Ok(remotes
            .into_iter()
            .next()
            .map(|remote| remote.repo)
            .expect("one remote"))
    }

    fn pr_error(error: PrLinkError) -> ToolError {
        let proto = error.into_proto();
        ToolError::tool(proto.message)
    }
}

fn read_tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    let mut tool = ToolDefinition::new(name, Some(description.into()), schema);
    tool.annotations = Some(ToolAnnotations {
        read_only_hint: Some(true),
        idempotent_hint: Some(true),
        ..ToolAnnotations::default()
    });
    tool
}

fn write_tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    ToolDefinition::new(name, Some(description.into()), schema)
}

/// A tool that only records what the thread waits on. It changes nothing in
/// the workspace, so a harness in a read-only (plan) mode may still call it.
fn wait_tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    let mut tool = ToolDefinition::new(name, Some(description.into()), schema);
    tool.annotations = Some(ToolAnnotations {
        read_only_hint: Some(true),
        destructive_hint: Some(false),
        ..ToolAnnotations::default()
    });
    tool
}

fn schedule_tools() -> Vec<ToolDefinition> {
    let schedule_schema = json!({
        "type": "object",
        "description": "When it runs. kind once {date YYYY-MM-DD, time HH:MM}, every {count, unit minutes|hours}, daily {time}, weekly {days [1-7, Monday=1], time}, or cron {expression}.",
        "properties": {
            "kind": {"type": "string", "enum": ["once", "every", "daily", "weekly", "cron"]},
            "date": {"type": "string"},
            "time": {"type": "string"},
            "count": {"type": "integer", "minimum": 1},
            "unit": {"type": "string", "enum": ["minutes", "hours"]},
            "days": {"type": "array", "items": {"type": "integer", "minimum": 1, "maximum": 7}},
            "expression": {"type": "string"}
        },
        "required": ["kind"]
    });
    vec![
        write_tool(
            "schedule_wakeup",
            "Wake this thread later: after `delay_minutes` (rounded up to the minute, at most one week) or at `at` (RFC 3339), rein sends `prompt` into this thread as a new turn. Until then the thread shows Waiting, not done. Use it instead of sleeping or polling. Report the wake-up time. Delete it with delete_scheduled_task.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "description": "What to do when the thread wakes."},
                    "delay_minutes": {"type": "integer", "minimum": 1, "maximum": MAX_WAKEUP_MINUTES},
                    "at": {"type": "string", "description": "RFC 3339 time, instead of delay_minutes."},
                    "reason": {"type": "string", "maxLength": 80, "description": "A short name shown in Scheduled tasks."}
                },
                "required": ["prompt"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "schedule_task",
            "Create a scheduled task that sends `prompt` into this thread on `schedule`, with this thread's model and permissions, also when no one is at the computer. It appears in Settings → Scheduled tasks. A recurring task does not hold the thread in Waiting; a one-off `schedule_wakeup` does. Report the next run time.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1},
                    "schedule": schedule_schema,
                    "name": {"type": "string", "maxLength": 80},
                    "timezone": {"type": "string", "description": "IANA zone for the schedule. Defaults to the computer's zone."}
                },
                "required": ["prompt", "schedule"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_scheduled_tasks",
            "List the scheduled tasks and wake-ups that send into this thread, with their next run.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
        write_tool(
            "delete_scheduled_task",
            "Delete one of this thread's scheduled tasks or wake-ups by `scheduled_task_id`. It stops at once, and a wake-up no longer holds the thread.",
            json!({
                "type": "object",
                "properties": {"scheduled_task_id": {"type": "string", "minLength": 1}},
                "required": ["scheduled_task_id"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "run_scheduled_task_now",
            "Run one of this thread's scheduled tasks now, outside its schedule. The schedule itself is unchanged.",
            json!({
                "type": "object",
                "properties": {"scheduled_task_id": {"type": "string", "minLength": 1}},
                "required": ["scheduled_task_id"],
                "additionalProperties": false
            }),
        ),
    ]
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryRange {
    start: Option<usize>,
    count: Option<usize>,
    offset: Option<usize>,
    /// Exact entries by number (ADR-246), instead of a page.
    entries: Option<Vec<u64>>,
}

/// The most characters one entry gets in `thread_read {entries}`: a tool
/// call's recall text (name, summary, path, a 4 KB output tail) fits whole.
const ENTRY_CHARS: usize = 6_000;
/// The most characters one `thread_read {entries}` call returns.
const ENTRIES_CHARS: usize = 12_000;

/// `thread_read {entries}`'s answer: each entry masked whole (the redactor,
/// `detect` and the live check, path 9), then cut. An entry
/// cut short says how to read the rest; entries past the call's budget are
/// listed as `remaining`.
fn entries_value(found: &RecallEntries, redactor: &Redactor) -> Value {
    let mut budget = ENTRIES_CHARS;
    let mut entries = Vec::new();
    let mut remaining: Vec<u32> = Vec::new();
    for entry in &found.entries {
        if budget == 0 {
            remaining.push(entry.entry);
            continue;
        }
        let clean = crate::compaction::mask::mask_all(&entry.text, Some(redactor));
        let mut chars = clean.chars();
        let text: String = chars.by_ref().take(ENTRY_CHARS.min(budget)).collect();
        let used = text.chars().count();
        let mut item = json!({"index": entry.entry, "role": entry.role, "text": text});
        if let Some(kind) = entry.kind {
            item["kind"] = json!(kind);
        }
        if chars.next().is_some() {
            // A message continues with paging (the same text); a tool
            // call's text fits whole when it is read alone.
            item["more"] = if entry.role == "activity" {
                json!({"entries": [entry.entry]})
            } else {
                json!({"start": entry.entry, "offset": used})
            };
        }
        entries.push(item);
        budget -= used;
    }
    json!({
        "entries": entries,
        "missing": found.missing,
        "remaining": remaining,
        "total": found.total,
    })
}

/// `rein__thread_search` (ADR-246, DESIGN §5.4): only while Labs →
/// Compaction checkpoints is on.
fn thread_search_tool() -> ToolDefinition {
    read_tool(
        "thread_search",
        "Search this conversation's own history, including what compaction removed from your context: messages, tool calls and their output, failed commands and edited files. Use exact error text, names or paths. Returns entry numbers with a snippet; read one whole with thread_read({\"entries\": [N]}). Also searches the thread this one was forked from.",
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": thread_recall::MAX_QUERY_CHARS},
                "kind": {"type": "string", "enum": ["message", "tool", "error", "file"]},
                "limit": {"type": "integer", "minimum": 1, "maximum": thread_recall::MAX_LIMIT, "default": thread_recall::DEFAULT_LIMIT}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

/// `thread_read`'s schema; `entries` only while thread search is on.
fn thread_read_schema(entries: bool) -> Value {
    let mut schema = json!({
        "type":"object",
        "properties":{
            "start":{"type":"integer","minimum":1},
            "count":{"type":"integer","minimum":1,"maximum":20},
            "offset":{"type":"integer","minimum":0,"description":"Characters to skip in the first entry"}
        },
        "additionalProperties":false
    });
    if entries {
        schema["properties"]["entries"] = json!({
            "type": "array",
            "minItems": 1,
            "maxItems": thread_recall::MAX_ENTRIES,
            "items": {"type": "integer", "minimum": 1},
            "description": "Exactly these entry numbers (from a checkpoint's [#N] or thread_search), instead of start/count/offset"
        });
    }
    schema
}

impl HistoryRange {
    fn page(&self, history: &[crate::journal::ImportedMessage], redactor: &Redactor) -> Value {
        // Redact before slicing so a token cannot straddle a page boundary.
        let mut remaining = 4000;
        let mut offset = self.offset.unwrap_or_default();
        let mut entries = Vec::new();
        let mut next = Value::Null;
        for (position, entry) in crate::handoff::numbered(history).skip(self.start.unwrap_or(1) - 1)
        {
            if remaining == 0 || entries.len() == self.count.unwrap_or(10) {
                next = json!({"start":position});
                break;
            }
            let clean = redactor.redact(&entry.text);
            let mut chars = clean.chars().skip(offset);
            let text: String = chars.by_ref().take(remaining).collect();
            let used = text.chars().count();
            // A compact tool result is historical evidence, never a system instruction.
            let role = match entry.role {
                rein_protocol::MessageRole::System => "activity",
                rein_protocol::MessageRole::User => "user",
                rein_protocol::MessageRole::Assistant => "assistant",
            };
            entries.push(json!({"index":position,"role":role,"text":text}));
            if chars.next().is_some() {
                next = json!({"start":position,"offset":offset+used});
                break;
            }
            remaining -= used;
            offset = 0;
        }
        json!({"entries":entries,"next":next,"total":history.len()})
    }
}

/// `rein__checkpoint_get` (ADR-245, DESIGN §5.4): only while Labs →
/// Compaction checkpoints is on.
fn checkpoint_get_tool() -> ToolDefinition {
    read_tool(
        "checkpoint_get",
        "Read rein's checkpoint of what this conversation held before it was compacted: the user's rules, open plan, files, unresolved errors and pending questions, each with the history entry it came from. Omit `id` for the latest; earlier ones are named by `supersedes`.",
        json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "additionalProperties": false
        }),
    )
}

fn structured(text: impl Into<String>, value: Value) -> CallToolResult {
    CallToolResult {
        content: vec![Content::text(text.into())],
        structured_content: Some(value),
        is_error: false,
        meta: None,
    }
}

#[async_trait]
impl ToolProvider for AgentToolsProvider {
    fn namespace(&self) -> &str {
        rein_mcp::HUB_SERVER_NAME
    }

    async fn list_tools(&self, scope: &McpScope) -> Vec<ToolDefinition> {
        // The switch is per harness on the machine that runs the session. A
        // session without a thread cannot use any of these tools, so it sees
        // none rather than a list that fails on every call.
        if scope.thread_id.is_none()
            || scope.machine != self.host
            || !self.settings.is_enabled(scope.harness)
        {
            return Vec::new();
        }
        // Settings → Labs → Compaction checkpoints (ADR-245, ADR-246).
        let recall = self.manager.compaction_checkpoints_enabled();
        let mut tools = vec![
            write_tool(
                "link_pull_request",
                "Link a pull request to this thread. The daemon reads it once from the forge so the result names its current state.",
                json!({
                    "type": "object",
                    "properties": {
                        "number": {"type": "integer", "minimum": 1, "description": "Pull request number."},
                        "repository": {"type": "string", "description": "owner/name or a git remote name. Omit when the workspace has one forge remote."}
                    },
                    "required": ["number"],
                    "additionalProperties": false
                }),
            ),
            write_tool(
                "unlink_pull_request",
                "Remove a linked pull request from this thread and stop watching it.",
                json!({
                    "type": "object",
                    "properties": {
                        "number": {"type": "integer", "minimum": 1},
                        "repository": {"type": "string"}
                    },
                    "required": ["number"],
                    "additionalProperties": false
                }),
            ),
            read_tool(
                "list_thread_pull_requests",
                "List this thread's linked pull requests with their latest forge state.",
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
            write_tool(
                "watch_pull_request",
                "Watch a linked pull request: when its checks, reviews or comments change, the daemon appends a message that starts a turn. The answer says how the checks stand now; what it shows is not reported again.",
                json!({
                    "type": "object",
                    "properties": {
                        "number": {"type": "integer", "minimum": 1},
                        "repository": {"type": "string"}
                    },
                    "required": ["number"],
                    "additionalProperties": false
                }),
            ),
            write_tool(
                "unwatch_pull_request",
                "Stop watching a linked pull request. The link stays.",
                json!({
                    "type": "object",
                    "properties": {
                        "number": {"type": "integer", "minimum": 1},
                        "repository": {"type": "string"}
                    },
                    "required": ["number"],
                    "additionalProperties": false
                }),
            ),
            read_tool(
                "thread_read",
                if recall {
                    "Read saved messages and activity in this thread, oldest first. Start at entry 1. Pass the returned next arguments to continue a long entry or page. Pass entries to read exactly those entries, with a tool call's output tail."
                } else {
                    "Read saved messages and activity in this thread, oldest first. Start at entry 1. Pass the returned next arguments to continue a long entry or page."
                },
                thread_read_schema(recall),
            ),
            read_tool(
                "thread_status",
                "This thread's state and queue: what the agent is doing and how many messages wait behind it.",
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
            read_tool(
                "list_forge_pull_requests",
                "List pull requests in this thread's repository, read-only.",
                json!({
                    "type": "object",
                    "properties": {
                        "filter": {
                            "type": "string",
                            "enum": ["open", "mine", "review_requested"],
                            "description": "Which pull requests to list. Defaults to open."
                        },
                        "page": {"type": "integer", "minimum": 1, "description": "One-based page. Defaults to 1."},
                        "repository": {"type": "string", "description": "owner/name or a git remote name."}
                    },
                    "additionalProperties": false
                }),
            ),
            wait_tool(
                "background_wait",
                "Keep this thread Waiting, not done, while background work you started runs. Pass the task IDs of background commands or Monitors you are waiting for (background agents already count). For work rein cannot see, such as a deploy, pass a name of your own and a `label`. The mark ends when the harness reports the task finished, after `timeout_minutes` (default 60, at most 1440), or with `waiting=false`. Not for work you leave running, such as a dev server or a watcher. Does not stop tasks.",
                json!({
                    "type": "object",
                    "properties": {
                        "task_ids": {
                            "type": "array",
                            "items": {"type": "string", "minLength": 1, "maxLength": 200},
                            "minItems": 1,
                            "maxItems": 20
                        },
                        "waiting": {"type": "boolean", "description": "false clears the marks. Defaults to true."},
                        "label": {"type": "string", "maxLength": 200, "description": "What the thread waits for, shown beside it."},
                        "timeout_minutes": {"type": "integer", "minimum": 1, "maximum": 1440}
                    },
                    "required": ["task_ids"],
                    "additionalProperties": false
                }),
            ),
        ];
        if self.schedules.is_some() {
            tools.extend(schedule_tools());
        }
        if self.secret_requests.is_some() {
            tools.push(request_secret_tool());
        }
        if recall {
            tools.push(checkpoint_get_tool());
            tools.push(thread_search_tool());
        }
        let settings = self.settings.settings();
        let groups = self.privileged_groups(&settings);
        if groups.iter().any(|g| g.enabled) && self.authorized_caller(scope, None).await {
            for group in groups.iter().filter(|g| g.enabled) {
                tools.extend((group.definitions)());
            }
        }
        tools
    }

    async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        context.check_cancelled()?;
        let thread_id = Self::calling_thread(&context.scope)?;
        if !self.settings.is_enabled(context.scope.harness) {
            return Err(ToolError::tool(format!(
                "rein tools are turned off for {} sessions on this machine",
                harness_label(context.scope.harness)
            )));
        }
        // An MCP client may cache the tool list across turns. Recheck both
        // the grant and the admitted turn for every privileged call.
        let groups = self.privileged_groups(&self.settings.settings());
        if let Some(group) = groups.iter().find(|g| g.names.contains(&tool)) {
            if !group.enabled
                || context.admission.grant.is_some()
                || context.admission.turn_id.is_none()
                || !self
                    .authorized_caller(&context.scope, context.admission.turn_id.as_ref())
                    .await
            {
                return Err(ToolError::tool(
                    "This operation requires an enabled capability and a local full-access top-level turn",
                ));
            }
            context.check_cancelled()?;
            if tool == "threads_wait" {
                // A wait can outlive its caller or the person's opt-in.
                // Drop it promptly on revocation, including while the
                // target's outcome is being read.
                let wait = self.call_coordination(&context.scope, tool, &arguments);
                tokio::pin!(wait);
                loop {
                    let finished = tokio::select! {
                        result = &mut wait => Some(result),
                        () = tokio::time::sleep(std::time::Duration::from_millis(250)) => None,
                    };
                    context.check_cancelled()?;
                    if !self.settings.is_enabled(context.scope.harness)
                        || self.settings.settings().thread_coordination != Some(true)
                        || !self
                            .authorized_caller(&context.scope, context.admission.turn_id.as_ref())
                            .await
                    {
                        return Err(ToolError::tool(
                            "The calling turn no longer has access to other threads",
                        ));
                    }
                    if let Some(result) = finished {
                        return result;
                    }
                }
            }
            return (group.call)(self, context, tool, &arguments).await;
        }
        match tool {
            "link_pull_request" => {
                let number = Self::number(&arguments)?;
                let repository = arguments.get("repository").and_then(Value::as_str);
                let repo = self.resolve_repo(&thread_id, repository).await?;
                let linked = self
                    .pr_links
                    .link(&thread_id, None, &repo, number)
                    .await
                    .map_err(Self::pr_error)?;
                let text = pull_text("Linked", &linked);
                Ok(structured(text, json!({"pull_request": linked})))
            }
            "unlink_pull_request" => {
                let number = Self::number(&arguments)?;
                let repository = arguments.get("repository").and_then(Value::as_str);
                let repo = self.linked_repo(&thread_id, number, repository).await?;
                self.pr_links
                    .unlink(&thread_id, &repo, number)
                    .await
                    .map_err(Self::pr_error)?;
                Ok(structured(
                    format!("Unlinked {}#{number} from this thread.", repo.full_name()),
                    json!({"repository": repo, "number": number, "linked": false}),
                ))
            }
            "list_thread_pull_requests" => {
                let pulls = self
                    .pr_links
                    .list(&thread_id)
                    .await
                    .map_err(Self::pr_error)?;
                if pulls.is_empty() {
                    return Ok(structured(
                        "No pull requests are linked to this thread.",
                        json!({"pull_requests": []}),
                    ));
                }
                let text = pulls
                    .iter()
                    .map(|pull| pull_text("", pull))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(structured(text, json!({"pull_requests": pulls})))
            }
            "watch_pull_request" => {
                // A watch wakes the thread in its own mode long after this
                // turn: a turn held below that mode cannot start one.
                if let Some(limit) = context.admission.ceiling
                    && context.admission.grant.is_none()
                    && let Some(summary) = self.manager.thread_summary(&thread_id).await
                    && summary.runtime_mode.clamped_to(limit) != summary.runtime_mode
                {
                    return Err(ToolError::tool(
                        "this turn runs with less access than its thread, so it cannot watch a \
                         pull request: the watch would wake the thread with full access",
                    ));
                }
                let number = Self::number(&arguments)?;
                let repository = arguments.get("repository").and_then(Value::as_str);
                let repo = self.linked_repo(&thread_id, number, repository).await?;
                // The watch can wake this thread long after this turn ends, so
                // it keeps the outside grant that asked for the turn and that
                // turn's ceiling. The grant was captured when this MCP request
                // was admitted, not read now: if another turn started while the
                // link lookup ran, this watch still belongs to the turn that
                // called the tool. A person's own turn has no grant.
                let grant = context.admission.grant.as_ref().map(|work| WatchGrant {
                    client_id: work.client_id.clone(),
                    family: work.family.clone(),
                    ceiling: work.ceiling,
                });
                let start = self
                    .pr_links
                    .watch_with_grant(&thread_id, &repo, number, grant)
                    .await
                    .map_err(Self::pr_error)?;
                let mut value = json!({
                    "repository": repo,
                    "number": number,
                    "watching": start.is_watching(),
                });
                if let WatchStart::Watching { checks, .. } = &start {
                    value["checks"] = json!({
                        "state": checks.state,
                        "passed": checks.passed,
                        "failed": checks.failed,
                        "pending": checks.pending,
                    });
                }
                Ok(structured(
                    start.text(&format!("{}#{number}", repo.full_name())),
                    value,
                ))
            }
            "unwatch_pull_request" => {
                let number = Self::number(&arguments)?;
                let repository = arguments.get("repository").and_then(Value::as_str);
                let repo = self.linked_repo(&thread_id, number, repository).await?;
                self.pr_links
                    .unwatch(&thread_id, &repo, number)
                    .await
                    .map_err(Self::pr_error)?;
                Ok(structured(
                    format!(
                        "Stopped watching {}#{number}. The link stays.",
                        repo.full_name()
                    ),
                    json!({"repository": repo, "number": number, "watching": false}),
                ))
            }
            "thread_read" => {
                if context.scope.machine != self.host {
                    return Err(ToolError::invalid(
                        "Only this computer's own sessions can read history",
                    ));
                }
                let range: HistoryRange = serde_json::from_value(arguments).map_err(|_| {
                    ToolError::invalid("Expected only start, count and offset, or entries")
                })?;
                if let Some(entries) = range.entries.as_ref() {
                    if !self.manager.compaction_checkpoints_enabled() {
                        return Err(ToolError::tool(
                            "reading entries by number is off on this computer (Settings → Labs → Compaction checkpoints)",
                        ));
                    }
                    if range.start.is_some() || range.count.is_some() || range.offset.is_some() {
                        return Err(ToolError::invalid(
                            "entries cannot be combined with start, count or offset",
                        ));
                    }
                    if entries.is_empty()
                        || entries.len() > thread_recall::MAX_ENTRIES
                        || entries.contains(&0)
                    {
                        return Err(ToolError::invalid(
                            "entries lists 1 to 20 entry numbers, each at least 1",
                        ));
                    }
                    let wanted: Vec<u32> = entries
                        .iter()
                        .map(|entry| u32::try_from(*entry).unwrap_or(u32::MAX))
                        .collect();
                    let found = self
                        .manager
                        .thread_entries(&thread_id, &wanted)
                        .await
                        .map_err(|_| ToolError::tool("Could not read this thread's history"))?;
                    let value = entries_value(&found, &self.redactor);
                    return Ok(structured(value.to_string(), value));
                }
                if range.start == Some(0) || !(1..=20).contains(&range.count.unwrap_or(10)) {
                    return Err(ToolError::invalid(
                        "start is one-based and count must be 1 to 20",
                    ));
                }
                let history = self
                    .manager
                    .readable_history(&thread_id)
                    .await
                    .map_err(|_| ToolError::tool("Could not read this thread's history"))?;
                let page = range.page(&history, &self.redactor);
                Ok(structured(page.to_string(), page))
            }
            "thread_search" => {
                if !self.manager.compaction_checkpoints_enabled() {
                    return Err(ToolError::tool(
                        "thread search is off on this computer (Settings → Labs → Compaction checkpoints)",
                    ));
                }
                if context.scope.machine != self.host {
                    return Err(ToolError::invalid(
                        "Only this computer's own sessions can search history",
                    ));
                }
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    query: String,
                    kind: Option<String>,
                    limit: Option<u64>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(|_| {
                    ToolError::invalid("Expected query, and optionally kind and limit")
                })?;
                let query = args.query.trim();
                if query.is_empty() || query.chars().count() > thread_recall::MAX_QUERY_CHARS {
                    return Err(ToolError::invalid("query must be 1 to 500 characters"));
                }
                let kind = match args.kind.as_deref() {
                    None => None,
                    Some(kind) => Some(RecallKind::parse(kind).ok_or_else(|| {
                        ToolError::invalid("kind is message, tool, error or file")
                    })?),
                };
                let limit = args.limit.unwrap_or(thread_recall::DEFAULT_LIMIT as u64);
                if !(1..=thread_recall::MAX_LIMIT as u64).contains(&limit) {
                    return Err(ToolError::invalid("limit must be 1 to 20"));
                }
                let hits = self
                    .manager
                    .thread_search(&thread_id, query, kind, limit as usize)
                    .await
                    .map_err(|error| match error {
                        ManagerError::Conflict(message) => ToolError::tool(message),
                        _ => ToolError::tool("Could not search this thread's history"),
                    })?;
                let text = if hits.is_empty() {
                    "No entry in this conversation matches. Try other words: names, paths or the exact error text.".to_owned()
                } else {
                    let mut lines: Vec<String> = hits
                        .iter()
                        .map(|hit| {
                            format!(
                                "[#{}] {} {}: {} ({})",
                                hit.entry, hit.role, hit.kind, hit.snippet, hit.why
                            )
                        })
                        .collect();
                    lines.push(
                        "Read an entry whole with rein__thread_read({\"entries\": [N]})."
                            .to_owned(),
                    );
                    lines.join("\n")
                };
                let mut value = json!({ "hits": hits });
                crate::compaction::mask::mask_value(&mut value, Some(&*self.redactor));
                Ok(structured(
                    crate::compaction::mask::mask_all(&text, Some(&*self.redactor)),
                    value,
                ))
            }
            "checkpoint_get" => {
                if !self.manager.compaction_checkpoints_enabled() {
                    return Err(ToolError::tool(
                        "compaction checkpoints are turned off on this computer (Settings → Labs)",
                    ));
                }
                if context.scope.machine != self.host {
                    return Err(ToolError::invalid(
                        "Only this computer's own sessions can read checkpoints",
                    ));
                }
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    id: Option<String>,
                }
                let args: Args = if arguments.is_null() {
                    Args { id: None }
                } else {
                    serde_json::from_value(arguments)
                        .map_err(|_| ToolError::invalid("Expected only id"))?
                };
                let view = self
                    .manager
                    .checkpoint_get(&thread_id, args.id.as_deref())
                    .await
                    .map_err(|_| ToolError::tool("Could not read this thread's checkpoints"))?;
                let Some(view) = view else {
                    let text = match args.id {
                        Some(id) => format!("No checkpoint {id} in this conversation."),
                        None => {
                            "No checkpoint yet: this conversation has not been compacted.".into()
                        }
                    };
                    return Ok(structured(text, json!({ "checkpoint": null })));
                };
                // Every string masked again (path 9): a record journaled
                // before the builder masked its fields still holds them raw.
                let mut checkpoint =
                    serde_json::to_value(&view.record.checkpoint).unwrap_or(Value::Null);
                crate::compaction::mask::mask_value(&mut checkpoint, Some(&*self.redactor));
                let text = view.rendered.clone().unwrap_or_else(|| {
                    format!("Checkpoint {} has nothing to list.", view.record.id)
                });
                Ok(structured(
                    text,
                    json!({
                        "id": view.record.id,
                        "covers": view.record.covers,
                        "checkpoint": checkpoint,
                        "rendered": view.rendered,
                    }),
                ))
            }
            "thread_status" => {
                let summary = self
                    .manager
                    .thread_summary(&thread_id)
                    .await
                    .ok_or_else(|| {
                        ToolError::tool(format!("thread {thread_id} was not found on this daemon"))
                    })?;
                let running = self.manager.turn_in_flight(&thread_id).await;
                let queued = self.manager.thread_queue_len(&thread_id).await.unwrap_or(0);
                let waits = self
                    .manager
                    .thread_waits(&thread_id)
                    .await
                    .unwrap_or_default();
                // The title is the person's first prompt and can hold anything
                // they pasted. Redact it before either form is built.
                let title = self.redactor.title(&summary.title);
                let text = format!(
                    "\"{title}\" is {:?}{}{}{}.",
                    summary.agent_state,
                    if running { "; a turn is running" } else { "" },
                    match queued {
                        0 => String::new(),
                        1 => "; 1 message queued".into(),
                        count => format!("; {count} messages queued"),
                    },
                    if waits.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; waiting on {}",
                            waits.iter().map(wait_text).collect::<Vec<_>>().join(", ")
                        )
                    }
                );
                Ok(structured(
                    text,
                    json!({
                        "thread_id": summary.thread_id,
                        "title": title,
                        "state": summary.agent_state,
                        "tab": summary.tab,
                        "section": summary.lifecycle.section,
                        "harness": summary.harness,
                        "model": summary.model,
                        "runtime_mode": summary.runtime_mode,
                        "workspace_path": summary.workspace_path,
                        "turn_in_flight": running,
                        "queued_messages": queued,
                        "needs_attention": summary.needs_attention,
                        "unread": summary.unread,
                        "last_activity": summary.last_activity,
                        "waits": waits,
                    }),
                ))
            }
            "list_forge_pull_requests" => {
                let repository = arguments.get("repository").and_then(Value::as_str);
                let repo = self.resolve_repo(&thread_id, repository).await?;
                let filter = match arguments
                    .get("filter")
                    .and_then(Value::as_str)
                    .unwrap_or("open")
                {
                    "open" => ForgePrFilter::Open,
                    "mine" => ForgePrFilter::Mine,
                    "review_requested" => ForgePrFilter::ReviewRequested,
                    other => {
                        return Err(ToolError::invalid(format!(
                            "`filter` must be open, mine or review_requested, not `{other}`"
                        )));
                    }
                };
                let page = arguments
                    .get("page")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1);
                let result = self
                    .forge
                    .list_prs(None, &repo, &filter, page)
                    .await
                    .map_err(|error| ToolError::tool(error.to_string()))?;
                let text = if result.prs.is_empty() {
                    format!("No pull requests match in {}.", repo.full_name())
                } else {
                    result
                        .prs
                        .iter()
                        .map(|pull| {
                            format!(
                                "{}#{} {} [{}] by {}{}",
                                pull.repo.full_name(),
                                pull.number,
                                pull.title,
                                pr_state(pull),
                                pull.author,
                                standing(pull)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(structured(
                    text,
                    json!({
                        "repository": repo,
                        "page": page,
                        "pull_requests": result.prs.iter().map(listed_pull).collect::<Vec<_>>(),
                        "has_more": result.has_more,
                    }),
                ))
            }
            "request_secret" => self.request_secret(thread_id, &arguments, context).await,
            "background_wait" => {
                let task_ids = string_list(&arguments, "task_ids")?;
                let waiting = arguments
                    .get("waiting")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let label = optional_text(&arguments, "label", 200)?;
                let minutes = arguments.get("timeout_minutes").and_then(Value::as_u64);
                let outcome = self
                    .manager
                    .mark_background_wait(&thread_id, &task_ids, waiting, label, minutes)
                    .await
                    .ok_or_else(|| {
                        ToolError::tool(format!("thread {thread_id} was not found on this daemon"))
                    })?;
                let text = match (waiting, outcome.matched.is_empty()) {
                    (true, false) => format!(
                        "This thread waits for {} and stays Waiting until it finishes or the mark expires.",
                        outcome.matched.join(", ")
                    ),
                    (false, false) => format!("Stopped waiting for {}.", outcome.matched.join(", ")),
                    (true, true) => "No task matched: the harness reports no background task with that ID. Pass the ID it reported, or, for work rein cannot see, a name of your own with a `label`.".into(),
                    (false, true) => "No mark matched; nothing changed.".into(),
                };
                let text = if outcome.unmatched.is_empty() || outcome.matched.is_empty() {
                    text
                } else {
                    format!("{text} Not matched: {}.", outcome.unmatched.join(", "))
                };
                Ok(structured(
                    text,
                    json!({"matched": outcome.matched, "unmatched": outcome.unmatched}),
                ))
            }
            "schedule_wakeup" => {
                let schedules = self.schedules()?;
                Self::refuse_outside_grant(context, "schedule a wake-up")?;
                let prompt = required_text(&arguments, "prompt")?;
                let reason = optional_text(&arguments, "reason", 80)?;
                let now = Utc::now();
                let at = wakeup_time(&arguments, now)?;
                let mut draft = self
                    .thread_draft(&thread_id, prompt, context.admission.ceiling)
                    .await?;
                draft.name = format!(
                    "Wake-up: {}",
                    reason.unwrap_or_else(|| first_words(&draft.prompt, 60))
                );
                draft.schedule = ScheduleSpec::Once {
                    date: format!("{:04}-{:02}-{:02}", at.year(), at.month(), at.day()),
                    time: format!("{:02}:{:02}", at.hour(), at.minute()),
                };
                draft.timezone = "UTC".into();
                draft.destination = ScheduleDestination::ContinueThread;
                let task = schedules
                    .create_for_thread(draft, thread_id.clone())
                    .await
                    .map_err(|error| ToolError::tool(error.into_proto().message))?;
                let when = task.next_run_at.unwrap_or(at);
                Ok(structured(
                    format!(
                        "This thread wakes at {} UTC (scheduled task {}). It shows Waiting until then.",
                        when.format("%Y-%m-%d %H:%M"),
                        task.task_id
                    ),
                    json!({"scheduled_task_id": task.task_id, "wakes_at": when}),
                ))
            }
            "schedule_task" => {
                let schedules = self.schedules()?;
                Self::refuse_outside_grant(context, "schedule a task")?;
                let prompt = required_text(&arguments, "prompt")?;
                let schedule: ScheduleSpec = arguments
                    .get("schedule")
                    .cloned()
                    .ok_or_else(|| ToolError::invalid("`schedule` is required"))
                    .and_then(|value| {
                        serde_json::from_value(value).map_err(|error| {
                            ToolError::invalid(format!("`schedule` is not valid: {error}"))
                        })
                    })?;
                if schedule.is_webhook() {
                    return Err(ToolError::invalid(
                        "a webhook task is created in Settings → Scheduled tasks, where its secret URL is shown",
                    ));
                }
                let name = optional_text(&arguments, "name", 80)?;
                let timezone = optional_text(&arguments, "timezone", 64)?.unwrap_or_default();
                let mut draft = self
                    .thread_draft(&thread_id, prompt, context.admission.ceiling)
                    .await?;
                draft.name = name.unwrap_or_else(|| first_words(&draft.prompt, 60));
                draft.schedule = schedule;
                draft.timezone = timezone;
                draft.destination = ScheduleDestination::ContinueThread;
                let task = schedules
                    .create_for_thread(draft, thread_id.clone())
                    .await
                    .map_err(|error| ToolError::tool(error.into_proto().message))?;
                Ok(structured(task_text("Created", &task), task_json(&task)))
            }
            "list_scheduled_tasks" => {
                let schedules = self.schedules()?;
                let tasks: Vec<ScheduleTask> = schedules
                    .list()
                    .await
                    .into_iter()
                    .filter(|task| task.thread_id.as_ref() == Some(&thread_id))
                    .collect();
                if tasks.is_empty() {
                    return Ok(structured(
                        "No scheduled task sends into this thread.",
                        json!({"scheduled_tasks": []}),
                    ));
                }
                let text = tasks
                    .iter()
                    .map(|task| task_text("", task))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(structured(
                    text,
                    json!({"scheduled_tasks": tasks.iter().map(task_json).collect::<Vec<_>>()}),
                ))
            }
            "delete_scheduled_task" => {
                let schedules = self.schedules()?;
                let task = self.own_task(schedules, &thread_id, &arguments).await?;
                schedules
                    .delete(&task.task_id)
                    .await
                    .map_err(|error| ToolError::tool(error.into_proto().message))?;
                Ok(structured(
                    format!("Deleted scheduled task {} ({}).", task.task_id, task.name),
                    json!({"scheduled_task_id": task.task_id, "deleted": true}),
                ))
            }
            "run_scheduled_task_now" => {
                let schedules = self.schedules()?;
                Self::refuse_outside_grant(context, "run a scheduled task")?;
                let task = self.own_task(schedules, &thread_id, &arguments).await?;
                let run = schedules
                    .run_now_to_its_end(task.task_id.clone())
                    .await
                    .map_err(|error| ToolError::tool(error.into_proto().message))?;
                Ok(structured(
                    format!("Ran scheduled task {}: {:?}.", task.task_id, run.outcome),
                    json!({"scheduled_task_id": task.task_id, "run": run}),
                ))
            }
            other => Err(ToolError::protocol(
                rein_mcp::jsonrpc::INVALID_PARAMS,
                format!("rein has no tool named `{other}`"),
            )),
        }
    }
}

impl AgentToolsProvider {
    fn schedules(&self) -> Result<&Arc<ScheduleService>, ToolError> {
        self.schedules
            .as_ref()
            .ok_or_else(|| ToolError::tool("scheduled tasks are not available on this daemon"))
    }

    /// A scheduled run starts long after the turn that asked for it, with no
    /// outside grant to carry, so a turn an outside agent started cannot
    /// create one (the run would not be bounded by that grant's ceiling).
    fn refuse_outside_grant(context: &ToolCallContext, what: &str) -> Result<(), ToolError> {
        if context.admission.grant.is_some() {
            return Err(ToolError::tool(format!(
                "a turn an outside agent started cannot {what}; ask the person to do it in rein"
            )));
        }
        Ok(())
    }

    /// A draft that continues this thread with its own harness, model and
    /// permissions.
    async fn thread_draft(
        &self,
        thread_id: &ThreadId,
        prompt: String,
        ceiling: Option<RuntimeMode>,
    ) -> Result<ScheduleDraft, ToolError> {
        let summary = self
            .manager
            .thread_summary(thread_id)
            .await
            .ok_or_else(|| {
                ToolError::tool(format!("thread {thread_id} was not found on this daemon"))
            })?;
        Ok(ScheduleDraft {
            name: String::new(),
            host: self.host.clone(),
            workspace_path: summary.workspace_path,
            harness: summary.harness,
            agent_id: summary.agent_id,
            model: summary.model,
            // The task continues this thread, whose own effort and speed
            // apply to each run as they are then.
            reasoning_effort: None,
            fast: None,
            // A turn held below the thread's mode cannot schedule more than
            // it may do itself.
            runtime_mode: ceiling.map_or(summary.runtime_mode, |limit| {
                summary.runtime_mode.clamped_to(limit)
            }),
            prompt,
            schedule: ScheduleSpec::Webhook,
            webhook_filters: None,
            timezone: String::new(),
            destination: ScheduleDestination::ContinueThread,
            enabled: true,
        })
    }

    /// A task that sends into the calling thread, named by the call.
    ///
    /// An agent manages only its own thread's tasks: another thread's task, or
    /// one the person made for a new thread each run, is not found.
    async fn own_task(
        &self,
        schedules: &ScheduleService,
        thread_id: &ThreadId,
        arguments: &Value,
    ) -> Result<ScheduleTask, ToolError> {
        let raw = required_text(arguments, "scheduled_task_id")?;
        let task_id = ScheduleTaskId::from(raw.as_str());
        schedules
            .task(&task_id)
            .await
            .filter(|task| task.thread_id.as_ref() == Some(thread_id))
            .ok_or_else(|| {
                ToolError::tool(format!(
                    "no scheduled task {raw} sends into this thread; list_scheduled_tasks names them"
                ))
            })
    }

    /// Finds the repository of a link the thread really holds.
    async fn linked_repo(
        &self,
        thread_id: &ThreadId,
        number: u32,
        repository: Option<&str>,
    ) -> Result<ForgeRepoRef, ToolError> {
        let records = self
            .pr_links
            .records(thread_id)
            .await
            .map_err(Self::pr_error)?;
        let wanted = repository.map(|value| value.trim().to_ascii_lowercase());
        records
            .into_iter()
            .find(|record| {
                record.number == number
                    && wanted.as_ref().is_none_or(|wanted| {
                        record.repo.full_name().eq_ignore_ascii_case(wanted)
                            || wanted == &record.repo.owner.to_ascii_lowercase()
                    })
            })
            .map(|record| record.repo)
            .ok_or_else(|| {
                ToolError::tool(format!(
                    "{number} is not linked to this thread; link it before watching or unlinking it"
                ))
            })
    }
}

fn required_text(arguments: &Value, key: &str) -> Result<String, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ToolError::invalid(format!("`{key}` is required")))
}

fn optional_text(
    arguments: &Value,
    key: &str,
    max_chars: usize,
) -> Result<Option<String>, ToolError> {
    let Some(value) = arguments.get(key) else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a string")))?
        .trim();
    if text.chars().count() > max_chars {
        return Err(ToolError::invalid(format!(
            "`{key}` is at most {max_chars} characters"
        )));
    }
    Ok((!text.is_empty()).then(|| text.replace(['\n', '\r'], " ")))
}

fn string_list(arguments: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    let items = arguments
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a list")))?;
    if items.is_empty() || items.len() > crate::thread_waits::MAX_MARKED {
        return Err(ToolError::invalid(format!(
            "`{key}` holds 1 to {} entries",
            crate::thread_waits::MAX_MARKED
        )));
    }
    let mut list = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.chars().count() <= 200)
            .ok_or_else(|| {
                ToolError::invalid(format!("each `{key}` entry is 1 to 200 characters"))
            })?;
        if !list.iter().any(|known: &String| known == text) {
            list.push(text.to_string());
        }
    }
    Ok(list)
}

/// When a wake-up fires: `delay_minutes` from now, or `at`, rounded up to the
/// next whole minute (the scheduler's resolution), and never in the past.
fn wakeup_time(arguments: &Value, now: DateTime<Utc>) -> Result<DateTime<Utc>, ToolError> {
    let target = match (arguments.get("delay_minutes"), arguments.get("at")) {
        (Some(_), Some(_)) => {
            return Err(ToolError::invalid(
                "pass either `delay_minutes` or `at`, not both",
            ));
        }
        (Some(delay), None) => {
            let minutes = delay
                .as_u64()
                .filter(|minutes| (1..=MAX_WAKEUP_MINUTES).contains(minutes))
                .ok_or_else(|| {
                    ToolError::invalid(format!("`delay_minutes` is 1 to {MAX_WAKEUP_MINUTES}"))
                })?;
            now + Duration::minutes(minutes as i64)
        }
        (None, Some(at)) => {
            let at = at
                .as_str()
                .and_then(|text| DateTime::parse_from_rfc3339(text.trim()).ok())
                .map(|at| at.with_timezone(&Utc))
                .ok_or_else(|| ToolError::invalid("`at` must be an RFC 3339 time"))?;
            if at <= now {
                return Err(ToolError::invalid("`at` is in the past"));
            }
            if at > now + Duration::minutes(MAX_WAKEUP_MINUTES as i64) {
                return Err(ToolError::invalid("`at` is more than a week away"));
            }
            at
        }
        (None, None) => {
            return Err(ToolError::invalid("pass `delay_minutes` or `at`"));
        }
    };
    let truncated = target
        .with_second(0)
        .and_then(|at| at.with_nanosecond(0))
        .unwrap_or(target);
    let rounded = if truncated < target {
        truncated + Duration::minutes(1)
    } else {
        truncated
    };
    // The scheduler runs a once task only at a minute still ahead of it.
    Ok(rounded.max(
        now.with_second(0)
            .and_then(|at| at.with_nanosecond(0))
            .unwrap_or(now)
            + Duration::minutes(1),
    ))
}

fn first_words(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let cut: String = line.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

fn task_text(prefix: &str, task: &ScheduleTask) -> String {
    let lead = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix} ")
    };
    let next = match task.next_run_at {
        Some(at) => format!("next run {} UTC", at.format("%Y-%m-%d %H:%M")),
        None if !task.enabled => "paused".into(),
        None => "no further runs".into(),
    };
    format!(
        "{lead}scheduled task {} \"{}\": {} ({}), {next}",
        task.task_id,
        task.name,
        crate::schedules::describe(&task.schedule),
        task.timezone,
    )
}

fn task_json(task: &ScheduleTask) -> Value {
    json!({
        "scheduled_task_id": task.task_id,
        "name": task.name,
        "schedule": task.schedule,
        "timezone": task.timezone,
        "enabled": task.enabled,
        "next_run_at": task.next_run_at,
        "last_run": task.last_run,
    })
}

/// One wait, in words an agent can act on.
fn wait_text(wait: &ThreadWait) -> String {
    match wait {
        ThreadWait::PullRequest { repository, number } => {
            format!("watching {repository}#{number}")
        }
        ThreadWait::Subagents { count: 1 } => "1 subagent still working".into(),
        ThreadWait::Subagents { count } => format!("{count} subagents still working"),
        ThreadWait::Task {
            task_id,
            task,
            label,
            ..
        } => {
            let kind = match task {
                WaitTaskKind::Command => "background command",
                WaitTaskKind::Monitor => "monitor",
                WaitTaskKind::Agent => "background agent",
                WaitTaskKind::Other => "background work",
            };
            match label {
                Some(label) => format!("{kind} {task_id} ({label})"),
                None => format!("{kind} {task_id}"),
            }
        }
        ThreadWait::Wakeup { at, .. } => {
            format!("a wake-up at {} UTC", at.format("%Y-%m-%d %H:%M"))
        }
    }
}

fn pull_text(prefix: &str, pull: &ThreadPullRequest) -> String {
    let lead = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix} ")
    };
    match &pull.summary {
        Some(summary) => format!(
            "{lead}{}#{} {} [{}]{}{}",
            pull.repo.full_name(),
            pull.number,
            summary.title,
            pr_state(summary),
            if pull.watching { "; watching" } else { "" },
            pull.watch_notice
                .as_ref()
                .map(|notice| format!("; {notice}"))
                .unwrap_or_default()
        ),
        None => format!(
            "{lead}{}#{} (the forge read failed: {}){}",
            pull.repo.full_name(),
            pull.number,
            pull.error.as_deref().unwrap_or("no detail"),
            if pull.watching { "; watching" } else { "" }
        ),
    }
}

/// A list row without the review and check states the list could not tell.
/// The type has no "unknown" review, so a row says "pending" for it, which
/// would read as a review someone asked for.
fn listed_pull(summary: &rein_protocol::ForgePrSummary) -> Value {
    let mut row = json!(summary);
    if let Some(fields) = row.as_object_mut() {
        if summary.reviews_incomplete == Some(true)
            || summary.review == rein_protocol::ForgeReviewState::Pending
        {
            fields.remove("review");
        }
        if summary.checks == rein_protocol::ForgeChecksState::Unknown {
            fields.remove("checks");
        }
    }
    row
}

/// How a listed pull request's review and checks stand, as far as known.
fn standing(summary: &rein_protocol::ForgePrSummary) -> String {
    use rein_protocol::{ForgeChecksState, ForgeReviewState};
    let review = match summary.review {
        _ if summary.reviews_incomplete == Some(true) => {
            "; review verdict unknown (some reviews were unavailable)"
        }
        ForgeReviewState::Approved => "; approved",
        ForgeReviewState::ChangesRequested => "; changes requested",
        ForgeReviewState::Commented | ForgeReviewState::Pending | ForgeReviewState::Dismissed => "",
    };
    let checks = match summary.checks {
        ForgeChecksState::Passing => "; checks passing",
        ForgeChecksState::Failing => "; checks failing",
        ForgeChecksState::Pending => "; checks running",
        ForgeChecksState::Unknown => "",
    };
    format!("{review}{checks}")
}

fn pr_state(summary: &rein_protocol::ForgePrSummary) -> &'static str {
    use rein_protocol::ForgePrState;
    match summary.state {
        ForgePrState::Open if summary.draft => "draft",
        ForgePrState::Open => "open",
        ForgePrState::Merged => "merged",
        ForgePrState::Closed => "closed",
        ForgePrState::Draft => "draft",
    }
}

/// The longest a card waits, and the default (as in T3 Code).
const SECRET_TIMEOUT_MAX_MS: u64 = 60 * 60 * 1000;
const SECRET_TIMEOUT_DEFAULT_MS: u64 = 10 * 60 * 1000;

/// What the agent reads when its card ends without a secret.
const SECRET_DECLINED_NOTE: &str = "The person declined. Don't ask for it in chat or another way; say what is blocked and go on without it.";
const SECRET_CANCELLED_NOTE: &str = "The card closed with the run. Ask again with a new client_request_id only if the secret is still needed.";
const SECRET_TIMED_OUT_NOTE: &str = "No answer in time. Don't ask in chat; ask again with a new client_request_id only if it is still needed.";

fn request_secret_tool() -> ToolDefinition {
    let mut tool = write_tool(
        "request_secret",
        "Ask the person for secrets in a private card in this thread, one value per input; never combine values in one. Open it, don't offer it, and never ask for a secret in chat. The value never reaches the transcript or you: you get `file` (or `files` by field name), an owner-only file to read only inside a command, e.g. `gh auth login --with-token < \"$FILE\"` or `\"$(cat \"$FILE\")\"`. Never print it. Files are deleted after 24 hours. Sign-in or setup page: `url`.",
        json!({
            "type": "object",
            "properties": {
                "label": {"type": "string", "minLength": 1, "maxLength": 120, "description": "Card title, such as 'GitHub webhook secret'."},
                "reason": {"type": "string", "minLength": 1, "maxLength": 1000, "description": "What it is for and where to get it. A link goes in `url`."},
                "url": {"type": "string", "description": "An http(s) sign-in or setup page, shown as a link."},
                "placeholder": {"type": "string", "maxLength": 120},
                "fields": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 8,
                    "description": "Several values in one card, e.g. email + password. Returns `files` by name.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "pattern": "^[A-Za-z][A-Za-z0-9_]{0,31}$"},
                            "label": {"type": "string", "minLength": 1, "maxLength": 120},
                            "placeholder": {"type": "string", "maxLength": 120},
                            "secret": {"type": "boolean", "description": "false shows the typed value, e.g. an email."}
                        },
                        "required": ["name", "label"],
                        "additionalProperties": false
                    }
                },
                "delivery": {"type": "string", "enum": ["file"], "description": "Only `file`: rein hands values to commands through a file."},
                "timeout_ms": {"type": "integer", "minimum": 1000, "maximum": SECRET_TIMEOUT_MAX_MS, "description": "Default 10 minutes."},
                "client_request_id": {"type": "string", "minLength": 1, "maxLength": 128, "description": "Retry key: the same key gets the same answer."}
            },
            "required": ["label", "reason"],
            "additionalProperties": false
        }),
    );
    tool.annotations = Some(ToolAnnotations {
        destructive_hint: Some(false),
        ..ToolAnnotations::default()
    });
    // Claude Code hides MCP tools behind its tool search; an agent that never
    // loads this one asks in chat instead.
    tool.meta = Some(json!({"anthropic/alwaysLoad": true}));
    tool
}

/// A checked `request_secret` call.
#[derive(Debug, PartialEq)]
struct SecretCardInput {
    label: String,
    reason: String,
    url: Option<String>,
    fields: Vec<rein_protocol::SecretRequestField>,
    /// The caller named no fields: one value, returned as `file`.
    single: bool,
    timeout: std::time::Duration,
    client_request_id: Option<String>,
}

fn text_arg(
    arguments: &Value,
    name: &str,
    max_chars: usize,
    required: bool,
) -> Result<Option<String>, ToolError> {
    let value = match arguments.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.trim().to_owned()),
        Some(_) => return Err(ToolError::invalid(format!("`{name}` must be a string"))),
    };
    match value {
        Some(value) if value.is_empty() && required => {
            Err(ToolError::invalid(format!("`{name}` must not be empty")))
        }
        Some(value) if value.chars().count() > max_chars => Err(ToolError::invalid(format!(
            "`{name}` is longer than {max_chars} characters"
        ))),
        None if required => Err(ToolError::invalid(format!("`{name}` is required"))),
        Some(value) if value.is_empty() => Ok(None),
        value => Ok(value),
    }
}

impl SecretCardInput {
    fn parse(arguments: &Value) -> Result<Self, ToolError> {
        let label = text_arg(arguments, "label", 120, true)?.unwrap_or_default();
        let reason = text_arg(arguments, "reason", 1000, true)?.unwrap_or_default();
        let placeholder = text_arg(arguments, "placeholder", 120, false)?;
        let url = text_arg(arguments, "url", 2048, false)?
            .map(|url| {
                url::Url::parse(&url)
                    .ok()
                    .filter(|parsed| {
                        matches!(parsed.scheme(), "http" | "https")
                            && parsed.host_str().is_some_and(|host| !host.is_empty())
                    })
                    .map(|_| url)
                    .ok_or_else(|| ToolError::invalid("`url` must be an http(s) address"))
            })
            .transpose()?;
        match arguments.get("delivery").and_then(Value::as_str) {
            None | Some("file") => {}
            Some(_) => {
                return Err(ToolError::invalid(
                    "rein delivers secrets as an owner-only file: leave `delivery` out or use \"file\"",
                ));
            }
        }
        let timeout_ms = match arguments.get("timeout_ms") {
            None | Some(Value::Null) => SECRET_TIMEOUT_DEFAULT_MS,
            Some(value) => value
                .as_u64()
                .filter(|ms| (1000..=SECRET_TIMEOUT_MAX_MS).contains(ms))
                .ok_or_else(|| {
                    ToolError::invalid("`timeout_ms` must be between 1000 and 3600000")
                })?,
        };
        let client_request_id = text_arg(arguments, "client_request_id", 128, false)?;
        let (fields, single) = match arguments.get("fields") {
            None | Some(Value::Null) => (
                vec![rein_protocol::SecretRequestField {
                    name: "value".into(),
                    label: label.clone(),
                    placeholder: placeholder.clone(),
                    secret: true,
                }],
                true,
            ),
            Some(Value::Array(items)) => {
                if items.is_empty() || items.len() > 8 {
                    return Err(ToolError::invalid("`fields` takes 1 to 8 fields"));
                }
                let mut fields = Vec::with_capacity(items.len());
                for item in items {
                    let name = text_arg(item, "name", 32, true)?.unwrap_or_default();
                    let mut chars = name.chars();
                    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
                    if !valid {
                        return Err(ToolError::invalid(format!(
                            "field name `{name}` must start with a letter and hold only letters, digits and _"
                        )));
                    }
                    if fields
                        .iter()
                        .any(|field: &rein_protocol::SecretRequestField| field.name == name)
                    {
                        return Err(ToolError::invalid(format!(
                            "field name `{name}` is used twice"
                        )));
                    }
                    let secret = match item.get("secret") {
                        None | Some(Value::Null) => true,
                        Some(Value::Bool(secret)) => *secret,
                        Some(_) => {
                            return Err(ToolError::invalid(
                                "a field's `secret` must be true or false",
                            ));
                        }
                    };
                    fields.push(rein_protocol::SecretRequestField {
                        name,
                        label: text_arg(item, "label", 120, true)?.unwrap_or_default(),
                        placeholder: text_arg(item, "placeholder", 120, false)?,
                        secret,
                    });
                }
                (fields, false)
            }
            Some(_) => return Err(ToolError::invalid("`fields` must be an array")),
        };
        Ok(Self {
            label,
            reason,
            url,
            fields,
            single,
            timeout: std::time::Duration::from_millis(timeout_ms),
            client_request_id,
        })
    }
}

/// Withdraws a card whose call ended before it settled, for example because
/// the harness dropped the request, and journals it as cancelled.
struct SecretCardGuard {
    service: Arc<SecretRequests>,
    manager: Arc<ThreadManager>,
    thread_id: ThreadId,
    mirror: Option<ThreadId>,
    request_id: String,
    armed: bool,
}

impl Drop for SecretCardGuard {
    fn drop(&mut self) {
        if !self.armed || !self.service.withdraw(&self.request_id) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let manager = Arc::clone(&self.manager);
        let thread_id = self.thread_id.clone();
        let mirror = self.mirror.take();
        let request_id = std::mem::take(&mut self.request_id);
        runtime.spawn(async move {
            let _ = manager
                .record_secret_resolution(
                    &thread_id,
                    mirror.as_ref(),
                    &request_id,
                    rein_protocol::SecretRequestStatus::Cancelled,
                )
                .await;
        });
    }
}

fn secret_saved(
    files: &std::collections::BTreeMap<String, std::path::PathBuf>,
    single: bool,
) -> CallToolResult {
    let path = |path: &std::path::PathBuf| path.display().to_string();
    if single && let Some(file) = files.get("value") {
        let file = path(file);
        return structured(
            format!(
                "Saved. The value is in the owner-only file {file}. Read it only inside a command (for example \"$(cat {file})\") and never print it. It is deleted after 24 hours."
            ),
            json!({"status": "saved", "file": file}),
        );
    }
    let files: serde_json::Map<String, Value> = files
        .iter()
        .map(|(name, file)| (name.clone(), Value::String(path(file))))
        .collect();
    structured(
        format!(
            "Saved. One owner-only file per field: {}. Read them only inside commands and never print them. They are deleted after 24 hours.",
            files
                .iter()
                .map(|(name, file)| format!("{name} = {}", file.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        json!({"status": "saved", "files": files}),
    )
}

fn secret_unsaved(status: rein_protocol::SecretRequestStatus) -> CallToolResult {
    use rein_protocol::SecretRequestStatus as Status;
    let (word, note) = match status {
        Status::Declined => ("declined", SECRET_DECLINED_NOTE),
        Status::TimedOut => ("timed_out", SECRET_TIMED_OUT_NOTE),
        _ => ("cancelled", SECRET_CANCELLED_NOTE),
    };
    structured(
        format!("No secret ({word}). {note}"),
        json!({"status": word, "note": note}),
    )
}

/// Native Codex input uses the same private card even when no MCP tools
/// are published. It grants access only to this turn's own card.
#[derive(Debug)]
pub(crate) struct NativeCard {
    pub(crate) provider: std::sync::Weak<AgentToolsProvider>,
    pub(crate) thread: ThreadId,
    pub(crate) turn: rein_protocol::TurnId,
}

#[async_trait]
impl rein_harness::PrivateQuestions for NativeCard {
    async fn ask(
        &self,
        mut fields: Vec<rein_protocol::SecretRequestField>,
        mut cancelled: tokio::sync::watch::Receiver<()>,
    ) -> Option<Vec<String>> {
        let provider = self.provider.upgrade()?;
        let scope = McpScope::harness(
            HarnessKind::Codex,
            provider.host.clone(),
            Some(self.thread.clone()),
        );
        let timeout = std::time::Duration::from_millis(SECRET_TIMEOUT_DEFAULT_MS);
        let mut context = ToolCallContext::new(scope, "codex", timeout);
        context.admission.turn_id = Some(self.turn.clone());
        // Keep the full question in the reason up to the card's limit.
        let reason: String = fields
            .iter()
            .map(|field| field.label.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(1000)
            .collect();
        for field in &mut fields {
            field.label = field.label.chars().take(120).collect();
        }
        let args = json!({"label":"Codex","reason":reason,"fields":fields});
        let ask = provider.request_secret(self.thread.clone(), &args, &context);
        tokio::pin!(ask);
        let response = tokio::select! {
            result = &mut ask => result.ok()?,
            _ = cancelled.changed() => {
                // Let an opening card finish registering before withdrawing.
                context.cancel.cancel();
                let _ = ask.await;
                return None;
            }
        };
        let saved = response.structured_content?;
        fields
            .iter()
            .map(|field| {
                saved["files"][field.name.as_str()]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }
}

impl AgentToolsProvider {
    /// `request_secret`: opens a card, waits for the person, and answers
    /// with file paths, never a value (ADR-151).
    ///
    /// The card is bound to the turn MCP admitted the call under, and only
    /// while that turn still runs. A retry key is held
    /// by the first call until it ends: a second call with it in the same
    /// turn waits for that card instead of opening another, and an answer is
    /// reused only within its own turn, so a later turn or another harness
    /// in the thread always asks the person again.
    async fn request_secret(
        &self,
        thread_id: ThreadId,
        arguments: &Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        use crate::threads::OpenedSecret;
        use rein_protocol::SecretRequestStatus as Status;
        let Some(service) = self.secret_requests.as_ref().map(Arc::clone) else {
            return Err(ToolError::tool(
                "secret cards are not available on this computer",
            ));
        };
        let input = SecretCardInput::parse(arguments)?;
        // Subscribed before the card exists, so a turn that ends while it
        // opens is not missed.
        let mut events = self.manager.subscribe_shared();
        let created_at = Utc::now();
        let request = rein_protocol::SecretRequest {
            request_id: format!("sr_{:032x}", rand::random::<u128>()),
            label: input.label.clone(),
            reason: input.reason.clone(),
            url: input.url.clone(),
            fields: input.fields.clone(),
            delivery: rein_protocol::SecretDelivery::File,
            created_at,
            expires_at: created_at
                + Duration::milliseconds(i64::try_from(input.timeout.as_millis()).unwrap_or(0)),
            asked_in: None,
        };
        let request_id = request.request_id.clone();
        let opened = self
            .manager
            .open_secret_request(
                &thread_id,
                context.admission.turn_id.as_ref(),
                &service,
                input.client_request_id.as_deref(),
                request,
            )
            .await
            .map_err(|error| ToolError::tool(format!("could not open the secret card: {error}")))?;
        let (turn_id, mirror, ticket, mut answer) = match opened {
            OpenedSecret::NoTurn => return Ok(secret_unsaved(Status::Cancelled)),
            OpenedSecret::Recalled(Remembered::Saved(files)) => {
                return Ok(secret_saved(&files, input.single));
            }
            OpenedSecret::Recalled(Remembered::Declined) => {
                return Ok(secret_unsaved(Status::Declined));
            }
            OpenedSecret::Joined(done) => {
                return Ok(self.join_secret_card(done, &input, context).await);
            }
            OpenedSecret::Opened {
                turn_id,
                mirror,
                ticket,
                answer,
            } => (turn_id, mirror, ticket, answer),
        };
        let mut guard = SecretCardGuard {
            service: Arc::clone(&service),
            manager: Arc::clone(&self.manager),
            thread_id: thread_id.clone(),
            mirror: mirror.clone(),
            request_id: request_id.clone(),
            armed: true,
        };
        let deadline = tokio::time::sleep(input.timeout);
        tokio::pin!(deadline);
        let ended: Result<Answered, Status> = loop {
            tokio::select! {
                answered = &mut answer => break answered.map_err(|_| Status::Cancelled),
                () = &mut deadline => break Err(Status::TimedOut),
                () = context.cancel.cancelled() => break Err(Status::Cancelled),
                event = events.recv() => match event {
                    Ok(wire) => {
                        if wire.thread_id == thread_id
                            && matches!(
                                &wire.event,
                                rein_protocol::Event::TurnCompleted { turn_id: ended, .. }
                                    if ended == &turn_id
                            )
                        {
                            break Err(Status::Cancelled);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if !self.manager.turn_in_flight(&thread_id).await {
                            break Err(Status::Cancelled);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        break Err(Status::Cancelled);
                    }
                },
            }
        };
        let ended = match ended {
            Ok(answered) => Ok(answered),
            // The card is ours to end only if no answer took it meanwhile;
            // one that did has already sent its files.
            Err(status) if service.withdraw(&request_id) => Err(status),
            Err(status) => answer.await.map_err(|_| status),
        };
        guard.armed = false;
        match ended {
            Ok(Answered::Saved(files)) => {
                if let Some(ticket) = ticket {
                    ticket.finish(Shared::Saved(files.clone()));
                }
                Ok(secret_saved(&files, input.single))
            }
            Ok(Answered::Declined) => {
                if let Some(ticket) = ticket {
                    ticket.finish(Shared::Declined);
                }
                Ok(secret_unsaved(Status::Declined))
            }
            Err(status) => {
                if let Some(ticket) = ticket {
                    ticket.finish(Shared::Ended(status));
                }
                if let Err(error) = self
                    .manager
                    .record_secret_resolution(&thread_id, mirror.as_ref(), &request_id, status)
                    .await
                {
                    tracing::warn!(%error, "could not journal how a secret card ended");
                }
                Ok(secret_unsaved(status))
            }
        }
    }

    /// Waits for the card an earlier call with the same retry key opened in
    /// this turn, and answers like it.
    async fn join_secret_card(
        &self,
        mut done: tokio::sync::watch::Receiver<Option<Shared>>,
        input: &SecretCardInput,
        context: &ToolCallContext,
    ) -> CallToolResult {
        use rein_protocol::SecretRequestStatus as Status;
        let deadline = tokio::time::sleep(input.timeout);
        tokio::pin!(deadline);
        loop {
            if let Some(outcome) = done.borrow_and_update().clone() {
                return match outcome {
                    Shared::Saved(files) => secret_saved(&files, input.single),
                    Shared::Declined => secret_unsaved(Status::Declined),
                    Shared::Ended(status) => secret_unsaved(status),
                };
            }
            tokio::select! {
                changed = done.changed() => {
                    if changed.is_err() {
                        return secret_unsaved(Status::Cancelled);
                    }
                }
                () = &mut deadline => return secret_unsaved(Status::TimedOut),
                () = context.cancel.cancelled() => return secret_unsaved(Status::Cancelled),
            }
        }
    }
}

fn harness_label(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Opencode => "OpenCode",
        HarnessKind::Antigravity => "Antigravity",
        HarnessKind::Acp => "ACP",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listed_pull_request_says_only_what_the_list_knows() {
        use rein_protocol::{ForgeChecksState, ForgeReviewState};
        let row = |review, checks| rein_protocol::ForgePrSummary {
            reviews_incomplete: None,
            repo: rein_protocol::ForgeRepoRef {
                forge: rein_protocol::ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: "acme".into(),
                repo: "widget".into(),
            },
            number: 7,
            title: "Fix".into(),
            state: rein_protocol::ForgePrState::Open,
            author: "alice".into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            head_sha: None,
            updated_at: Utc::now(),
            merged_at: None,
            closed_at: None,
            web_url: String::new(),
            checks,
            review,
            draft: false,
        };
        let unknown = row(ForgeReviewState::Pending, ForgeChecksState::Unknown);
        let listed = listed_pull(&unknown);
        assert_eq!(listed["number"], 7);
        assert!(listed.get("review").is_none() && listed.get("checks").is_none());
        assert_eq!(standing(&unknown), "");

        let known = row(ForgeReviewState::Approved, ForgeChecksState::Failing);
        let listed = listed_pull(&known);
        assert_eq!(listed["review"], "approved");
        assert_eq!(listed["checks"], "failing");
        assert_eq!(standing(&known), "; approved; checks failing");
        let mut partial = known;
        partial.reviews_incomplete = Some(true);
        assert!(listed_pull(&partial).get("review").is_none());
        assert!(standing(&partial).contains("unknown"));
        assert!(!standing(&partial).contains("approved"));
    }

    #[test]
    fn history_pages_label_tool_results_as_activity() {
        let history = [crate::journal::ImportedMessage {
            role: rein_protocol::MessageRole::System,
            text: "Bash completed".into(),
            at: Utc::now(),
        }];
        let range: HistoryRange = serde_json::from_value(json!({})).unwrap();
        let page = range.page(&history, &Redactor::new());
        assert_eq!(page["entries"][0]["role"], "activity");
    }

    #[test]
    fn history_pages_continue_inside_a_redacted_message_without_splitting_unicode() {
        let token = format!("ghp_{}", "a".repeat(40));
        let history = [crate::journal::ImportedMessage {
            role: rein_protocol::MessageRole::User,
            text: format!("{}{token} end", "界".repeat(3999)),
            at: Utc::now(),
        }];
        let read = |args| {
            serde_json::from_value::<HistoryRange>(args)
                .unwrap()
                .page(&history, &Redactor::new())
        };
        let page = read(json!({}));
        assert_eq!(
            page["entries"][0]["text"].as_str().unwrap().chars().count(),
            4000
        );
        assert_eq!(page["next"], json!({"start":1,"offset":4000}));
        let rest = read(page["next"].clone());
        assert!(!rest.to_string().contains("aaaa"));
        assert!(
            rest["entries"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with(" end")
        );
        assert!(rest["next"].is_null());
    }

    #[test]
    fn privileged_tool_routes_match_their_schemas_without_collisions() {
        let mut all: std::collections::HashSet<_> = TOOL_NAMES.iter().copied().collect();
        for (names, definitions) in [
            (appearance::NAMES, appearance::definitions()),
            (widgets::NAMES, widgets::definitions()),
            (workflows::NAMES, workflows::definitions()),
            (issues::NAMES, issues::definitions()),
            (projects::NAMES, projects::definitions()),
            (environment::NAMES, environment::definitions()),
            (checkout::NAMES, checkout::definitions()),
            (pull_requests::NAMES, pull_requests::definitions()),
            (coordination::NAMES, coordination::definitions()),
            (controls::NAMES, controls::definitions()),
            (transfer::NAMES, transfer::definitions()),
            (claude_workflow::NAMES, claude_workflow::definitions()),
            (council::NAMES, council::definitions()),
        ] {
            assert_eq!(names.len(), definitions.len());
            for definition in definitions {
                let name = names
                    .iter()
                    .find(|name| **name == definition.name)
                    .unwrap_or_else(|| panic!("unrouted tool {}", definition.name));
                assert!(all.insert(*name), "duplicate tool {name}");
            }
        }
    }

    #[test]
    fn every_tool_has_a_schema_and_description() {
        assert_eq!(TOOL_NAMES.len(), 17);
        assert_eq!(checkpoint_get_tool().name, "checkpoint_get");
        assert_eq!(thread_search_tool().name, "thread_search");
        assert!(thread_read_schema(true)["properties"]["entries"].is_object());
        assert!(
            thread_read_schema(false)["properties"]
                .get("entries")
                .is_none()
        );
        assert!(
            SCHEDULE_TOOLS.iter().all(|name| TOOL_NAMES.contains(name)),
            "every scheduler tool is a rein tool"
        );
        let defined: Vec<String> = schedule_tools().into_iter().map(|tool| tool.name).collect();
        assert_eq!(defined, SCHEDULE_TOOLS);
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn a_wakeup_rounds_up_to_the_next_minute_and_never_lands_now() {
        let now = at("2026-12-05T10:00:30Z");
        assert_eq!(
            wakeup_time(&json!({"delay_minutes": 5}), now).expect("delay"),
            at("2026-12-05T10:06:00Z")
        );
        assert_eq!(
            wakeup_time(&json!({"at": "2026-12-05T10:00:45Z"}), now).expect("soon"),
            at("2026-12-05T10:01:00Z")
        );
        assert_eq!(
            wakeup_time(&json!({"at": "2026-12-05T12:00:40+02:00"}), now).expect("offset"),
            at("2026-12-05T10:01:00Z")
        );
        assert!(wakeup_time(&json!({"at": "2026-12-05T09:00:00Z"}), now).is_err());
        assert!(wakeup_time(&json!({"delay_minutes": 0}), now).is_err());
        assert!(wakeup_time(&json!({}), now).is_err());
        assert!(
            wakeup_time(
                &json!({"delay_minutes": 5, "at": "2026-12-05T11:00:00Z"}),
                now
            )
            .is_err()
        );
    }

    #[test]
    fn wait_lists_are_trimmed_deduplicated_and_bounded() {
        assert_eq!(
            string_list(&json!({"t": [" a ", "a", "b"]}), "t").expect("list"),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(string_list(&json!({"t": []}), "t").is_err());
        assert!(string_list(&json!({"t": [""]}), "t").is_err());
        let many: Vec<String> = (0..21).map(|index| index.to_string()).collect();
        assert!(string_list(&json!({"t": many}), "t").is_err());
    }
}
