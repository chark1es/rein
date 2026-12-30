//! The Claude Code stream-json normaliser.
//!
//! Claude Code's `--output-format stream-json` emits newline-delimited JSON.
//! The frames this adapter understands are:
//!
//! - `system` `init` — session id, model and tool inventory.
//! - `stream_event` — partial message events, used for text deltas.
//! - `assistant` — a completed assistant message with text and tool calls.
//! - `user` — tool results echoed by the harness.
//! - `result` — the turn's usage, cost, duration and error status.
//! - `rate_limit_event` — the provider's window utilisation.
//! - `control_request` `can_use_tool` — a permission prompt, from the root
//!   agent or one of its subagents (`agent_id`), when rein answers prompts
//!   over stdio (ADR-155); `control_cancel_request` withdraws one.
//! - `system` `task_*` — the life of Claude's own subagents (ADR-155).
//!
//! Everything else is ignored, except that a line which is not JSON at all
//! becomes a diagnostic [`HarnessEvent::Error`]; a malformed vendor frame must
//! never panic the session (ADR-023).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::{
    AgentState, ApprovalKind, ApprovalOption, ToolCall, ToolCallStatus, TurnStatus, Usage,
};
use serde::Deserialize;
use serde_json::Value;

use super::grant::{self, SessionGrant};
use super::limit;
use crate::HarnessEvent;
use crate::tool_summary::{input_summary, one_line};

const OUTPUT_PREVIEW_CHARS: usize = 2_000;
/// Most distinct paths a session remembers as touched, as the ACP and
/// Antigravity adapters cap theirs (ADR-123). A long session's list stopped
/// growing without bound, and with it the copy taken on every stdout line.
const TOUCHED_PATH_LIMIT: usize = 512;

/// What the row says when Claude's login failed (`authentication_failed`).
pub const SIGN_IN_MESSAGE: &str = "Claude could not sign in. Sign in to Claude on this computer (run `claude auth login` in a terminal there), then send the message again.";
/// What the row says when a turn's result line could not be read at all.
const UNREADABLE_RESULT: &str = "Claude's reply to this turn could not be read, so the turn was ended. Send the message again to retry.";
/// What the row says when the API kept failing and the CLI named no reason.
const API_ERRORS_MESSAGE: &str = "Claude gave up after repeated API errors.";
/// What the row says when the API is overloaded (HTTP 529).
const OVERLOADED_MESSAGE: &str = "Claude's API is overloaded (529). Try again shortly.";

/// The [`crate::progress::ReasoningGate`] keys of the Claude parser.
const COMPACTING: &str = "compacting";
const THINKING: &str = "thinking";

/// One `system/api_retry` frame: the CLI is retrying a failed API request.
///
/// It raises no row, because a retry that succeeds is not a failure: it is
/// reported as a [`HarnessEvent::ProviderRetry`], which the daemon shows on
/// the running turn and uses to restart the turn's request window (ADR-201).
/// The turn's result clears it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiRetry {
    /// Which attempt this is, from 1.
    pub attempt: u64,
    /// How many attempts the CLI makes before giving up.
    pub max_retries: u64,
    /// How long the CLI waits before this attempt.
    pub retry_delay_ms: u64,
    /// The failed request's HTTP status; `None` for a connection error.
    pub error_status: Option<u16>,
    /// The CLI's name for the error (`server_error`, `rate_limit`, ...).
    pub error: Option<String>,
}

/// The event an `api_retry` frame raises (ADR-201).
fn api_retry_event(retry: &ApiRetry) -> HarnessEvent {
    let detail = match (retry.error_status, retry.error.as_deref()) {
        (Some(status), Some(error)) => Some(format!("HTTP {status}, {error}")),
        (Some(status), None) => Some(format!("HTTP {status}")),
        (None, Some(error)) => Some(format!("connection error, {error}")),
        (None, None) => None,
    };
    let positive = |value: u64| u32::try_from(value).ok().filter(|value| *value > 0);
    HarnessEvent::ProviderRetry {
        message: crate::progress::retry_message("Claude", detail.as_deref()),
        attempt: positive(retry.attempt),
        max_attempts: positive(retry.max_retries),
        delay_ms: (retry.retry_delay_ms > 0).then_some(retry.retry_delay_ms),
    }
}

/// Normalised summary of one completed Claude Code turn.
///
/// [`HarnessEvent::TurnCompleted`] carries the status and [`Usage`]; this
/// struct also keeps the fields that have no wire type yet (`num_turns`,
/// `stop_reason`). The daemon can read it from
/// [`super::ClaudeCodeSession::last_turn`] for metering (ADR-024).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnReport {
    /// Turns Claude Code counted in this response, including tool turns.
    pub num_turns: u64,
    /// Wall-clock duration reported by the CLI.
    pub duration_ms: u64,
    /// Time spent in API calls.
    pub duration_api_ms: u64,
    /// Cost in millionths of a US dollar.
    pub cost_micros: u64,
    /// Whether the CLI marked the result as an error.
    pub is_error: bool,
    /// The provider's stop reason, when reported.
    pub stop_reason: Option<String>,
    /// The result subtype (`success`, `error_during_execution`, ...).
    pub subtype: Option<String>,
}

/// Maps a Claude Code tool name to the agent state the UI renders.
///
/// MCP tools are named `mcp__server__tool`; the last segment identifies the
/// behaviour. Unknown tools are [`AgentState::RunningTool`]: they are still
/// doing work, and guessing a more specific state would be worse than the
/// generic one.
pub fn state_for_tool(name: &str) -> AgentState {
    let short = short_tool_name(name);
    match short.as_str() {
        "grep" | "glob" | "websearch" | "web_search" | "search" => AgentState::Searching,
        "read" | "notebookread" | "webfetch" | "web_fetch" => AgentState::Reading,
        "edit" | "write" | "multiedit" | "notebookedit" | "applypatch" | "str_replace_editor" => {
            AgentState::Editing
        }
        "askuserquestion" | "ask_user_question" | "exitplanmode" | "exit_plan_mode" => {
            AgentState::AwaitingApproval
        }
        _ => AgentState::RunningTool,
    }
}

/// File paths a tool call touches, for the diff viewer (ADR-013, ADR-022).
///
/// Only the mutating file tools are reported (`Edit`, `Write`, `MultiEdit`,
/// `NotebookEdit`); read-only tools return an empty list. The raw `input`
/// remains on [`ToolCall`] as well, so a projection can re-derive paths if a
/// future Claude Code version renames the field.
pub fn tool_paths(name: &str, input: Option<&Value>) -> Vec<String> {
    let short = short_tool_name(name);
    if !matches!(
        short.as_str(),
        "edit" | "write" | "multiedit" | "notebookedit" | "applypatch" | "str_replace_editor"
    ) {
        return Vec::new();
    }

    let Some(input) = input else {
        return Vec::new();
    };

    let mut paths = Vec::new();
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(path) = input.get(key).and_then(Value::as_str)
            && !path.is_empty()
        {
            paths.push(path.to_string());
        }
    }
    paths
}

/// One-line collapsed summary of a tool call.
pub fn tool_summary(name: &str, input: Option<&Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    let short = short_tool_name(name);

    let candidate = match short.as_str() {
        "bash" | "shell" | "powershell" => input
            .get("description")
            .or_else(|| input.get("command"))
            .and_then(Value::as_str),
        "read" | "write" | "edit" | "multiedit" | "notebookedit" => input
            .get("file_path")
            .or_else(|| input.get("notebook_path"))
            .and_then(Value::as_str),
        "grep" | "glob" => input.get("pattern").and_then(Value::as_str),
        "websearch" | "web_search" => input.get("query").and_then(Value::as_str),
        "webfetch" | "web_fetch" => input.get("url").and_then(Value::as_str),
        "task" | "agent" => input.get("description").and_then(Value::as_str),
        _ => None,
    };

    // A tool rein has no rule for (an MCP tool, `ScheduleWakeup`) still reads
    // as words: its most telling string field, never its raw JSON.
    candidate
        .map(one_line)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| input_summary(input))
}

/// One `control_response` the CLI sends for a control request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlReply {
    /// The `request_id` the reply answers.
    pub request_id: String,
    /// `None` when the CLI applied the request, else its own refusal message.
    pub error: Option<String>,
    /// The body a success carried (`response.response`), when it had one.
    pub body: Option<Value>,
}

/// Parses one stdout line as a `control_response`, when it is one.
///
/// The CLI answers every `control_request` with
/// `{"type":"control_response","response":{"subtype":"success"|"error", ...}}`.
/// A success names the request it applied; an error also carries the CLI's
/// message, which is the only honest account of why a switch did not happen.
pub fn parse_control_response(line: &str) -> Option<ControlReply> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("control_response") {
        return None;
    }
    let response = value.get("response")?;
    let request_id = response.get("request_id").and_then(Value::as_str)?;
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return None;
    }
    let subtype = response
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let error = if subtype.eq_ignore_ascii_case("error") {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(str::to_string)
            .or_else(|| {
                response
                    .get("error_code")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "the CLI refused the request".to_string());
        Some(message)
    } else {
        None
    };
    let body = response
        .get("response")
        .filter(|_| error.is_none())
        .cloned();
    Some(ControlReply {
        request_id: request_id.to_string(),
        error,
        body,
    })
}

/// Run ids are opaque. Only a new start supersedes the previous start.
#[derive(Debug, Default)]
struct TaskRuns {
    session: Option<String>,
    current: Option<String>,
    replaced: HashSet<String>,
}

impl TaskRuns {
    fn accept(&mut self, run: &str, started: bool) -> bool {
        if self.replaced.contains(run) {
            return false;
        }
        if started
            && self.current.as_deref() != Some(run)
            && let Some(previous) = self.current.replace(run.to_owned())
        {
            self.replaced.insert(previous);
        }
        true
    }
}

/// The stream-json parser.
///
/// One parser belongs to one long-lived `claude` process. Feed it each stdout
/// line with [`push_line`](Self::push_line); it returns zero or more
/// normalised events in order. State that has no wire event yet (agent state,
/// touched paths, the last [`TurnReport`]) is available through the getters.
#[derive(Debug)]
pub struct ClaudeStreamParser {
    task_runs: HashMap<String, TaskRuns>,
    retired_sessions: HashSet<String>,
    session_id: Option<String>,
    model: Option<String>,
    tools: Vec<String>,
    started: bool,
    partial_text: bool,
    state: AgentState,
    tool_calls: HashMap<String, ToolMeta>,
    denied_tools: HashMap<String, ()>,
    touched: Vec<String>,
    last_turn: Option<TurnReport>,
    /// The most recent assistant message's provider uuid.
    last_assistant_uuid: Option<String>,
    pending_limit: Option<PendingLimit>,
    limit_seen: bool,
    limit_reset: Option<DateTime<Utc>>,
    error_seen: bool,
    /// The goal Claude's own `/goal` pursues, as its last report named it:
    /// only Stop hook feedback for this objective is the goal's check
    /// (ADR-144).
    goal_objective: Option<String>,
    /// Background work and the open-turn gate (ADR-078).
    background: super::background::BackgroundTracker,
    /// Set by the reader for the next line when it echoes one of rein's
    /// steers (ADR-183): `true` while the steer can still be read into the
    /// turn, `false` once it was declined.
    steer_echo: Option<bool>,
    /// The counters of the model request streaming now, as last reported.
    request_usage: Option<RequestUsage>,
    /// The provider's id for that request's message, when it named one: an
    /// assistant frame with another id is another request, counted from zero.
    request_message_id: Option<String>,
    /// Whether this request's counters arrive as stream events (with
    /// `--include-partial-messages`), so its assistant frame adds nothing.
    request_streamed: bool,
    /// Whether this turn's tokens were already reported request by request,
    /// so the result's turn total is not reported a second time.
    turn_usage_streamed: bool,
    /// The latest usable context reading: a request that reported its prompt
    /// count, or what a compaction left. A request without a prompt count
    /// (a delta that names only output) never replaces it.
    context: Option<(u64, crate::ContextSource)>,
    /// Set by a compaction until the next request starts: a late frame of
    /// the request before it describes the context that was just discarded.
    context_frozen: bool,
    /// Claude's own subagents (ADR-155).
    subagents: super::subagents::NativeSubagentTracker,
    /// The CLI's permission mode, as it last reported or was told.
    permission_mode: Option<String>,
    /// Permission prompts raised over stdio and not answered yet.
    permissions: HashMap<String, PermissionAsk>,
    /// `control_response` frames the parser answered by itself (a file
    /// change in plan mode), for the reader to write.
    auto_answers: Vec<Value>,
    /// Lines in a row that were not JSON at all (a shim's output on stdout).
    stray_lines: u32,
    /// The CLI's last `api_retry` in this turn.
    api_retry: Option<ApiRetry>,
    /// Paces the proof of life sent for thinking, which rein does not show
    /// (ADR-201).
    progress: crate::progress::ProgressThrottle,
    /// A thinking block or a compaction in progress, which streams nothing
    /// rein shows and may stream nothing at all for a long time (ADR-201).
    reasoning: crate::progress::ReasoningGate,
    /// The stream index of the open thinking block.
    thinking_index: Option<u64>,
    /// This turn's assistant frame reported `authentication_failed`.
    auth_failed: bool,
    /// The CLI's running cost total, so each turn reports only its own
    /// share (t3code #44311).
    cost: super::cost::CostLedger,
    /// This process was started with `--resume` (set with its cost anchor).
    resumed: bool,
    /// This process already completed a turn or streamed assistant output:
    /// a "conversation not found" after that is not a dead `--resume`, so
    /// it never reads as [`HarnessEvent::ResumeGone`] (ADR-200).
    answered: bool,
    /// A compaction whose boundary arrived and whose summary (the next
    /// synthetic user line, VT-9) has not yet (ADR-245).
    pending_compaction: Option<PendingCompaction>,
}

/// A `compact_boundary` waiting for the summary line behind it.
#[derive(Clone, Debug)]
struct PendingCompaction {
    trigger: rein_protocol::CompactionTrigger,
    pre_tokens: Option<u64>,
    post_tokens: Option<u64>,
    /// `compact_metadata.preserved_segment.anchor_uuid`: the summary line's
    /// own uuid, when the CLI named it.
    anchor: Option<String>,
}

/// How Claude Code's continuation summary opens (VT-9). A line that does not
/// open this way is not read as one: a changed format leaves the record
/// without a summary, never failed (ADR-245).
const CONTINUATION_PREFIX: &str = "This session is being continued from a previous conversation";

impl PendingCompaction {
    fn completed(self, native_summary: Option<rein_protocol::NativeSummary>) -> HarnessEvent {
        HarnessEvent::Compaction {
            trigger: self.trigger,
            phase: rein_protocol::CompactionStatus::Completed,
            pre_tokens: self.pre_tokens,
            post_tokens: self.post_tokens,
            native_summary,
            error: None,
        }
    }

    /// The summary `frame` carries, when it is this compaction's
    /// continuation line.
    fn summary(&self, frame: &UserFrame) -> Option<rein_protocol::NativeSummary> {
        if !frame.is_synthetic || frame.is_replay || frame.parent_tool_use_id.is_some() {
            return None;
        }
        if let (Some(anchor), Some(uuid)) = (&self.anchor, &frame.uuid)
            && anchor != uuid
        {
            return None;
        }
        let text = match &frame.message.content {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks.iter().filter_map(block_text).collect(),
            _ => return None,
        };
        let text = text.trim();
        text.starts_with(CONTINUATION_PREFIX)
            .then(|| rein_protocol::NativeSummary {
                source: rein_protocol::NativeSummarySource::ClaudeSynthetic,
                text: rein_protocol::compaction::cut_to_bytes(
                    text,
                    rein_protocol::NATIVE_SUMMARY_MAX_BYTES,
                )
                .to_owned(),
            })
    }
}

/// The CLI may retry an assistant failure. Even an undated limit is
/// evidence until a root reply succeeds or the turn settles.
#[derive(Debug, Default)]
struct PendingLimit {
    reset_at: Option<DateTime<Utc>>,
}

/// One unanswered `can_use_tool` request.
#[derive(Clone, Debug)]
struct PermissionAsk {
    /// The tool that asks (`Write`, `AskUserQuestion`, `ExitPlanMode`).
    tool: String,
    /// The tool input, sent back unchanged with an approval.
    input: Value,
    /// The subagent that asked, when one did.
    agent: Option<String>,
    /// What "Allow for this session" remembers, when the card offers it.
    grant: Option<SessionGrant>,
}

/// One model request's counters, as Anthropic reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RequestUsage {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
}

impl RequestUsage {
    /// Reads a stream usage object. A field that is missing or null keeps
    /// `base`'s value: `message_delta` repeats only what changed.
    fn read(value: &Value, base: RequestUsage) -> Self {
        let field = |key: &str, fallback: u64| value.get(key).and_then(counter).unwrap_or(fallback);
        Self {
            input: field("input_tokens", base.input),
            cache_read: field("cache_read_input_tokens", base.cache_read),
            cache_write: field("cache_creation_input_tokens", base.cache_write),
            output: field("output_tokens", base.output),
        }
    }

    /// The request's prompt, cached input included.
    fn prompt(self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    /// Tokens the request's prompt and reply occupy in the context.
    fn context(self) -> u64 {
        self.prompt().saturating_add(self.output)
    }

    /// What `self` adds over `before`, in rein's counters.
    fn added_since(self, before: RequestUsage) -> Usage {
        let cache_read = self.cache_read.saturating_sub(before.cache_read);
        let cache_write = self.cache_write.saturating_sub(before.cache_write);
        Usage {
            // rein's input counts cached input; Anthropic reports it apart.
            input_tokens: self
                .input
                .saturating_sub(before.input)
                .saturating_add(cache_read)
                .saturating_add(cache_write),
            output_tokens: self.output.saturating_sub(before.output),
            cached_input_tokens: cache_read,
            cache_write_tokens: cache_write,
            ..Usage::default()
        }
    }
}

#[derive(Clone, Debug)]
struct ToolMeta {
    name: String,
    summary: String,
    input: Option<Value>,
    started_at: DateTime<Utc>,
}

impl Default for ClaudeStreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeStreamParser {
    /// Remembers which objective Claude's own `/goal` pursues now, so a Stop
    /// hook's feedback is read as the goal's check only when it names it.
    fn note_goal_report(&mut self, report: &crate::NativeGoalReport) {
        match report {
            crate::NativeGoalReport::Set { objective }
            | crate::NativeGoalReport::Active { objective } => {
                self.goal_objective = Some(objective.clone());
            }
            crate::NativeGoalReport::Cleared | crate::NativeGoalReport::Dropped { .. } => {
                self.goal_objective = None;
            }
            crate::NativeGoalReport::NotMet { .. } | crate::NativeGoalReport::Paused { .. } => {}
        }
    }

    /// Creates a parser with no session state.
    pub fn new() -> Self {
        Self {
            steer_echo: None,
            task_runs: HashMap::new(),
            retired_sessions: HashSet::new(),
            session_id: None,
            model: None,
            tools: Vec::new(),
            started: false,
            partial_text: false,
            state: AgentState::Idle,
            tool_calls: HashMap::new(),
            denied_tools: HashMap::new(),
            touched: Vec::new(),
            last_turn: None,
            last_assistant_uuid: None,
            pending_limit: None,
            limit_seen: false,
            limit_reset: None,
            error_seen: false,
            goal_objective: None,
            background: super::background::BackgroundTracker::default(),
            request_usage: None,
            request_message_id: None,
            request_streamed: false,
            turn_usage_streamed: false,
            context: None,
            context_frozen: false,
            subagents: super::subagents::NativeSubagentTracker::default(),
            permission_mode: None,
            permissions: HashMap::new(),
            auto_answers: Vec::new(),
            stray_lines: 0,
            api_retry: None,
            progress: crate::progress::ProgressThrottle::default(),
            reasoning: crate::progress::ReasoningGate::default(),
            thinking_index: None,
            auth_failed: false,
            cost: super::cost::CostLedger::fresh(),
            resumed: false,
            answered: false,
            pending_compaction: None,
        }
    }

    /// Tells the parser its process resumed a session, with that session's
    /// cost total at its last result when rein still knows it (in
    /// micro-dollars). Without it, the first turn's cost is left to the
    /// meter's price table: a resumed CLI's total includes the restored
    /// session's earlier turns.
    pub(crate) fn resume_cost_from(&mut self, anchor: Option<u64>) {
        self.cost = super::cost::CostLedger::resumed(anchor);
        self.resumed = true;
    }

    /// The CLI's cost total at its last result, in micro-dollars, for the
    /// next process that resumes this session.
    pub(crate) fn cost_anchor(&self) -> Option<u64> {
        self.cost.anchor()
    }

    /// Tells the parser the permission mode rein switched the CLI to.
    pub fn set_permission_mode(&mut self, mode: &str) {
        self.permission_mode = Some(mode.to_owned());
    }

    /// The tool and input of an unanswered permission prompt: an approval
    /// sends the input back as the call's `updatedInput`, and the tool
    /// decides how an answer is shaped (ADR-156).
    pub fn permission_request(&self, request_id: &str) -> Option<(&str, &Value)> {
        self.permissions
            .get(request_id)
            .map(|ask| (ask.tool.as_str(), &ask.input))
    }

    /// What "Allow for this session" remembers for an unanswered permission
    /// prompt, when its card offers it (ADR-253).
    pub(crate) fn session_grant(&self, request_id: &str) -> Option<&SessionGrant> {
        self.permissions.get(request_id)?.grant.as_ref()
    }

    /// The CLI's permission mode, as it last reported (an `EnterPlanMode`
    /// or an approved plan moves it) or was told.
    pub fn permission_mode(&self) -> Option<&str> {
        self.permission_mode.as_deref()
    }

    /// Records that rein answered a permission prompt. Returns the subagent
    /// view that changed, when a subagent asked.
    pub fn permission_answered(&mut self, request_id: &str) -> Vec<HarnessEvent> {
        let Some(ask) = self.permissions.remove(request_id) else {
            return Vec::new();
        };
        ask.agent
            .and_then(|agent| self.subagents.note_waiting(&agent, false))
            .into_iter()
            .collect()
    }

    /// `control_response` frames the parser decided by itself, to be written
    /// to the CLI's stdin in order.
    pub fn take_auto_answers(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.auto_answers)
    }

    /// Records that rein wrote a prompt: the output that follows belongs to
    /// that prompt's turn, not to a turn the provider started by itself.
    pub fn note_prompt_sent(&mut self) {
        self.background.note_prompt_sent();
    }

    /// Says the next line echoes one of rein's steers, so it is never taken
    /// for a prompt waiting behind the turn (ADR-183). A live steer continues
    /// rein's turn; a declined one opens nothing, so whatever Claude does
    /// with it reads as a turn of its own.
    pub fn mark_steer_echo(&mut self, live: bool) {
        self.steer_echo = Some(live);
    }

    /// Whether a turn (rein's or Claude's own) is open now.
    pub fn turn_open(&self) -> bool {
        self.background.turn_open()
    }

    /// Claude started a steer after the turn's `result` was held: the turn
    /// goes on for rein.
    pub fn continue_for_steer(&mut self) {
        self.background.note_steer_echo();
    }

    /// Claude marked one of rein's prompts done without running a turn for it
    /// (ADR-214). Nothing else will end that prompt's turn, so it fails now:
    /// the turn its echo opened (`echoed`) is closed, and the failure is
    /// retryable, since Claude never acted on the prompt. With a Stop
    /// pending (`stopping`) the turn settles as stopped, so no retry error is
    /// reported. The turn cost nothing, and its report says so: the previous
    /// turn's cost must not be read as this one's.
    pub fn prompt_not_run(&mut self, echoed: bool, stopping: bool) -> Vec<HarnessEvent> {
        self.background.prompt_not_run(echoed);
        self.state = AgentState::Error;
        self.last_turn = Some(TurnReport {
            is_error: true,
            ..TurnReport::default()
        });
        let mut events = Vec::with_capacity(2);
        if !stopping {
            events.push(HarnessEvent::Error {
                message: super::PROMPT_NOT_RUN_MESSAGE.to_owned(),
                retryable: true,
            });
        }
        events.push(HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: Usage::default(),
        });
        events
    }

    /// The workflows this process reported, by task id, ended ones included.
    pub fn workflows(&self) -> &std::collections::BTreeMap<String, crate::NativeWorkflow> {
        self.background.workflows()
    }

    /// How many prompts rein wrote that Claude has not taken up yet.
    pub fn queued_prompts(&self) -> u32 {
        self.background.queued_prompts()
    }

    /// How many turns of rein's prompts have started (echoes seen).
    pub fn prompt_turns_started(&self) -> u64 {
        self.background.prompt_turns_started()
    }

    /// A suggestion is only offered while the CLI is idle: with a prompt
    /// queued behind the turn it predicts from, or a newer turn already open,
    /// the person (or the provider) has already said what comes next.
    fn on_prompt_suggestion(&mut self, frame: PromptSuggestionFrame) -> Vec<HarnessEvent> {
        if self.background.queued_prompts() > 0 || self.background.turn_open() {
            return Vec::new();
        }
        crate::prompt_suggestions::clean(&frame.suggestion)
            .map(|text| {
                vec![HarnessEvent::PromptSuggestion {
                    text,
                    turn_id: None,
                }]
            })
            .unwrap_or_default()
    }

    /// Feeds one stdout line and returns the events it produced.
    ///
    /// Blank lines produce nothing. A line that is not JSON (a shim's output
    /// on stdout) is logged and counted in [`Self::stray_lines_in_a_row`],
    /// never raised as a failure; the reader closes the session when too many
    /// come in a row. A known frame that does not decode is logged and
    /// dropped, except a turn's result, which still settles the turn.
    pub fn push_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }

        let Some((frame, decoded)) = self.decode(line) else {
            return Vec::new();
        };
        let line = decoded.as_ref();
        // The roster and subagent card consume the same frame. Reject a
        // previous run before either can drop a live task or its approvals.
        let mut prune_runs = false;
        if let Frame::System(system) = &frame {
            match system.subtype.as_str() {
                "task_started" | "task_progress" | "task_updated" | "task_notification" => {
                    if let Some(id) = system.task_id.as_ref().and_then(Value::as_str) {
                        let started = system.subtype == "task_started";
                        // A task survives a root switch. Its original session
                        // can still finish it until a new start takes its id.
                        if let Some(session) = system.session_id.as_deref()
                            && self.session_id.as_deref().is_some_and(|own| own != session)
                            && (started
                                || self
                                    .task_runs
                                    .get(id)
                                    .and_then(|runs| runs.session.as_deref())
                                    != Some(session))
                        {
                            return Vec::new();
                        }
                        let runs = self.task_runs.entry(id.to_owned()).or_default();
                        if started && runs.session != self.session_id {
                            *runs = TaskRuns {
                                session: self.session_id.clone(),
                                ..TaskRuns::default()
                            };
                        }
                        if let Some(run) = system
                            .run_id
                            .as_ref()
                            .and_then(Value::as_str)
                            .filter(|run| !run.is_empty())
                            && !runs.accept(run, started)
                        {
                            return Vec::new();
                        }
                    }
                    prune_runs = true;
                }
                "background_tasks_changed" => {
                    if let (Some(session), Some(own)) = (&system.session_id, &self.session_id)
                        && session != own
                        && !self.retired_sessions.contains(session)
                    {
                        return Vec::new();
                    }
                    prune_runs = true;
                }
                _ => {}
            }
        }

        // Root output with no turn open is a turn Claude started by itself
        // (a finished background task, a Monitor line, a due wake-up). It is
        // announced before its first event so the daemon can open a turn.
        let root_output = match &frame {
            Frame::StreamEvent(frame) => frame.parent_tool_use_id.is_none(),
            Frame::Assistant(frame) => frame.parent_tool_use_id.is_none(),
            _ => false,
        };
        let ends_turn = matches!(frame, Frame::Result(_));
        // rein's own prompt, echoed as Claude takes it up: that prompt's turn
        // starts here (`--replay-user-messages`). A control request's local
        // command echo is not a prompt.
        let steer_echo = self.steer_echo.take();
        if let Frame::User(user) = &frame
            && user.is_replay
            && user.parent_tool_use_id.is_none()
            && !is_local_command_echo(&user.message.content)
        {
            match steer_echo {
                Some(true) => self.background.note_steer_echo(),
                Some(false) => {}
                None => self.background.note_prompt_echo(),
            }
        }
        // `/goal` answers rein's prompt with a reply of its own and no echo of
        // the prompt, so that reply opens the prompt's turn (ADR-144).
        let goal_reply = match &frame {
            Frame::Assistant(frame) => {
                frame.parent_tool_use_id.is_none()
                    && frame.message.model.as_deref() == Some("<synthetic>")
                    && super::goal::from_reply(
                        &frame
                            .message
                            .content
                            .iter()
                            .filter_map(block_text)
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                    .is_some()
            }
            _ => false,
        };
        let mut events = if goal_reply {
            self.background.answered_without_echo(Utc::now())
        } else if root_output {
            self.background.root_output(Utc::now())
        } else {
            Vec::new()
        };
        // A compaction ends with the line after its boundary: the summary
        // when that line is one, without a summary otherwise (ADR-245).
        if let Some(pending) = self.pending_compaction.take() {
            let summary = match &frame {
                Frame::User(user) => pending.summary(user),
                _ => None,
            };
            events.push(pending.completed(summary));
        }
        events.extend(match frame {
            Frame::System(frame) => self.on_system(*frame),
            Frame::StreamEvent(frame) => self.on_stream_event(frame),
            Frame::Assistant(frame) => self.on_assistant(frame),
            Frame::User(frame) => self.on_user(frame),
            Frame::Result(frame) => self.on_result(frame),
            Frame::RateLimit(frame) => self.on_rate_limit(frame),
            Frame::ControlRequest(frame) => self.on_control_request(frame),
            Frame::ControlCancel(frame) => self.on_control_cancel(&frame.request_id),
            Frame::PromptSuggestion(frame) => self.on_prompt_suggestion(frame),
            Frame::ControlResponse | Frame::Other => Vec::new(),
        });
        if ends_turn && self.background.turn_ended() == super::background::TurnOwner::Provider {
            // The result of a turn Claude started by itself must not settle a
            // prompt of rein's that waits behind it.
            for event in &mut events {
                if let HarnessEvent::TurnCompleted { status, usage } = event {
                    *event = HarnessEvent::ProviderTurnCompleted {
                        status: *status,
                        usage: std::mem::take(usage),
                    };
                }
            }
        }
        // An inventory replaces only its session's commands. A previous
        // session may still retire a command, but cannot add one or close
        // a task whose id has since been reused.
        events.extend(self.background.observe_line(line, |session, id| {
            let current = self.session_id.as_deref();
            let owner = self
                .task_runs
                .get(id)
                .and_then(|run| run.session.as_deref());
            session.or(current) == owner.or(current)
        }));
        events.extend(self.subagents.observe_line(line, Utc::now()));
        if prune_runs {
            self.task_runs
                .retain(|id, _| self.background.knows_task(id) || self.subagents.knows(id));
        }
        events
    }

    /// Decodes one line into a frame, as leniently as it can be read.
    ///
    /// A string the CLI cut in the middle of a surrogate pair is read with
    /// U+FFFD in its place (t3code #40075). A result that still cannot be
    /// read becomes a failed result, so its turn settles instead of staying
    /// Working (t3code #40804). Returns the frame and the line as decoded,
    /// for the trackers that read the raw line too.
    fn decode<'a>(&mut self, line: &'a str) -> Option<(Frame, Cow<'a, str>)> {
        let (error, text) = match serde_json::from_str::<Frame>(line) {
            Ok(frame) => {
                self.stray_lines = 0;
                return Some((frame, Cow::Borrowed(line)));
            }
            Err(error) => match repair_lone_surrogates(line) {
                Some(repaired) => match serde_json::from_str::<Frame>(&repaired) {
                    Ok(frame) => {
                        self.stray_lines = 0;
                        return Some((frame, Cow::Owned(repaired)));
                    }
                    Err(error) => (error, Cow::Owned(repaired)),
                },
                None => (error, Cow::Borrowed(line)),
            },
        };

        // The error's category and position only: its text can quote the
        // payload, which is never logged.
        let category = format!("{:?}", error.classify());
        let column = error.column();
        let value = serde_json::from_str::<Value>(&text).ok();
        let kind = value
            .as_ref()
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let is_result =
            kind.as_deref() == Some("result") || (value.is_none() && has_result_tag(&text));
        if is_result {
            self.stray_lines = 0;
            tracing::warn!(
                target: "rein_harness::claude",
                category,
                column,
                bytes = text.len(),
                "a Claude result line could not be read; the turn fails instead of waiting"
            );
            let frame = Frame::Result(ResultFrame {
                is_error: true,
                result: Some(UNREADABLE_RESULT.to_owned()),
                ..ResultFrame::default()
            });
            return Some((frame, text));
        }
        if value.is_some() {
            self.stray_lines = 0;
            tracing::warn!(
                target: "rein_harness::claude",
                frame = kind.as_deref().unwrap_or("-"),
                category,
                column,
                "dropped a Claude frame that did not decode"
            );
            return None;
        }
        self.stray_lines = self.stray_lines.saturating_add(1);
        if self.stray_lines == 1 {
            tracing::warn!(
                target: "rein_harness::claude",
                bytes = text.len(),
                "Claude wrote a line that is not its protocol; it is ignored"
            );
        } else {
            tracing::debug!(
                target: "rein_harness::claude",
                in_a_row = self.stray_lines,
                bytes = text.len(),
                "ignored another stray Claude line"
            );
        }
        None
    }

    /// How many lines in a row were not JSON at all.
    pub fn stray_lines_in_a_row(&self) -> u32 {
        self.stray_lines
    }

    /// The CLI's last `api_retry` in the turn now running, if any.
    pub fn last_api_retry(&self) -> Option<&ApiRetry> {
        self.api_retry.as_ref()
    }

    /// The harness-native session id, once the init frame arrived.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The model reported by the init frame.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The tool inventory reported by the init frame.
    pub fn tools(&self) -> &[String] {
        &self.tools
    }

    /// The current agent-state hint.
    pub fn agent_state(&self) -> AgentState {
        self.state
    }

    /// Paths touched by mutating file tools so far.
    pub fn touched_paths(&self) -> &[String] {
        &self.touched
    }

    /// The most recent completed turn.
    pub fn last_turn(&self) -> Option<&TurnReport> {
        self.last_turn.as_ref()
    }

    /// The uuid of the most recent assistant message, when the CLI named it.
    pub fn last_assistant_uuid(&self) -> Option<&str> {
        self.last_assistant_uuid.as_deref()
    }

    fn on_system(&mut self, frame: SystemFrame) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        // Status, task and child frames can still name the previous session.
        // Only a root init announces a change of conversation.
        if frame.subtype == "init" {
            if frame.agent_id.is_some() || frame.parent_tool_use_id.is_some() {
                return events;
            }
            if let Some(id) = frame.session_id {
                if !crate::native_session_id(&id) || self.retired_sessions.contains(&id) {
                    return events;
                }
                if self.session_id.as_ref() != Some(&id) {
                    if let Some(previous) = self.session_id.replace(id.clone()) {
                        // Inventory can introduce a command without a start.
                        for task in self.background.task_ids() {
                            self.task_runs
                                .entry(task.clone())
                                .or_default()
                                .session
                                .get_or_insert_with(|| previous.clone());
                        }
                        self.retired_sessions.insert(previous);
                        events.push(HarnessEvent::SessionChanged {
                            session_id: id.clone(),
                        });
                    }
                    self.subagents.set_session(&id);
                }
            }
        }
        if let Some(model) = frame.model {
            self.model = Some(model);
        }
        if !frame.tools.is_empty() {
            self.tools = frame.tools;
        }
        if let Some(mode) = frame.permission_mode.filter(|mode| !mode.is_empty()) {
            self.permission_mode = Some(mode);
        }

        // A request at work that raised nothing else is still proof of life
        // for the turn's request window. A subagent's `task_*` report is the
        // subagent's, not the request's (ADR-201, as t3code reads it).
        let heartbeat = matches!(
            frame.subtype.as_str(),
            "status" | "thinking_tokens" | "compact_boundary"
        );
        match frame.subtype.as_str() {
            "init" => {
                if let Some(version) = frame.claude_code_version.as_deref() {
                    self.cost.note_cli_version(version);
                }
                if !self.started
                    && let Some(session_id) = self.session_id.clone()
                {
                    self.started = true;
                    self.state = AgentState::Idle;
                    events.push(HarnessEvent::SessionStarted { session_id });
                }
            }
            "status" => {
                if frame.status.as_deref() == Some("requesting") {
                    self.state = AgentState::Thinking;
                }
                // A compaction is a request of its own whose stream the CLI
                // does not forward: it is held open until the status moves on
                // (ADR-201).
                if frame.status.as_deref() == Some("compacting") {
                    events.extend(self.reasoning.open(COMPACTING));
                    // Its trigger is on the boundary; the daemon knows a
                    // `/compact` it sent (ADR-245).
                    events.push(HarnessEvent::Compaction {
                        trigger: rein_protocol::CompactionTrigger::Auto,
                        phase: rein_protocol::CompactionStatus::Running,
                        pre_tokens: None,
                        post_tokens: None,
                        native_summary: None,
                        error: None,
                    });
                } else {
                    events.extend(self.reasoning.close(COMPACTING));
                }
                if frame.compact_result.as_deref() == Some("failed") {
                    events.push(HarnessEvent::Compaction {
                        trigger: rein_protocol::CompactionTrigger::Auto,
                        phase: rein_protocol::CompactionStatus::Failed,
                        pre_tokens: None,
                        post_tokens: None,
                        native_summary: None,
                        error: Some(
                            frame
                                .compact_error
                                .as_ref()
                                .and_then(|error| match error {
                                    Value::String(text) => Some(text.clone()),
                                    Value::Null => None,
                                    other => other
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned),
                                })
                                .filter(|text| !text.trim().is_empty())
                                .unwrap_or_else(|| {
                                    "Claude Code could not compact the conversation".into()
                                }),
                        ),
                    });
                }
            }
            "thinking_tokens" => {
                self.state = AgentState::Thinking;
            }
            "compact_boundary" => {
                events.extend(self.reasoning.close(COMPACTING));
                events.extend(self.on_compaction(frame.compact_metadata.as_ref()));
            }
            "informational" => {
                if let Some(report) = frame.content.as_deref().and_then(super::goal::from_system) {
                    self.note_goal_report(&report);
                    events.push(HarnessEvent::Goal { report });
                } else {
                    // A blocked prompt, a restricted model or another warning
                    // the CLI shows the person. A Stop hook's own message
                    // comes after every turn, so it only counts when it
                    // stopped something.
                    let content = frame.content.as_deref().unwrap_or_default().trim();
                    let level = text_value(&frame.level);
                    let passive = level == Some("notice")
                        && content.starts_with("Stop says: ")
                        && !matches!(frame.prevent_continuation, Some(Value::Bool(true)));
                    if level.is_some_and(|level| level != "info") && !passive {
                        events.extend(notice(content));
                    }
                    if let Some(restriction) = &frame.model_restriction {
                        events.extend(self.follow_model(
                            restriction["requested_model"].as_str(),
                            restriction["effective_model"].as_str(),
                        ));
                    }
                }
            }
            // A safeguard moved the session to another model. `local` is one
            // side request's fallback; the session keeps its model.
            "model_refusal_fallback" => {
                if text_value(&frame.scope) != Some("local") {
                    events.extend(notice(frame.content.as_deref().unwrap_or_default()));
                    events.extend(self.follow_model(
                        text_value(&frame.original_model),
                        text_value(&frame.fallback_model),
                    ));
                }
            }
            "permission_denied" => {
                // A refused tool is the tool call's own outcome: its row reads
                // Denied with the CLI's reason as output. It is not a failed
                // turn, and a subagent's refusal is the subagent's to handle
                // (ADR-155), so no error row is raised for it.
                tracing::debug!(
                    target: "rein_harness::claude",
                    tool = frame.tool_name.as_deref().unwrap_or("tool"),
                    subagent = frame.agent_id.as_deref().unwrap_or("-"),
                    "claude denied a tool: {}",
                    frame.message.as_deref().unwrap_or_default()
                );
                if let Some(tool_use_id) = frame.tool_use_id {
                    self.denied_tools.insert(tool_use_id, ());
                }
            }
            "api_retry" => {
                // A retry that succeeds is not a failure, so no row is raised:
                // the daemon shows it on the turn and restarts the turn's
                // request window with the retry's delay (ADR-201).
                let retry = ApiRetry {
                    attempt: frame.attempt.unwrap_or(0),
                    max_retries: frame.max_retries.unwrap_or(0),
                    retry_delay_ms: frame.retry_delay_ms.unwrap_or(0),
                    error_status: frame
                        .error_status
                        .and_then(|status| u16::try_from(status).ok()),
                    error: frame
                        .error
                        .as_ref()
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                };
                tracing::info!(
                    target: "rein_harness::claude",
                    attempt = retry.attempt,
                    max_retries = retry.max_retries,
                    retry_delay_ms = retry.retry_delay_ms,
                    status = retry.error_status,
                    error = retry.error.as_deref().unwrap_or("-"),
                    "Claude is retrying an API request"
                );
                // The request it retries is dead, so a thinking block or a
                // compaction it had open ends here, ahead of the retry. A
                // retried request that hangs before its stream starts must
                // not stay held (ADR-201).
                self.thinking_index = None;
                events.extend(self.reasoning.close_all());
                events.push(api_retry_event(&retry));
                self.api_retry = Some(retry);
            }
            _ => {}
        }
        if heartbeat && events.is_empty() {
            events.extend(self.progress.tick());
        }
        events
    }

    /// The CLI moved from model `from` to `to` by itself. Reported only when
    /// `from` is the session's model (or neither is known), so another
    /// request's model never renames the thread's.
    fn follow_model(&mut self, from: Option<&str>, to: Option<&str>) -> Option<HarnessEvent> {
        let base = |model: &str| model.trim().trim_end_matches("[1m]").to_ascii_lowercase();
        let (from, to) = (base(from?), to?.trim());
        // `init` may already name the model the CLI settled on.
        let ours = self
            .model
            .as_deref()
            .map(base)
            .is_none_or(|model| model == from || model == base(to));
        if to.is_empty() || !ours || from == base(to) {
            return None;
        }
        self.model = Some(to.to_owned());
        Some(HarnessEvent::ModelSwitched {
            model: to.to_owned(),
        })
    }

    /// Answers a control request rein has no card for, so the CLI never
    /// waits on it (t3code #33575). An MCP elicitation is cancelled ("the
    /// person dismissed it"), as the MCP spec has a host do; anything else is
    /// refused with an error, as the SDK refuses what it does not handle.
    fn answer_unhandled_control(&mut self, request_id: &str, subtype: &str) {
        tracing::debug!(
            target: "rein_harness::claude",
            subtype,
            "answered a Claude control request rein does not show"
        );
        let response = if subtype == "elicitation" {
            serde_json::json!({
                "subtype": "success",
                "request_id": request_id,
                "response": { "action": "cancel" },
            })
        } else {
            let name = if subtype.is_empty() {
                "unnamed"
            } else {
                subtype
            };
            serde_json::json!({
                "subtype": "error",
                "request_id": request_id,
                "error": format!("rein does not handle the {name} control request"),
            })
        };
        self.auto_answers.push(serde_json::json!({
            "type": "control_response",
            "response": response,
        }));
    }

    /// A later frame may supply a missing reset or extend the wait.
    /// Relative cooldowns are in whole seconds. Ignore subsecond drift when
    /// the assistant and result repeat the same delay.
    fn note_limit(&mut self, reset_at: Option<DateTime<Utc>>) -> Option<HarnessEvent> {
        if self.limit_seen {
            let next = reset_at?;
            if self
                .limit_reset
                .is_some_and(|previous| (next - previous).num_seconds() < 1)
            {
                return None;
            }
        }
        self.limit_seen = true;
        self.limit_reset = reset_at;
        self.state = AgentState::RateLimited;
        Some(HarnessEvent::LimitHit {
            reset_at,
            auto_resume: reset_at.is_some(),
        })
    }

    /// A permission prompt from the CLI (`--permission-prompt-tool stdio`).
    ///
    /// The root agent and every subagent, foreground or background, ask
    /// here; `agent_id` names the subagent (probed against 2.1.346). The CLI
    /// waits for the `control_response` with the same `request_id`, so the
    /// subagent blocks until the person answers on the parent thread's card.
    fn on_control_request(&mut self, frame: ControlRequestFrame) -> Vec<HarnessEvent> {
        let request = frame.request;
        let subtype = request
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if subtype != "can_use_tool" {
            self.answer_unhandled_control(&frame.request_id, subtype);
            return Vec::new();
        }
        let request_id = frame.request_id;
        let tool_name = request
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_owned();
        let display = request
            .get("display_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(&tool_name)
            .to_owned();
        let input = request.get("input").cloned().unwrap_or(Value::Null);
        let agent = request
            .get("agent_id")
            .and_then(Value::as_str)
            .filter(|agent| !agent.is_empty())
            .map(str::to_owned);
        // Entering plan mode only narrows what the agent may do; it is allowed
        // as T3 Code allows it (2.1.346 does not even ask for it).
        if tool_name == ENTER_PLAN_TOOL {
            self.auto_answers.push(serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": { "behavior": "allow", "updatedInput": input },
                },
            }));
            return Vec::new();
        }
        let kind = permission_kind(&tool_name);

        // Plan mode keeps the workspace as it is until the plan is approved:
        // a file change is refused here, without a card (ADR-155).
        if kind == ApprovalKind::FileChange && self.permission_mode.as_deref() == Some("plan") {
            self.auto_answers.push(serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": {
                        "behavior": "deny",
                        "message": "Plan mode is on, so files cannot be changed yet. Finish the plan; the person switches modes when they approve it.",
                    },
                },
            }));
            return Vec::new();
        }

        let mut grant = None;
        let (prompt, options, questions) = match tool_name.as_str() {
            ASK_TOOL => {
                let questions = ask_questions(&input);
                let options = match questions.as_slice() {
                    // One question: its suggestions are the card's buttons.
                    // Each button's id is its place too, for the same
                    // reason as the question's.
                    [only] if !only.multi_select => only
                        .options
                        .iter()
                        .enumerate()
                        .map(|(index, option)| ApprovalOption {
                            id: option_id(&only.id, index),
                            label: option.label.clone(),
                            decision: None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                (questions_prompt(&questions), options, questions)
            }
            EXIT_PLAN_TOOL => (plan_text(&input), Vec::new(), Vec::new()),
            _ => {
                grant = grant::offer(&tool_name, &input, &request);
                (
                    permission_prompt(&display, &tool_name, &input, &request),
                    grant.iter().map(SessionGrant::option).collect(),
                    Vec::new(),
                )
            }
        };
        self.permissions.insert(
            request_id.clone(),
            PermissionAsk {
                tool: tool_name.clone(),
                input,
                agent: agent.clone(),
                grant,
            },
        );
        let mut events = Vec::new();
        if let Some(agent) = agent.as_deref()
            && let Some(event) = self.subagents.note_waiting(agent, true)
        {
            events.push(event);
        }
        self.state = AgentState::AwaitingApproval;
        events.push(HarnessEvent::ApprovalRequested {
            approval_id: request_id,
            kind,
            prompt,
            options,
            native_subagent: agent.filter(|agent| self.subagents.knows(agent)),
            questions,
        });
        events
    }

    /// The CLI withdrew a prompt (a Stop, or the subagent was stopped).
    fn on_control_cancel(&mut self, request_id: &str) -> Vec<HarnessEvent> {
        if !self.permissions.contains_key(request_id) {
            return Vec::new();
        }
        let mut events = self.permission_answered(request_id);
        events.push(HarnessEvent::ApprovalWithdrawn {
            approval_id: request_id.to_owned(),
        });
        events
    }

    fn on_stream_event(&mut self, frame: StreamEventFrame) -> Vec<HarnessEvent> {
        // Subagent output is forwarded only with `--forward-subagent-text`; if
        // it ever appears, keep it out of the parent's text item.
        if frame.parent_tool_use_id.is_some() {
            return Vec::new();
        }

        let mut events = Vec::new();
        match frame.event.kind.as_str() {
            "message_start" => {
                // A new request: no thinking block of the last one is open.
                self.thinking_index = None;
                events.extend(self.reasoning.close(THINKING));
                self.partial_text = false;
                self.state = AgentState::Thinking;
                // A new request: its counters start from zero, and it
                // measures the context as it is after any compaction.
                self.request_usage = None;
                self.request_message_id = frame
                    .event
                    .message
                    .as_ref()
                    .and_then(|message| message.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.request_streamed = true;
                self.context_frozen = false;
                if let Some(usage) = frame
                    .event
                    .message
                    .as_ref()
                    .and_then(|message| message.get("usage"))
                {
                    events.extend(self.on_request_usage(usage));
                }
            }
            "message_delta" => {
                if let Some(usage) = frame.event.usage.as_ref() {
                    events.extend(self.on_request_usage(usage));
                }
            }
            "content_block_start" => {
                // A thinking block, shown or not, may stream nothing for a long
                // time (omitted or redacted thinking sends only a signature at
                // its end): the turn's request window is held until it stops
                // (ADR-201).
                if let Some(block) = frame.event.content_block.as_ref()
                    && matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("thinking" | "redacted_thinking")
                    )
                {
                    self.state = AgentState::Thinking;
                    self.thinking_index = frame.event.index;
                    events.extend(self.reasoning.open(THINKING));
                }
                if let Some(block) = frame.event.content_block
                    && block.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(name) = block.get("name").and_then(Value::as_str)
                {
                    self.state = state_for_tool(name);
                    // Announce the call where it starts in the stream: text the
                    // model writes after it then becomes a message of its own
                    // below the call. The whole assistant frame fills in its
                    // input later, as an update to this same call.
                    if let Some(id) = block.get("id").and_then(Value::as_str)
                        && !self.tool_calls.contains_key(id)
                    {
                        let started_at = Utc::now();
                        let summary = tool_summary(name, None);
                        self.tool_calls.insert(
                            id.to_string(),
                            ToolMeta {
                                name: name.to_string(),
                                summary: summary.clone(),
                                input: None,
                                started_at,
                            },
                        );
                        events.push(HarnessEvent::ToolCall {
                            tool_call: ToolCall {
                                tool_call_id: id.to_string(),
                                name: name.to_string(),
                                status: ToolCallStatus::Running,
                                summary,
                                input: None,
                                output: None,
                                started_at,
                                completed_at: None,
                                stats: None,
                                is_command: None,
                                mcp_app: None,
                            },
                        });
                    }
                }
            }
            "content_block_delta" => {
                if let Some(delta) = frame.event.delta {
                    match delta.kind.as_deref() {
                        Some("text_delta") => {
                            if let Some(text) = delta.text
                                && !text.is_empty()
                            {
                                self.partial_text = true;
                                self.answered = true;
                                self.state = AgentState::Thinking;
                                events.push(HarnessEvent::TextDelta { text });
                            }
                        }
                        Some("thinking_delta") => {
                            self.state = AgentState::Thinking;
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                if self.reasoning.is_open(THINKING) && self.thinking_index == frame.event.index {
                    self.thinking_index = None;
                    events.extend(self.reasoning.close(THINKING));
                }
            }
            "message_stop" => {
                self.thinking_index = None;
                events.extend(self.reasoning.close(THINKING));
            }
            _ => {}
        }
        // Every root frame of the request that raised nothing else (a
        // thinking or signature delta, a block's end, a tool's input) is the
        // request at work: proof of life for the turn's request window,
        // throttled (ADR-201).
        if events.is_empty() {
            events.extend(self.progress.tick());
        }
        events
    }

    fn on_assistant(&mut self, frame: AssistantFrame) -> Vec<HarnessEvent> {
        if frame.parent_tool_use_id.is_some() {
            return Vec::new();
        }

        // The CLI marks an API failure structurally (`error`,
        // `api_error_status`), usually on a `<synthetic>` message; either way
        // the frame is the CLI's report, not model output (t3code #10321).
        let api_error = frame
            .error
            .as_ref()
            .and_then(Value::as_str)
            .filter(|error| !error.is_empty())
            .map(str::to_owned);
        let synthetic = frame.message.model.as_deref() == Some("<synthetic>")
            || api_error.is_some()
            || matches!(frame.api_error_status, Some(400..=599));
        if !synthetic {
            self.answered = true;
        }
        if !synthetic && let Some(uuid) = frame.uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
            self.last_assistant_uuid = Some(uuid.to_string());
        }
        // Counters are diffed only within one request's message: a frame for
        // another message (the next request, when no stream events announced
        // it) starts from zero, or its tokens would be undercounted against
        // the previous request's.
        if !synthetic
            && let Some(id) = frame.message.id.as_deref()
            && self.request_message_id.as_deref() != Some(id)
        {
            self.request_usage = None;
            self.request_message_id = Some(id.to_owned());
        }
        let blocks = frame.message.content;
        let mut events = Vec::new();
        // Without partial messages the assistant frame is the only place a
        // request's counters appear before the result. With them it still
        // fills a prompt count the stream left out.
        let missing_prompt = self.request_usage.is_none_or(|usage| usage.prompt() == 0);
        if (!self.request_streamed || missing_prompt)
            && let Some(usage) = frame.message.usage.as_ref()
        {
            events.extend(self.on_request_usage(usage));
        }

        if synthetic {
            // A synthetic message is the CLI reporting a transport or quota
            // error, not model output. Never surface it as assistant text.
            let text = blocks
                .iter()
                .filter_map(block_text)
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim();
            if api_error.as_deref() == Some("authentication_failed") {
                // An expired login: say where to sign in, once, and do not
                // offer it as a retry. The result that follows only settles.
                self.auth_failed = true;
                if !self.error_seen {
                    self.error_seen = true;
                    self.state = AgentState::Error;
                    events.push(HarnessEvent::Error {
                        message: SIGN_IN_MESSAGE.to_owned(),
                        retryable: false,
                    });
                }
                return events;
            }
            if api_error.as_deref() == Some("rate_limit") || frame.api_error_status == Some(429) {
                let info = frame
                    .api_error_params
                    .and_then(|mut params| params.get_mut("rate_limit_info").map(Value::take))
                    .and_then(|info| serde_json::from_value::<RateLimitInfo>(info).ok());
                if info.as_ref().is_some_and(RateLimitInfo::overage_allowed) {
                    self.pending_limit = None;
                    return events;
                }
                // A 429 is a limit even when its text never says "limit"
                // (a gateway's cooldown, t3code #25438).
                let structured = info
                    .as_ref()
                    .and_then(|info| info.resets_at.as_ref())
                    .and_then(epoch_value_to_utc);
                let pending = self.pending_limit.get_or_insert_default();
                pending.reset_at = pending
                    .reset_at
                    .max(structured)
                    .max(limit::parse_reset_time(text, Utc::now()));
                return events;
            }
            if text.is_empty() {
                return events;
            }
            // `/goal` answers with a synthetic reply too; it is the goal
            // changing, not an error (ADR-144).
            if let Some(report) = super::goal::from_reply(text) {
                self.note_goal_report(&report);
                events.push(HarnessEvent::Goal { report });
                return events;
            }
            if let Some(signal) = limit::detect_limit(text, Utc::now()) {
                let pending = self.pending_limit.get_or_insert_default();
                pending.reset_at = pending.reset_at.max(signal.reset_at);
            } else if !self.error_seen {
                self.error_seen = true;
                self.state = AgentState::Error;
                events.push(HarnessEvent::Error {
                    message: text.to_string(),
                    retryable: true,
                });
            }
            return events;
        }

        self.pending_limit = None;
        for block in &blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    // With `--include-partial-messages` the text was already
                    // delivered as deltas; re-emitting it would duplicate the
                    // item in the thread.
                    if self.partial_text {
                        continue;
                    }
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        events.push(HarnessEvent::TextDelta {
                            text: text.to_string(),
                        });
                    }
                }
                Some("tool_use") => {
                    let Some(tool_use_id) = block.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let input = block.get("input").cloned();
                    let summary = tool_summary(&name, input.as_ref());
                    // A call the stream already announced keeps when it began.
                    let started_at = self
                        .tool_calls
                        .get(tool_use_id)
                        .map_or_else(Utc::now, |meta| meta.started_at);

                    for path in tool_paths(&name, input.as_ref()) {
                        if self.touched.len() < TOUCHED_PATH_LIMIT && !self.touched.contains(&path)
                        {
                            self.touched.push(path);
                        }
                    }
                    self.state = state_for_tool(&name);
                    self.tool_calls.insert(
                        tool_use_id.to_string(),
                        ToolMeta {
                            name: name.clone(),
                            summary: summary.clone(),
                            input: input.clone(),
                            started_at,
                        },
                    );
                    events.push(HarnessEvent::ToolCall {
                        tool_call: ToolCall {
                            tool_call_id: tool_use_id.to_string(),
                            name,
                            status: ToolCallStatus::Running,
                            summary,
                            input,
                            output: None,
                            started_at,
                            completed_at: None,
                            stats: None,
                            is_command: None,
                            mcp_app: None,
                        },
                    });
                }
                _ => {}
            }
        }

        self.partial_text = false;
        self.request_streamed = false;
        events
    }

    /// Reports what one request's counters add to the turn and how full the
    /// context is now. Each request is reported as it streams, so the turn's
    /// tokens move before the result arrives.
    fn on_request_usage(&mut self, usage: &Value) -> Vec<HarnessEvent> {
        let before = self.request_usage.unwrap_or_default();
        let now = RequestUsage::read(usage, before);
        self.request_usage = Some(now);
        let mut events = Vec::new();
        let added = now.added_since(before);
        if added.total_tokens() > 0 {
            self.turn_usage_streamed = true;
            events.push(HarnessEvent::Usage { usage: added });
        }
        // Only a request that names its prompt measures the context: one that
        // reports output alone would read as a nearly empty conversation.
        let used = now.context();
        if now.prompt() > 0
            && !self.context_frozen
            && self.context != Some((used, crate::ContextSource::Request))
        {
            self.context = Some((used, crate::ContextSource::Request));
            events.push(HarnessEvent::ContextUsage {
                used_tokens: used,
                window: None,
                source: crate::ContextSource::Request,
            });
        }
        events
    }

    /// A compaction replaced the conversation with a summary of
    /// `post_tokens`; that is how full the context is now.
    fn on_compaction(&mut self, metadata: Option<&Value>) -> Vec<HarnessEvent> {
        // The record waits for the summary line behind the boundary.
        let counter_at = |key: &str| {
            metadata
                .and_then(|metadata| metadata.get(key))
                .and_then(counter)
                .filter(|tokens| *tokens > 0)
        };
        self.pending_compaction = Some(PendingCompaction {
            trigger: match metadata
                .and_then(|metadata| metadata.get("trigger"))
                .and_then(Value::as_str)
            {
                Some("manual") => rein_protocol::CompactionTrigger::Manual,
                _ => rein_protocol::CompactionTrigger::Auto,
            },
            pre_tokens: counter_at("pre_tokens"),
            post_tokens: counter_at("post_tokens"),
            anchor: metadata
                .and_then(|metadata| metadata.pointer("/preserved_segment/anchor_uuid"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
        let Some(post) = metadata
            .and_then(|metadata| metadata.get("post_tokens"))
            .and_then(counter)
            .filter(|post| *post > 0)
        else {
            return Vec::new();
        };
        self.context = Some((post, crate::ContextSource::Compaction));
        self.context_frozen = true;
        vec![HarnessEvent::ContextUsage {
            used_tokens: post,
            window: None,
            source: crate::ContextSource::Compaction,
        }]
    }

    /// The context window of the model that did the turn's work, from the
    /// result's per-model report: the session's model when it is named there,
    /// else the model that wrote the most.
    fn result_window(&self, models: &serde_json::Map<String, Value>) -> Option<u64> {
        let window = |entry: &Value| entry.get("contextWindow").and_then(counter);
        self.model
            .as_deref()
            .and_then(|model| models.get(model))
            .and_then(window)
            .or_else(|| {
                models
                    .values()
                    .max_by_key(|entry| entry.get("outputTokens").and_then(counter).unwrap_or(0))
                    .and_then(window)
            })
            .filter(|window| *window > 0)
    }

    fn on_user(&mut self, frame: UserFrame) -> Vec<HarnessEvent> {
        if frame.parent_tool_use_id.is_some() {
            return Vec::new();
        }

        // The goal's Stop hook found it unmet and keeps the agent working
        // (ADR-144).
        if frame.is_synthetic && !frame.is_replay {
            let text = match &frame.message.content {
                Value::String(text) => text.clone(),
                Value::Array(blocks) => blocks.iter().filter_map(block_text).collect(),
                _ => String::new(),
            };
            if let Some(report) =
                super::goal::from_hook_feedback(&text, self.goal_objective.as_deref())
            {
                return vec![HarnessEvent::Goal { report }];
            }
        }
        let blocks = match frame.message.content {
            Value::Array(blocks) => blocks,
            Value::Null => return Vec::new(),
            other => vec![other],
        };

        let mut events = Vec::new();
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tool_use_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Claude cuts a very long output itself; what the command printed
            // can still stand in the structured result.
            let command = self
                .tool_calls
                .get(tool_use_id)
                .is_some_and(|meta| matches!(meta.name.as_str(), "Bash" | "PowerShell"));
            let output = output_text(block.get("content")).map(|text| match command {
                true => {
                    crate::command_output::preview(&text, frame.tool_use_result["stdout"].as_str())
                }
                false => truncate_chars(&text, OUTPUT_PREVIEW_CHARS),
            });
            let full_output = full_output_text(block.get("content"));
            let auto_denied = output
                .as_deref()
                .is_some_and(|text| text.to_ascii_lowercase().contains("requested permissions"));
            let denied = self.denied_tools.remove(tool_use_id).is_some() || auto_denied;
            let status = if denied {
                ToolCallStatus::Denied
            } else if is_error {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            };
            let completed_at = Utc::now();
            let meta = self.tool_calls.remove(tool_use_id).unwrap_or(ToolMeta {
                name: "tool".into(),
                summary: String::new(),
                input: None,
                started_at: completed_at,
            });

            self.state = AgentState::Thinking;
            let structured = (!frame.tool_use_result.is_null()).then_some(&frame.tool_use_result);
            let stats = (status == ToolCallStatus::Completed)
                .then(|| {
                    crate::stats::derive(
                        &meta.name,
                        meta.input.as_ref(),
                        full_output.as_deref(),
                        structured,
                    )
                })
                .flatten();
            events.push(HarnessEvent::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: tool_use_id.to_string(),
                    name: meta.name,
                    status,
                    summary: meta.summary,
                    input: meta.input,
                    output,
                    started_at: meta.started_at,
                    completed_at: Some(completed_at),
                    stats,
                    is_command: None,
                    mcp_app: None,
                },
            });
        }
        events
    }

    fn on_result(&mut self, frame: ResultFrame) -> Vec<HarnessEvent> {
        // The turn's end closes whatever reasoning was open. The edge is sent
        // too: a provider-started turn can end inside rein's turn (ADR-078),
        // so the daemon must not rely on the turn boundary to drop a hold.
        self.thinking_index = None;
        let closed = self.reasoning.close_all();
        let context_full = matches!(
            frame.terminal_reason.as_deref(),
            Some("prompt_too_long" | "blocking_limit")
        );
        // The CLI can tag an API failure `success` with `is_error: false` and
        // say so only in `terminal_reason` or `api_error_status` (t3code
        // #10321); an `error_*` subtype is a failure whatever its flag says.
        let api_failed = frame.terminal_reason.as_deref() == Some("api_error");
        let status = frame.api_error_status;
        // The session applies a pending Stop to the completion. A cancellation
        // is not a diagnostic, even when the SDK includes an exception stack.
        let aborted = matches!(
            frame.terminal_reason.as_deref(),
            Some("aborted_streaming" | "aborted_tools")
        );
        let is_error = frame.is_error
            || aborted
            || context_full
            || api_failed
            || matches!(status, Some(429 | 529))
            || frame
                .subtype
                .as_deref()
                .is_some_and(|subtype| subtype.starts_with("error"));
        // `total_cost_usd` is the process's running total; this turn cost
        // what it added. An unknown share is 0, which the meter prices from
        // the turn's tokens.
        let cost_micros = self.cost.turn_cost(frame.total_cost_usd).unwrap_or(0);
        let usage = frame
            .usage
            .as_ref()
            .map(|raw| map_usage(raw, cost_micros, frame.duration_ms))
            .unwrap_or_else(|| Usage {
                duration_ms: frame.duration_ms,
                cost_micros,
                ..Usage::default()
            });

        let mut events: Vec<HarnessEvent> = closed.into_iter().collect();
        // A `--resume` whose conversation is gone can be answered with an
        // error result naming the session (t3code #37610). It is reported
        // ahead of the failure, so the daemon continues the turn on a fresh
        // session with the thread's history instead of failing it (ADR-200).
        // Only a resumed process that has not answered yet can be refused
        // that way: the same words later in a live session would otherwise
        // send a turn the model already ran a second time.
        if is_error
            && self.resumed
            && !self.answered
            && let Some(gone) = frame
                .errors
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|error| error.starts_with(super::CONVERSATION_NOT_FOUND))
        {
            events.push(HarnessEvent::ResumeGone {
                message: truncate_chars(gone, OUTPUT_PREVIEW_CHARS),
            });
        }
        let pending = self
            .pending_limit
            .take()
            .filter(|_| !self.error_seen && !context_full);
        let cancelled =
            !api_failed && !matches!(status, Some(400..=599)) && reports_cancellation(&frame);
        if is_error && !aborted && !cancelled {
            // Display only the actionable line. Either original field can
            // carry the cooldown, including a later line of a gateway error.
            let result = frame.result.as_deref().unwrap_or_default().trim();
            let listed = first_listed_error(&frame.errors);
            let text = listed
                .and_then(|entry| entry.lines().next())
                .unwrap_or(result);
            let now = Utc::now();
            let limit = [Some(result), listed]
                .into_iter()
                .flatten()
                .filter_map(|raw| {
                    if status == Some(429) || pending.is_some() {
                        Some(limit::parse_reset_time(raw, now))
                    } else {
                        limit::detect_limit(raw, now).map(|signal| signal.reset_at)
                    }
                })
                .chain(pending.as_ref().map(|limit| limit.reset_at))
                .max();
            if let Some(reset_at) = limit {
                events.extend(self.note_limit(reset_at));
            } else if !self.error_seen && !self.limit_seen {
                let reason = if !text.is_empty() {
                    Some((truncate_chars(text, OUTPUT_PREVIEW_CHARS), true))
                } else if context_full {
                    Some(("Context window exceeded".to_owned(), true))
                } else if self.auth_failed {
                    Some((SIGN_IN_MESSAGE.to_owned(), false))
                } else if status == Some(529) {
                    Some((OVERLOADED_MESSAGE.to_owned(), true))
                } else if api_failed {
                    Some((API_ERRORS_MESSAGE.to_owned(), true))
                } else {
                    None
                };
                if let Some((message, retryable)) = reason {
                    events.push(HarnessEvent::Error { message, retryable });
                }
            }
        }

        self.last_turn = Some(TurnReport {
            num_turns: frame.num_turns,
            duration_ms: frame.duration_ms,
            duration_api_ms: frame.duration_api_ms,
            cost_micros,
            is_error,
            stop_reason: frame.stop_reason,
            subtype: frame.subtype,
        });
        self.state = if is_error {
            if self.limit_seen {
                AgentState::RateLimited
            } else {
                AgentState::Error
            }
        } else {
            AgentState::Done
        };

        // Tokens already reported request by request are not reported again;
        // the completion still carries the exact total, which replaces them.
        if !self.turn_usage_streamed && (usage.total_tokens() > 0 || usage.cost_micros > 0) {
            events.push(HarnessEvent::Usage {
                usage: usage.clone(),
            });
        }
        let window = frame
            .model_usage
            .as_ref()
            .and_then(|models| self.result_window(models));
        if let Some((used, source)) = self.context
            && window.is_some()
        {
            events.push(HarnessEvent::ContextUsage {
                used_tokens: used,
                window,
                source,
            });
        }
        events.push(HarnessEvent::TurnCompleted {
            status: if is_error {
                TurnStatus::Failed
            } else {
                TurnStatus::Completed
            },
            usage,
        });

        // The next user message starts a new turn.
        self.answered = true;
        self.limit_seen = false;
        self.limit_reset = None;
        self.error_seen = false;
        self.auth_failed = false;
        self.api_retry = None;
        self.partial_text = false;
        self.request_usage = None;
        self.request_message_id = None;
        self.request_streamed = false;
        self.turn_usage_streamed = false;
        events
    }

    fn on_rate_limit(&mut self, frame: RateLimitFrame) -> Vec<HarnessEvent> {
        let info = frame.rate_limit_info;
        let status = info.status.to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "" | "allowed" | "allowed_warning" | "ok" | "normal"
        ) {
            return Vec::new();
        }
        // A plan window that is used up while extra usage pays for the turn
        // does not stop it: the turn keeps answering, and only its result
        // can fail it (t3code #10321). The CLI has used three spellings.
        if info.overage_allowed() {
            tracing::debug!(
                target: "rein_harness::claude",
                window = info.rate_limit_type.as_deref().unwrap_or("-"),
                "a Claude window is used up; the turn runs on extra usage"
            );
            return Vec::new();
        }
        let reset_at = info.resets_at.as_ref().and_then(epoch_value_to_utc);
        self.note_limit(reset_at).into_iter().collect()
    }
}

fn short_tool_name(name: &str) -> String {
    name.rsplit("__")
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase()
}

fn block_text(block: &Value) -> Option<String> {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
        Some("image") => Some("[image]".into()),
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// The whole result text, untruncated: counting matches from the 4 KB preview
/// would undercount a long result list.
fn full_output_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .filter_map(block_text)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        other => Some(other.to_string()),
    }
}

/// [`full_output_text`], trimmed; `None` when it is blank.
fn output_text(content: Option<&Value>) -> Option<String> {
    let text = full_output_text(content)?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn map_usage(raw: &UsageRaw, cost_micros: u64, duration_ms: u64) -> Usage {
    let cache_read = raw.cache_read_input_tokens;
    let cache_creation = raw.cache_creation_input_tokens;
    Usage {
        // `Usage::input_tokens` is documented as including cached input, while
        // the Anthropic usage object reports those separately.
        input_tokens: raw
            .input_tokens
            .saturating_add(cache_read)
            .saturating_add(cache_creation),
        output_tokens: raw.output_tokens,
        cached_input_tokens: cache_read,
        cache_write_tokens: cache_creation,
        cost_micros,
        duration_ms,
        ..Usage::default()
    }
}

fn epoch_value_to_utc(value: &Value) -> Option<DateTime<Utc>> {
    let epoch = match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }?;
    if epoch.unsigned_abs() > 100_000_000_000 {
        Utc.timestamp_millis_opt(epoch).single()
    } else {
        Utc.timestamp_opt(epoch, 0).single()
    }
}

/// One of the CLI's own notices as a row, unless it says nothing.
fn notice(content: &str) -> Option<HarnessEvent> {
    let content = content.trim();
    (!content.is_empty()).then(|| HarnessEvent::Notice {
        message: truncate_chars(content, OUTPUT_PREVIEW_CHARS),
    })
}

fn text_value(value: &Option<Value>) -> Option<&str> {
    value.as_ref().and_then(Value::as_str)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Frame {
    #[serde(rename = "system")]
    System(Box<SystemFrame>),
    #[serde(rename = "stream_event")]
    StreamEvent(StreamEventFrame),
    #[serde(rename = "assistant")]
    Assistant(AssistantFrame),
    #[serde(rename = "user")]
    User(UserFrame),
    #[serde(rename = "result")]
    Result(ResultFrame),
    #[serde(rename = "rate_limit_event")]
    RateLimit(RateLimitFrame),
    /// The predicted next prompt, written after a turn's `result` when the
    /// CLI runs with `--prompt-suggestions` (ADR-143).
    #[serde(rename = "prompt_suggestion")]
    PromptSuggestion(PromptSuggestionFrame),
    #[serde(rename = "control_response")]
    ControlResponse,
    #[serde(rename = "control_request")]
    ControlRequest(ControlRequestFrame),
    #[serde(rename = "control_cancel_request")]
    ControlCancel(ControlCancelFrame),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct ControlRequestFrame {
    request_id: String,
    #[serde(default)]
    request: Value,
}

#[derive(Debug, Deserialize)]
struct ControlCancelFrame {
    request_id: String,
}

/// The tool Claude asks the person questions with (ADR-156).
pub(crate) const ASK_TOOL: &str = "AskUserQuestion";
/// The tool Claude presents a finished plan with (ADR-156).
pub(crate) const EXIT_PLAN_TOOL: &str = "ExitPlanMode";
/// The tool Claude enters plan mode with by itself.
const ENTER_PLAN_TOOL: &str = "EnterPlanMode";

/// The most questions one `AskUserQuestion` card shows.
const MAX_QUESTIONS: usize = 8;
/// The most suggested answers one question shows.
const MAX_QUESTION_OPTIONS: usize = 16;

/// Reads `AskUserQuestion`'s questions (probed against 2.1.346:
/// `{questions: [{question, header, options: [{label, description}],
/// multiSelect}]}`), as the card shows them.
fn ask_questions(input: &Value) -> Vec<rein_protocol::ApprovalQuestion> {
    ask_questions_keyed(input)
        .into_iter()
        .map(|(_, question)| question)
        .collect()
}

/// The id the card gives the question at `index`: an opaque position, never
/// the question's text. Claude keys an answer by the text, which may hold a
/// value the transcript masks, and an id is never masked, so the text stays
/// in the adapter and only this travels.
fn question_id(index: usize) -> String {
    format!("q{}", index + 1)
}

/// The id of the button for `question`'s suggestion at `index`.
fn option_id(question: &str, index: usize) -> String {
    format!("{question}.o{}", index + 1)
}

/// The suggestion of `question` an answer names by its id (`q1.o1`, the
/// card's pick and a single question's button alike), if it does: the
/// answer Claude gets is the suggestion's own text.
pub(crate) fn picked_option<'a>(
    question: &'a rein_protocol::ApprovalQuestion,
    answer: &str,
) -> Option<&'a str> {
    question
        .options
        .iter()
        .enumerate()
        .find(|(index, _)| option_id(&question.id, *index) == answer)
        .map(|(_, option)| option.label.as_str())
}

/// [`ask_questions`], each with the key Claude reads its answer back under
/// (the question's own text), in the card's order.
pub(crate) fn ask_questions_keyed(input: &Value) -> Vec<(String, rein_protocol::ApprovalQuestion)> {
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    input
        .get("questions")
        .and_then(Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .filter_map(|question| {
                    let key = question.get("question").and_then(Value::as_str)?;
                    let options = question
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|options| {
                            options
                                .iter()
                                .filter_map(|option| {
                                    Some(rein_protocol::ApprovalQuestionOption {
                                        id: None,
                                        label: text(option.get("label"))?,
                                        description: text(option.get("description")),
                                    })
                                })
                                .take(MAX_QUESTION_OPTIONS)
                                .collect()
                        })
                        .unwrap_or_default();
                    Some((
                        key.to_owned(),
                        rein_protocol::ApprovalQuestion {
                            id: String::new(),
                            header: text(question.get("header")),
                            question: key.trim().to_owned(),
                            options,
                            multi_select: question
                                .get("multiSelect")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        },
                    ))
                })
                .filter(|(_, question)| !question.question.is_empty())
                .take(MAX_QUESTIONS)
                .enumerate()
                .map(|(index, (key, mut question))| {
                    question.id = question_id(index);
                    for (at, option) in question.options.iter_mut().enumerate() {
                        option.id = Some(option_id(&question.id, at));
                    }
                    (key, question)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The card's text for a set of questions: each on its own line, after its
/// header when it has one.
fn questions_prompt(questions: &[rein_protocol::ApprovalQuestion]) -> String {
    let text = questions
        .iter()
        .map(|question| match &question.header {
            Some(header) => format!("{header}: {}", question.question),
            None => question.question.clone(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        "Claude has a question".to_owned()
    } else {
        text
    }
}

/// The plan `ExitPlanMode` presents, as the Markdown Claude wrote.
fn plan_text(input: &Value) -> String {
    input
        .get("plan")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .unwrap_or("Claude finished planning and asks to start.")
        .to_owned()
}

/// What kind of hand a tool's permission prompt is.
fn permission_kind(tool_name: &str) -> ApprovalKind {
    match tool_name {
        ASK_TOOL => return ApprovalKind::Question,
        EXIT_PLAN_TOOL => return ApprovalKind::Plan,
        _ => {}
    }
    match short_tool_name(tool_name).as_str() {
        "bash" | "shell" | "powershell" => ApprovalKind::Command,
        "write" | "edit" | "multiedit" | "notebookedit" => ApprovalKind::FileChange,
        _ => ApprovalKind::Permission,
    }
}

/// The line the approval card shows: the command itself for a shell tool,
/// the tool and its file for an edit, and the tool's own words otherwise.
fn permission_prompt(display: &str, tool_name: &str, input: &Value, request: &Value) -> String {
    let field = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    match permission_kind(tool_name) {
        ApprovalKind::Command => {
            if let Some(command) = field("command") {
                return command.to_owned();
            }
        }
        ApprovalKind::FileChange => {
            if let Some(path) = field("file_path").or_else(|| field("notebook_path")) {
                return format!("{display} {path}");
            }
        }
        _ => {}
    }
    let summary = tool_summary(tool_name, Some(input));
    if !summary.is_empty() {
        return format!("{display}: {summary}");
    }
    request
        .get("title")
        .or_else(|| request.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map_or_else(|| display.to_owned(), |text| format!("{display}: {text}"))
}

#[derive(Debug, Default, Deserialize)]
struct PromptSuggestionFrame {
    #[serde(default)]
    suggestion: String,
}

#[derive(Debug, Default, Deserialize)]
struct SystemFrame {
    #[serde(default)]
    parent_tool_use_id: Option<Value>,
    #[serde(default)]
    task_id: Option<Value>,
    #[serde(default)]
    run_id: Option<Value>,
    #[serde(default)]
    subtype: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    tools: Vec<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    tool_use_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    /// The subagent a frame is about, when it is one's.
    #[serde(default)]
    agent_id: Option<String>,
    /// On `init` and `status`: the CLI's permission mode.
    #[serde(default, rename = "permissionMode")]
    permission_mode: Option<String>,
    /// On `informational`: the line the CLI shows.
    #[serde(default)]
    content: Option<String>,
    /// On `informational`: `info`, `notice`, `suggestion` or `warning`. This
    /// and the fields below are read leniently, as other subtypes may use the
    /// same names for something else.
    #[serde(default)]
    level: Option<Value>,
    /// On `informational`: whether it stopped the prompt or the turn.
    #[serde(default)]
    prevent_continuation: Option<Value>,
    /// On `informational`: the `requested_model` the organization restricts
    /// and the `effective_model` used instead.
    #[serde(default)]
    model_restriction: Option<Value>,
    /// On `model_refusal_fallback`: `session`, or `local` for one side request.
    #[serde(default)]
    scope: Option<Value>,
    /// On `model_refusal_fallback`: the model that declined.
    #[serde(default)]
    original_model: Option<Value>,
    /// On `model_refusal_fallback`: the model that answers from now on.
    #[serde(default)]
    fallback_model: Option<Value>,
    /// On `compact_boundary`: `pre_tokens` and, from newer CLIs, `post_tokens`.
    #[serde(default)]
    compact_metadata: Option<Value>,
    /// On the `status` after a compaction: `success` or `failed`.
    #[serde(default)]
    compact_result: Option<String>,
    /// On a failed compaction's `status`: why.
    #[serde(default)]
    compact_error: Option<Value>,
    /// On `api_retry`: which attempt, of how many, after what delay.
    #[serde(default, deserialize_with = "lenient_counter")]
    attempt: Option<u64>,
    #[serde(default, deserialize_with = "lenient_counter")]
    max_retries: Option<u64>,
    #[serde(default, deserialize_with = "lenient_counter")]
    retry_delay_ms: Option<u64>,
    /// On `api_retry`: the HTTP status (`null` for a connection error).
    #[serde(default, deserialize_with = "lenient_counter")]
    error_status: Option<u64>,
    /// On `api_retry`: the CLI's name for the error.
    #[serde(default)]
    error: Option<Value>,
    /// On `init`: the CLI's version, which says whether a resume restored
    /// the session's cost total.
    #[serde(default)]
    claude_code_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StreamEventFrame {
    event: StreamEvent,
    #[serde(default)]
    parent_tool_use_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StreamEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    delta: Option<StreamDelta>,
    #[serde(default)]
    content_block: Option<Value>,
    /// The block a `content_block_*` event is about.
    #[serde(default)]
    index: Option<u64>,
    /// The request's message on `message_start`, with its first counters.
    #[serde(default)]
    message: Option<Value>,
    /// The request's counters so far, on `message_delta`.
    #[serde(default)]
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct StreamDelta {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AssistantFrame {
    message: AssistantMessage,
    /// Claude Code's uuid for this message, when the CLI reports one.
    #[serde(default)]
    uuid: Option<String>,
    #[serde(default)]
    parent_tool_use_id: Option<String>,
    /// The API failure this message reports (`authentication_failed`,
    /// `rate_limit`, `billing_error`, ...).
    #[serde(default)]
    error: Option<Value>,
    /// The failed request's HTTP status.
    #[serde(default, deserialize_with = "lenient_counter")]
    api_error_status: Option<u64>,
    #[serde(default)]
    api_error_params: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct AssistantMessage {
    /// The provider's message id; one per model request.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    content: Vec<Value>,
    #[serde(default)]
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct UserFrame {
    message: UserMessage,
    /// Claude Code's structured result for the tool call (`structuredPatch`
    /// for edits, `mode`/`numFiles` for searches); absent on older versions.
    #[serde(default)]
    tool_use_result: Value,
    #[serde(default)]
    parent_tool_use_id: Option<String>,
    /// Set on the CLI's echo of a user frame rein wrote.
    #[serde(default, rename = "isReplay", deserialize_with = "lenient_bool")]
    is_replay: bool,
    /// Set on a message the CLI wrote itself, such as a Stop hook's
    /// feedback.
    #[serde(default, rename = "isSynthetic", deserialize_with = "lenient_bool")]
    is_synthetic: bool,
    /// Claude Code's uuid for the message (a compaction summary's is the
    /// boundary's `anchor_uuid`).
    #[serde(default)]
    uuid: Option<String>,
}

/// Whether a replayed user frame is a control request's local command output
/// (`/model` and the like) rather than one of rein's prompts.
fn is_local_command_echo(content: &Value) -> bool {
    let text = match content {
        Value::String(text) => text.as_str(),
        Value::Array(blocks) => blocks
            .first()
            .and_then(|block| block.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default(),
        _ => "",
    };
    text.trim_start().starts_with("<local-command-")
}

#[derive(Debug, Deserialize)]
struct UserMessage {
    #[serde(default)]
    content: Value,
}

#[derive(Debug, Default, Deserialize)]
struct ResultFrame {
    #[serde(default)]
    terminal_reason: Option<String>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default, deserialize_with = "lenient_bool")]
    is_error: bool,
    #[serde(default, deserialize_with = "lenient_u64")]
    duration_ms: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    duration_api_ms: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    num_turns: u64,
    #[serde(default, deserialize_with = "lenient_cost")]
    total_cost_usd: Option<f64>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    usage: Option<UsageRaw>,
    #[serde(default)]
    stop_reason: Option<String>,
    /// Per-model totals; each names the model's `contextWindow`.
    #[serde(default, rename = "modelUsage")]
    model_usage: Option<serde_json::Map<String, Value>>,
    /// An error subtype's reasons, in place of `result` text.
    #[serde(default, deserialize_with = "null_as_default")]
    errors: Vec<Value>,
    /// The failed request's HTTP status, when the API failed.
    #[serde(default, deserialize_with = "lenient_counter")]
    api_error_status: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct UsageRaw {
    #[serde(default, deserialize_with = "lenient_u64")]
    input_tokens: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    output_tokens: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    cache_creation_input_tokens: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    cache_read_input_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct RateLimitFrame {
    rate_limit_info: RateLimitInfo,
}

#[derive(Debug, Default, Deserialize)]
struct RateLimitInfo {
    #[serde(default, deserialize_with = "null_as_default")]
    status: String,
    #[serde(default, rename = "resetsAt")]
    resets_at: Option<Value>,
    /// Which window this is (`five_hour`, `seven_day`, ...).
    #[serde(default, rename = "rateLimitType")]
    rate_limit_type: Option<String>,
    /// Whether extra usage may pay once the window is used up.
    #[serde(default, rename = "overageStatus")]
    overage_status: Option<String>,
    #[serde(default, rename = "isUsingOverage", deserialize_with = "lenient_bool")]
    is_using_overage: bool,
    #[serde(default, rename = "overageInUse", deserialize_with = "lenient_bool")]
    overage_in_use: bool,
}

impl RateLimitInfo {
    /// Whether extra usage carries the turn past this window.
    fn overage_allowed(&self) -> bool {
        matches!(
            self.overage_status.as_deref(),
            Some("allowed" | "allowed_warning")
        ) || self.is_using_overage
            || self.overage_in_use
    }
}

/// A counter from whatever a gateway sent: an integer, a float, a numeric
/// string. A finite value is rounded, a negative one is 0; `null` and
/// anything else is no value (t3code #40804).
fn counter(value: &Value) -> Option<u64> {
    let float = match value {
        Value::Number(number) => match number.as_u64() {
            Some(exact) => return Some(exact),
            None => number.as_f64(),
        },
        Value::String(text) => {
            let text = text.trim();
            match text.parse::<u64>() {
                Ok(exact) => return Some(exact),
                Err(_) => text.parse::<f64>().ok(),
            }
        }
        _ => None,
    }?;
    // `as` saturates at the bounds; a negative or NaN reads as 0.
    float.is_finite().then(|| float.max(0.0).round() as u64)
}

/// A counter field that is never fatal: unreadable reads as 0.
fn lenient_u64<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(counter(&Value::deserialize(deserializer)?).unwrap_or(0))
}

/// An optional counter field that is never fatal.
fn lenient_counter<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    Ok(counter(&Value::deserialize(deserializer)?))
}

/// A flag that is never fatal: `null` or anything but `true` reads as false.
fn lenient_bool<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Bool(flag) => flag,
        Value::String(text) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// A cost that is never fatal: a number or numeric string, else none.
fn lenient_cost<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    })
}

/// A field whose `null` means its default (an empty list or string).
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Inspect only complete top-level fields up to the tag. The deserializer
/// still checks the end of the map after the visitor returns, so keep the
/// tag even if that check fails on a truncated tail.
fn has_result_tag(line: &str) -> bool {
    struct Probe(bool);

    impl<'de> serde::de::Visitor<'de> for &mut Probe {
        type Value = ();

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("a Claude frame")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "type" {
                    self.0 = map.next_value::<String>()? == "result";
                    break;
                }
                map.next_value::<serde::de::IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let mut probe = Probe(false);
    let mut decoder = serde_json::Deserializer::from_str(line);
    let _ = serde::Deserializer::deserialize_map(&mut decoder, &mut probe);
    probe.0
}

fn reports_cancellation(frame: &ResultFrame) -> bool {
    frame
        .result
        .as_deref()
        .into_iter()
        .chain(frame.errors.iter().filter_map(Value::as_str))
        .filter_map(|entry| entry.trim().lines().next())
        .filter(|line| !line.starts_with("[ede_diagnostic]"))
        .any(|line| {
            let line = line.to_ascii_lowercase();
            line.contains("interrupted")
                || line.contains("cancelled")
                || line.contains("canceled")
                || line.contains("request was aborted")
        })
}

/// The first entry of a result's `errors[]` a person can read: a string that
/// is not one of the CLI's `[ede_diagnostic]` lines.
fn first_listed_error(errors: &[Value]) -> Option<&str> {
    errors
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|error| !error.is_empty() && !error.starts_with("[ede_diagnostic]"))
}

/// Replaces each lone UTF-16 surrogate escape in a JSON line with `\ufffd`.
///
/// The CLI's `JSON.stringify` writes a string cut in the middle of a
/// surrogate pair as a lone `\ud83d`, which serde_json refuses, losing the
/// whole frame. A whole pair and an escaped backslash are left alone.
/// Returns `None` when there was nothing to replace.
fn repair_lone_surrogates(line: &str) -> Option<String> {
    fn unit_at(bytes: &[u8], at: usize) -> Option<u16> {
        let hex = bytes.get(at..at + 4)?;
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    }
    let high = 0xD800..=0xDBFF;
    let low = 0xDC00..=0xDFFF;
    let bytes = line.as_bytes();
    let mut repaired = String::new();
    let mut copied = 0;
    let mut changed = false;
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        if bytes.get(at + 1) != Some(&b'u') {
            // Any other escape, `\\` included, is two bytes.
            at += 2;
            continue;
        }
        let Some(unit) = unit_at(bytes, at + 2) else {
            at += 2;
            continue;
        };
        if high.contains(&unit)
            && bytes.get(at + 6) == Some(&b'\\')
            && bytes.get(at + 7) == Some(&b'u')
            && unit_at(bytes, at + 8).is_some_and(|next| low.contains(&next))
        {
            at += 12;
            continue;
        }
        if high.contains(&unit) || low.contains(&unit) {
            repaired.push_str(&line[copied..at]);
            repaired.push_str("\\ufffd");
            at += 6;
            copied = at;
            changed = true;
        } else {
            at += 6;
        }
    }
    if !changed {
        return None;
    }
    repaired.push_str(&line[copied..]);
    Some(repaired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_refusals_keep_the_trimmed_result_or_use_a_fallback() {
        for reason in ["prompt_too_long", "blocking_limit"] {
            for (result, expected) in [
                (
                    "  Prompt is too long: 201000 tokens\n",
                    "Prompt is too long: 201000 tokens",
                ),
                (" \n", "Context window exceeded"),
            ] {
                let mut parser = ClaudeStreamParser::new();
                let events = parser.push_line(
                    &serde_json::json!({
                        "type":"result", "terminal_reason":reason, "result":result
                    })
                    .to_string(),
                );
                assert!(
                    matches!(
                        events.as_slice(),
                        [HarnessEvent::Error { message, .. }, HarnessEvent::TurnCompleted { status: TurnStatus::Failed, .. }]
                            if message == expected
                    ),
                    "{events:?}"
                );
            }
        }
    }

    #[test]
    fn context_refusals_do_not_repeat_a_synthetic_error() {
        for reason in ["prompt_too_long", "blocking_limit"] {
            let mut parser = ClaudeStreamParser::new();
            parser.note_prompt_sent();
            let first = parser.push_line(
                r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"Prompt is too long: 201000 tokens"}]}}"#,
            );
            assert!(matches!(first.as_slice(), [HarnessEvent::Error { .. }]));
            let events = parser.push_line(
                &serde_json::json!({
                    "type":"result", "terminal_reason":reason, "result":"Prompt is too long"
                })
                .to_string(),
            );
            assert!(
                matches!(
                    events.as_slice(),
                    [HarnessEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        ..
                    }]
                ),
                "{events:?}"
            );
        }
    }

    /// Two model requests (a tool call, then the answer), with the counters
    /// Claude Code 2.x streams for each and the result's turn total.
    #[test]
    fn each_request_reports_its_tokens_and_the_context_as_it_streams() {
        let mut parser = ClaudeStreamParser::default();
        // rein's prompt opens the turn, so its result settles it (ADR-078).
        parser.note_prompt_sent();
        let stream = |event: &str| {
            format!(
                r#"{{"type":"stream_event","event":{event},"session_id":"s","parent_tool_use_id":null}}"#
            )
        };
        let start = |input: u64, write: u64, read: u64, output: u64| {
            stream(&format!(
                r#"{{"type":"message_start","message":{{"model":"m","usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"output_tokens":{output}}}}}}}"#
            ))
        };
        let delta = |output: u64| {
            stream(&format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{{"input_tokens":null,"output_tokens":{output}}}}}"#
            ))
        };
        let mut events = Vec::new();
        events.extend(parser.push_line(&start(2, 9_839, 19_935, 33)));
        events.extend(parser.push_line(&delta(90)));
        events.extend(parser.push_line(&start(2, 97, 29_774, 3)));
        events.extend(parser.push_line(&delta(3)));
        events.extend(parser.push_line(
            r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":4000,"num_turns":2,"total_cost_usd":0.02,"usage":{"input_tokens":4,"cache_creation_input_tokens":9936,"cache_read_input_tokens":49709,"output_tokens":93},"modelUsage":{"m":{"outputTokens":93,"contextWindow":1000000},"side":{"outputTokens":17,"contextWindow":200000}}}"#,
        ));

        let streamed = events.iter().fold(Usage::default(), |mut sum, event| {
            if let HarnessEvent::Usage { usage } = event {
                sum.merge(usage);
            }
            sum
        });
        // The requests add up to the result's total, so the result's own
        // report is not added a second time.
        assert_eq!(streamed.input_tokens, 4 + 9_936 + 49_709);
        assert_eq!(streamed.output_tokens, 93);
        assert_eq!(streamed.cached_input_tokens, 49_709);
        assert_eq!(streamed.cache_write_tokens, 9_936);

        let context: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ContextUsage {
                    used_tokens,
                    window,
                    ..
                } => Some((*used_tokens, *window)),
                _ => None,
            })
            .collect();
        assert_eq!(context.first(), Some(&(2 + 9_839 + 19_935 + 33, None)));
        // The last request's prompt and reply, in the session model's window.
        assert_eq!(
            context.last(),
            Some(&(2 + 97 + 29_774 + 3, Some(1_000_000)))
        );

        match events.last() {
            Some(HarnessEvent::TurnCompleted { usage, .. }) => {
                assert_eq!(usage.output_tokens, 93);
                assert_eq!(usage.cost_micros, 20_000);
            }
            other => panic!("expected a completed turn, got {other:?}"),
        }
    }

    fn stream_line(event: &str) -> String {
        format!(
            r#"{{"type":"stream_event","event":{event},"session_id":"s","parent_tool_use_id":null}}"#
        )
    }

    #[allow(clippy::type_complexity)]
    fn compactions(
        events: &[HarnessEvent],
    ) -> Vec<(
        rein_protocol::CompactionTrigger,
        rein_protocol::CompactionStatus,
        Option<u64>,
        Option<u64>,
        Option<rein_protocol::NativeSummary>,
        Option<String>,
    )> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Compaction {
                    trigger,
                    phase,
                    pre_tokens,
                    post_tokens,
                    native_summary,
                    error,
                } => Some((
                    *trigger,
                    *phase,
                    *pre_tokens,
                    *post_tokens,
                    native_summary.clone(),
                    error.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    /// VT-9/VT-10: `/compact <focus>` streams `status: compacting`, the
    /// boundary with its counts, and the synthetic summary line whose uuid
    /// is the boundary's anchor. One record comes of it, with the summary
    /// kept (ADR-245).
    #[test]
    fn a_manual_compaction_keeps_its_counts_and_summary_from_the_live_fixture() {
        let mut parser = ClaudeStreamParser::default();
        let events: Vec<HarnessEvent> =
            include_str!("../../tests/fixtures/claude/compact_manual.ndjson")
                .lines()
                .flat_map(|line| parser.push_line(line))
                .collect();
        let found = compactions(&events);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].1, rein_protocol::CompactionStatus::Running);
        let (trigger, phase, pre, post, summary, error) = found[1].clone();
        assert_eq!(trigger, rein_protocol::CompactionTrigger::Manual);
        assert_eq!(phase, rein_protocol::CompactionStatus::Completed);
        assert_eq!((pre, post), (Some(5_142), Some(1_445)));
        assert_eq!(error, None);
        let summary = summary.expect("the continuation summary");
        assert_eq!(
            summary.source,
            rein_protocol::NativeSummarySource::ClaudeSynthetic
        );
        assert!(summary.text.starts_with(CONTINUATION_PREFIX));
        assert!(summary.text.contains("Primary Request and Intent"));
        // The meter's own reading still comes from the boundary.
        assert!(contexts(&events).contains(&(1_445, None, crate::ContextSource::Compaction)));
    }

    #[test]
    fn a_changed_summary_wording_records_no_summary_and_still_completes() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = parser.push_line(
            r#"{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"auto","pre_tokens":9000,"post_tokens":700,"preserved_segment":{"anchor_uuid":"a1"}}}"#,
        );
        events.extend(parser.push_line(
            r#"{"type":"user","isSynthetic":true,"uuid":"a1","message":{"role":"user","content":"Earlier, in short: the user wanted a parser."},"parent_tool_use_id":null}"#,
        ));
        let found = compactions(&events);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, rein_protocol::CompactionTrigger::Auto);
        assert_eq!(found[0].1, rein_protocol::CompactionStatus::Completed);
        assert_eq!((found[0].2, found[0].3), (Some(9_000), Some(700)));
        assert_eq!(found[0].4, None);
    }

    #[test]
    fn a_boundary_followed_by_other_output_completes_without_a_summary() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = parser.push_line(
            r#"{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"auto","pre_tokens":9000}}"#,
        );
        assert!(
            compactions(&events).is_empty(),
            "it waits for the next line"
        );
        events.extend(parser.push_line(RESULT_WITH_WINDOW));
        let found = compactions(&events);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].2, found[0].3, found[0].4.clone()),
            (Some(9_000), None, None)
        );
    }

    #[test]
    fn a_failed_compaction_status_is_reported_with_its_reason() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = parser.push_line(
            r#"{"type":"system","subtype":"status","status":"compacting","session_id":"s"}"#,
        );
        events.extend(parser.push_line(
            r#"{"type":"system","subtype":"status","status":null,"compact_result":"failed","compact_error":"Not enough messages to compact.","session_id":"s"}"#,
        ));
        let found = compactions(&events);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[1].1, rein_protocol::CompactionStatus::Failed);
        assert_eq!(
            found[1].5.as_deref(),
            Some("Not enough messages to compact.")
        );
    }

    fn contexts(events: &[HarnessEvent]) -> Vec<(u64, Option<u64>, crate::ContextSource)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ContextUsage {
                    used_tokens,
                    window,
                    source,
                } => Some((*used_tokens, *window, *source)),
                _ => None,
            })
            .collect()
    }

    const RESULT_WITH_WINDOW: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":2,"usage":{"input_tokens":4,"output_tokens":30},"modelUsage":{"m":{"outputTokens":30,"contextWindow":200000}}}"#;

    /// A request that reports only its output (no prompt count) must not read
    /// as a nearly empty context, and the result's window goes to the last
    /// usable reading.
    #[test]
    fn a_request_without_a_prompt_count_keeps_the_last_reading() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = Vec::new();
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"cache_read_input_tokens":38000,"cache_creation_input_tokens":100,"output_tokens":1}}}"#,
        )));
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_delta","usage":{"output_tokens":20}}"#,
        )));
        // The next request starts without counters and reports output alone.
        events.extend(parser.push_line(&stream_line(r#"{"type":"message_start","message":{}}"#)));
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_delta","usage":{"input_tokens":null,"output_tokens":12}}"#,
        )));
        events.extend(parser.push_line(RESULT_WITH_WINDOW));

        let readings = contexts(&events);
        assert!(
            readings.iter().all(|(used, ..)| *used >= 38_104),
            "a reading without a prompt count replaced the context: {readings:?}"
        );
        assert_eq!(
            readings.last(),
            Some(&(38_123, Some(200_000), crate::ContextSource::Request))
        );
        // Its output still counts toward the turn.
        let output: u64 = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Usage { usage } => Some(usage.output_tokens),
                _ => None,
            })
            .sum();
        assert_eq!(output, 20 + 12);
    }

    #[test]
    fn the_assistant_frame_fills_a_prompt_count_the_stream_left_out() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = Vec::new();
        events.extend(parser.push_line(&stream_line(r#"{"type":"message_start","message":{}}"#)));
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_delta","usage":{"output_tokens":12}}"#,
        )));
        events.extend(parser.push_line(
            r#"{"type":"assistant","message":{"model":"m","content":[],"usage":{"input_tokens":2,"cache_read_input_tokens":40000,"output_tokens":12}}}"#,
        ));
        assert_eq!(
            contexts(&events),
            vec![(40_014, None, crate::ContextSource::Request)]
        );
    }

    /// A compaction is the new reading, and a late frame of the request
    /// before it (which still names the old prompt) does not undo it.
    #[test]
    fn a_compaction_replaces_the_reading_and_late_frames_do_not_undo_it() {
        let mut parser = ClaudeStreamParser::default();
        let mut events = Vec::new();
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"cache_read_input_tokens":38000,"cache_creation_input_tokens":100,"output_tokens":1}}}"#,
        )));
        events.extend(parser.push_line(
            r#"{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"auto","pre_tokens":38123,"post_tokens":400}}"#,
        ));
        events.extend(parser.push_line(&stream_line(
            r#"{"type":"message_delta","usage":{"input_tokens":3,"cache_read_input_tokens":38000,"cache_creation_input_tokens":100,"output_tokens":20}}"#,
        )));
        events.extend(parser.push_line(RESULT_WITH_WINDOW));

        let readings = contexts(&events);
        assert_eq!(
            readings.last(),
            Some(&(400, Some(200_000), crate::ContextSource::Compaction)),
            "{readings:?}"
        );
        assert!(
            !readings[1..].iter().any(|(used, ..)| *used > 400),
            "{readings:?}"
        );

        // The next request measures the compacted conversation.
        let next = parser.push_line(&stream_line(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":450,"output_tokens":1}}}"#,
        ));
        assert_eq!(
            contexts(&next),
            vec![(451, None, crate::ContextSource::Request)]
        );
    }

    /// Without stream events each request arrives as its own assistant
    /// message: the second is counted from zero, not against the first, and
    /// another frame of the same message adds only what changed.
    #[test]
    fn each_assistant_message_is_counted_as_its_own_request() {
        let mut parser = ClaudeStreamParser::default();
        let assistant = |id: &str, input: u64, output: u64| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","model":"m","content":[],"usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}"#
            )
        };
        let mut events = Vec::new();
        events.extend(parser.push_line(&assistant("msg_1", 1_000, 50)));
        events.extend(parser.push_line(&assistant("msg_2", 1_200, 30)));
        // A second frame of msg_2 (another content block) with a later count.
        events.extend(parser.push_line(&assistant("msg_2", 1_200, 40)));

        let total = events.iter().fold(Usage::default(), |mut sum, event| {
            if let HarnessEvent::Usage { usage } = event {
                sum.merge(usage);
            }
            sum
        });
        assert_eq!(total.input_tokens, 1_000 + 1_200);
        assert_eq!(total.output_tokens, 50 + 40);
        assert_eq!(
            contexts(&events).last(),
            Some(&(1_240, None, crate::ContextSource::Request))
        );
    }

    #[test]
    fn a_result_without_streamed_counters_still_reports_its_usage() {
        let mut parser = ClaudeStreamParser::default();
        let events = parser.push_line(
            r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"usage":{"input_tokens":5,"output_tokens":7}}"#,
        );
        assert!(events.iter().any(
            |event| matches!(event, HarnessEvent::Usage { usage } if usage.output_tokens == 7)
        ));
    }

    #[test]
    fn touched_paths_stop_growing_at_the_limit() {
        let mut parser = ClaudeStreamParser::default();
        for index in 0..TOUCHED_PATH_LIMIT + 20 {
            parser.push_line(&format!(
                r#"{{"type":"assistant","message":{{"model":"claude","content":[{{"type":"tool_use","id":"toolu_{index}","name":"Edit","input":{{"file_path":"/w/f{index}.rs"}}}}]}},"session_id":"s","parent_tool_use_id":null}}"#
            ));
        }
        assert_eq!(parser.touched_paths().len(), TOUCHED_PATH_LIMIT);
        assert_eq!(parser.touched_paths()[0], "/w/f0.rs");
    }

    #[test]
    fn a_streamed_tool_block_is_announced_before_the_text_after_it() {
        let mut parser = ClaudeStreamParser::default();
        let stream = |event: &str| {
            format!(
                r#"{{"type":"stream_event","event":{event},"session_id":"s","parent_tool_use_id":null}}"#
            )
        };
        let mut events = Vec::new();
        events.extend(parser.push_line(&stream(r#"{"type":"message_start"}"#)));
        events.extend(parser.push_line(&stream(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Looking."}}"#,
        )));
        events.extend(parser.push_line(&stream(
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"Read","input":{}}}"#,
        )));
        events.extend(parser.push_line(&stream(
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Reading it now."}}"#,
        )));
        events.extend(parser.push_line(
            r#"{"type":"assistant","message":{"model":"claude","content":[{"type":"text","text":"Looking."},{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/w/a.rs"}},{"type":"text","text":"Reading it now."}]},"session_id":"s","parent_tool_use_id":null}"#,
        ));
        let order: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TextDelta { text } => Some(format!("text {text}")),
                HarnessEvent::ToolCall { tool_call } => Some(format!(
                    "tool {} input={}",
                    tool_call.tool_call_id,
                    tool_call.input.is_some()
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            order,
            vec![
                "text Looking.",
                "tool toolu_1 input=false",
                "text Reading it now.",
                // The whole frame updates the same call with its input.
                "tool toolu_1 input=true",
            ]
        );
        let starts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ToolCall { tool_call } => Some(tool_call.started_at),
                _ => None,
            })
            .collect();
        assert_eq!(starts[0], starts[1], "the update keeps when the call began");
    }

    #[test]
    fn maps_tool_names_to_agent_states() {
        assert_eq!(state_for_tool("Grep"), AgentState::Searching);
        assert_eq!(state_for_tool("Glob"), AgentState::Searching);
        assert_eq!(state_for_tool("WebSearch"), AgentState::Searching);
        assert_eq!(state_for_tool("Read"), AgentState::Reading);
        assert_eq!(state_for_tool("Edit"), AgentState::Editing);
        assert_eq!(state_for_tool("Write"), AgentState::Editing);
        assert_eq!(state_for_tool("MultiEdit"), AgentState::Editing);
        assert_eq!(state_for_tool("Bash"), AgentState::RunningTool);
        assert_eq!(
            state_for_tool("mcp__rein__spawn_subagent"),
            AgentState::RunningTool
        );
    }

    #[test]
    fn reports_paths_only_for_mutating_tools() {
        let input = serde_json::json!({"file_path": "/tmp/a.rs"});
        assert_eq!(
            tool_paths("Edit", Some(&input)),
            vec!["/tmp/a.rs".to_string()]
        );
        assert_eq!(
            tool_paths("MultiEdit", Some(&input)),
            vec!["/tmp/a.rs".to_string()]
        );
        assert!(tool_paths("Read", Some(&input)).is_empty());
        assert!(tool_paths("Bash", Some(&input)).is_empty());
    }

    #[test]
    fn summaries_prefer_human_fields() {
        let bash = serde_json::json!({"command": "ls", "description": "List files"});
        assert_eq!(tool_summary("Bash", Some(&bash)), "List files");
        let read = serde_json::json!({"file_path": "/tmp/a.rs"});
        assert_eq!(tool_summary("Read", Some(&read)), "/tmp/a.rs");
        assert_eq!(tool_summary("Bash", None), "");
    }

    #[test]
    fn a_tool_without_a_rule_reads_as_words_not_json() {
        // The row once read `Schedule{"delaySeconds":1200,"noop":true,…`.
        let wakeup = serde_json::json!({
            "delaySeconds": 1200,
            "noop": true,
            "prompt": "Check CI for the open PR",
            "reason": "watching CI",
        });
        assert_eq!(
            tool_summary("ScheduleWakeup", Some(&wakeup)),
            "Check CI for the open PR"
        );
        let mcp =
            serde_json::json!({ "owner": "rein", "title": "Flaky auth test", "labels": ["ci"] });
        assert_eq!(
            tool_summary("mcp__github__create_issue", Some(&mcp)),
            "Flaky auth test"
        );
        let numbers = serde_json::json!({ "seconds": 5 });
        assert_eq!(tool_summary("mcp__clock__sleep", Some(&numbers)), "");
        let multiline = serde_json::json!({ "command": "cd /w\n  && ls" });
        assert_eq!(tool_summary("Bash", Some(&multiline)), "cd /w && ls");
    }

    #[test]
    fn an_assistant_frame_records_the_uuid_a_truncating_resume_names() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(
            r#"{"type":"assistant","uuid":"message-7","message":{"model":"claude","content":[{"type":"text","text":"done"}]}}"#,
        );
        assert_eq!(parser.last_assistant_uuid(), Some("message-7"));
        // A synthetic failure message is the CLI reporting an error, not a
        // provider message a resume can name.
        parser.push_line(
            r#"{"type":"assistant","uuid":"synthetic-1","message":{"model":"<synthetic>","content":[{"type":"text","text":"limit"}]}}"#,
        );
        assert_eq!(parser.last_assistant_uuid(), Some("message-7"));
    }

    // A subagent's prompt, as Claude Code 2.1.346 writes it over stdio.
    const SUBAGENT_STARTED: &str = r#"{"type":"system","subtype":"task_started","task_id":"a5cf","tool_use_id":"toolu_A","description":"Create hello.txt","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","prompt":"Write it"}"#;
    const SUBAGENT_ASKS: &str = r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Write","display_name":"Write","input":{"file_path":"/w/hello.txt","content":"hi"},"description":"hello.txt","permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],"tool_use_id":"toolu_W","agent_id":"a5cf"}}"#;

    #[test]
    fn a_subagent_permission_is_an_approval_on_the_parent_naming_the_subagent() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(SUBAGENT_STARTED);
        let events = parser.push_line(SUBAGENT_ASKS);
        let waiting = events.iter().find_map(|event| match event {
            HarnessEvent::NativeSubagent { subagent } => Some(subagent.status),
            _ => None,
        });
        assert_eq!(
            waiting,
            Some(rein_protocol::NativeSubagentStatus::AwaitingApproval)
        );
        let approval = events
            .iter()
            .find_map(|event| match event {
                HarnessEvent::ApprovalRequested {
                    approval_id,
                    kind,
                    prompt,
                    native_subagent,
                    ..
                } => Some((approval_id, kind, prompt, native_subagent)),
                _ => None,
            })
            .expect("an approval");
        assert_eq!(approval.0, "req-1");
        assert_eq!(*approval.1, ApprovalKind::FileChange);
        assert_eq!(approval.2, "Write /w/hello.txt");
        assert_eq!(approval.3.as_deref(), Some("a5cf"));
        assert_eq!(parser.agent_state(), AgentState::AwaitingApproval);
        assert_eq!(
            parser.permission_request("req-1"),
            Some((
                "Write",
                &serde_json::json!({ "file_path": "/w/hello.txt", "content": "hi" })
            ))
        );

        // Answered: the subagent works again and the prompt is gone.
        let answered = parser.permission_answered("req-1");
        assert!(matches!(
            answered.as_slice(),
            [HarnessEvent::NativeSubagent { subagent }]
                if subagent.status == rein_protocol::NativeSubagentStatus::Running
        ));
        assert!(parser.permission_request("req-1").is_none());
    }

    #[test]
    fn a_root_command_prompt_shows_the_command() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(
            r#"{"type":"control_request","request_id":"req-2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf build","description":"Clean"},"tool_use_id":"toolu_B"}}"#,
        );
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::ApprovalRequested { kind: ApprovalKind::Command, prompt, native_subagent: None, .. }]
                if prompt == "rm -rf build"
        ));
    }

    #[test]
    fn an_ordinary_tool_can_be_allowed_for_the_session() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(SUBAGENT_ASKS);
        let options = events.iter().find_map(|event| match event {
            HarnessEvent::ApprovalRequested { options, .. } => Some(options),
            _ => None,
        });
        let [option] = options.expect("an approval").as_slice() else {
            panic!("{options:?}");
        };
        assert_eq!(option.id, super::super::ALLOW_SESSION_OPTION);
        assert!(parser.session_grant("req-1").is_some());

        // A question and a plan are answered each time.
        parser.push_line(ASKS_A_QUESTION);
        parser.push_line(PRESENTS_A_PLAN);
        assert!(parser.session_grant("req-q").is_none());
        assert!(parser.session_grant("req-p").is_none());
    }

    fn notices(parser: &mut ClaudeStreamParser, line: &str) -> Vec<String> {
        parser
            .push_line(line)
            .into_iter()
            .filter_map(|event| match event {
                HarnessEvent::Notice { message } => Some(message),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_clis_own_notices_are_shown() {
        let mut parser = ClaudeStreamParser::new();
        for (line, shown) in [
            (
                r#"{"type":"system","subtype":"informational","level":"warning","content":"A hook didn't answer in time, so it didn't check this action."}"#,
                Some("A hook didn't answer in time, so it didn't check this action."),
            ),
            (
                r#"{"type":"system","subtype":"informational","level":"warning","content":"Prompt dropped by a hook: frozen.","prevent_continuation":true}"#,
                Some("Prompt dropped by a hook: frozen."),
            ),
            (
                r#"{"type":"system","subtype":"informational","level":"info","content":"Started in the background: agent-1"}"#,
                None,
            ),
            (
                r#"{"type":"system","subtype":"informational","level":"notice","content":"Stop says: all good"}"#,
                None,
            ),
            (
                r#"{"type":"system","subtype":"informational","level":"notice","content":"Stop says: fix the lint","prevent_continuation":true}"#,
                Some("Stop says: fix the lint"),
            ),
            (
                r#"{"type":"system","subtype":"informational","level":"warning","content":" "}"#,
                None,
            ),
        ] {
            assert_eq!(
                notices(&mut parser, line),
                shown.into_iter().collect::<Vec<_>>(),
                "{line}"
            );
        }
    }

    #[test]
    fn a_model_the_cli_switched_to_is_reported() {
        let switched = |parser: &mut ClaudeStreamParser, line: &str| {
            parser
                .push_line(line)
                .into_iter()
                .find_map(|event| match event {
                    HarnessEvent::ModelSwitched { model } => Some(model),
                    _ => None,
                })
        };
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(
            r#"{"type":"system","subtype":"init","session_id":"s","model":"claude-opus-5-5"}"#,
        );
        let fallback = r#"{"type":"system","subtype":"model_refusal_fallback","scope":"session","original_model":"claude-opus-5-5[1m]","fallback_model":"claude-opus-4-8","content":"Switched to Opus 4.8."}"#;
        let local = fallback.replace(r#""scope":"session""#, r#""scope":"local""#);
        assert_eq!(parser.push_line(&local), Vec::new());
        assert_eq!(
            switched(&mut parser, fallback).as_deref(),
            Some("claude-opus-4-8")
        );
        assert_eq!(parser.model(), Some("claude-opus-4-8"));
        assert_eq!(
            notices(&mut parser, fallback),
            ["Switched to Opus 4.8."],
            "the notice is shown each time the CLI sends it"
        );

        let restricted = |requested: &str| {
            format!(
                r#"{{"type":"system","subtype":"informational","level":"warning","content":"Restricted.","model_restriction":{{"requested_model":"{requested}","effective_model":"claude-sonnet-5-5"}}}}"#
            )
        };
        assert_eq!(
            switched(&mut parser, &restricted("claude-haiku-5")),
            None,
            "another request's model"
        );
        assert_eq!(
            switched(&mut parser, &restricted("claude-opus-4-8")).as_deref(),
            Some("claude-sonnet-5-5")
        );
    }

    // Frames copied from a Claude Code 2.1.346 probe, trimmed (ADR-156).
    const ASKS_A_QUESTION: &str = r#"{"type":"control_request","request_id":"req-q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{"questions":[{"question":"Which color do you prefer for the file?","header":"Color","options":[{"label":"Red","description":"Write \"red\" to color.txt"},{"label":"Blue","description":"Write \"blue\" to color.txt"}],"multiSelect":false}]},"tool_use_id":"toolu_Q","requires_user_interaction":true}}"#;
    const PRESENTS_A_PLAN: &str = r##"{"type":"control_request","request_id":"req-p","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","display_name":"ExitPlanMode","input":{"plan":"# Plan: create x.txt\n\n## Steps\n1. Write it.","planFilePath":"/home/u/.claude/plans/p.md"},"tool_use_id":"toolu_P","auto_mode_offered":true,"requires_user_interaction":true}}"##;

    #[test]
    fn a_question_becomes_a_question_card_with_its_suggestions() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(ASKS_A_QUESTION);
        let [
            HarnessEvent::ApprovalRequested {
                approval_id,
                kind,
                prompt,
                options,
                questions,
                native_subagent: None,
            },
        ] = events.as_slice()
        else {
            panic!("{events:?}");
        };
        assert_eq!(approval_id, "req-q");
        assert_eq!(*kind, ApprovalKind::Question);
        assert_eq!(prompt, "Color: Which color do you prefer for the file?");
        assert_eq!(
            options
                .iter()
                .map(|option| option.label.as_str())
                .collect::<Vec<_>>(),
            ["Red", "Blue"]
        );
        assert_eq!(questions.len(), 1);
        // The id is the question's place, never its text.
        assert_eq!(questions[0].id, "q1");
        assert_eq!(
            questions[0].question,
            "Which color do you prefer for the file?"
        );
        assert_eq!(questions[0].header.as_deref(), Some("Color"));
        assert_eq!(
            questions[0].options[0].description.as_deref(),
            Some("Write \"red\" to color.txt")
        );
        assert!(!questions[0].multi_select);
        assert_eq!(
            parser.permission_request("req-q").map(|(tool, _)| tool),
            Some("AskUserQuestion")
        );
    }

    #[test]
    fn several_questions_leave_the_buttons_to_each_question() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(
            r#"{"type":"control_request","request_id":"req-q2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Color?","header":"Color","options":[{"label":"red"},{"label":"blue"}],"multiSelect":false},{"question":"Name?","options":[{"label":"a.txt"}],"multiSelect":true}]}}}"#,
        );
        let [
            HarnessEvent::ApprovalRequested {
                prompt,
                options,
                questions,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("{events:?}");
        };
        assert_eq!(prompt, "Color: Color?\nName?");
        assert!(options.is_empty());
        assert_eq!(questions.len(), 2);
        assert!(questions[1].multi_select);
    }

    #[test]
    fn a_finished_plan_becomes_a_plan_card_with_its_markdown() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(PRESENTS_A_PLAN);
        assert!(
            matches!(
                events.as_slice(),
                [HarnessEvent::ApprovalRequested { kind: ApprovalKind::Plan, prompt, options, questions, .. }]
                    if prompt == "# Plan: create x.txt\n\n## Steps\n1. Write it."
                        && options.is_empty()
                        && questions.is_empty()
            ),
            "{events:?}"
        );
    }

    #[test]
    fn entering_plan_mode_is_allowed_without_a_card_and_tracked() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(
            r#"{"type":"control_request","request_id":"req-e","request":{"subtype":"can_use_tool","tool_name":"EnterPlanMode","input":{}}}"#,
        );
        assert!(events.is_empty(), "{events:?}");
        let answers = parser.take_auto_answers();
        assert_eq!(answers[0]["response"]["request_id"], "req-e");
        assert_eq!(answers[0]["response"]["response"]["behavior"], "allow");
        parser.push_line(
            r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"s"}"#,
        );
        assert_eq!(parser.permission_mode(), Some("plan"));
    }

    #[test]
    fn a_withdrawn_prompt_is_reported_once() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(SUBAGENT_STARTED);
        parser.push_line(SUBAGENT_ASKS);
        let events = parser.push_line(r#"{"type":"control_cancel_request","request_id":"req-1"}"#);
        assert!(events.iter().any(|event| matches!(
            event,
            HarnessEvent::ApprovalWithdrawn { approval_id } if approval_id == "req-1"
        )));
        assert!(
            parser
                .push_line(r#"{"type":"control_cancel_request","request_id":"req-1"}"#)
                .is_empty()
        );
    }

    #[test]
    fn plan_mode_refuses_a_file_change_without_a_card() {
        let mut parser = ClaudeStreamParser::new();
        parser.push_line(
            r#"{"type":"system","subtype":"init","session_id":"s","permissionMode":"plan"}"#,
        );
        let events = parser.push_line(SUBAGENT_ASKS);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ApprovalRequested { .. })),
            "{events:?}"
        );
        let answers = parser.take_auto_answers();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["response"]["request_id"], "req-1");
        assert_eq!(answers[0]["response"]["response"]["behavior"], "deny");

        // Leaving plan mode lets the next change ask again.
        parser.set_permission_mode("default");
        assert!(
            parser
                .push_line(SUBAGENT_ASKS)
                .iter()
                .any(|event| matches!(event, HarnessEvent::ApprovalRequested { .. }))
        );
    }

    #[test]
    fn a_denied_tool_is_the_tool_rows_outcome_not_a_turn_error() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(
            r#"{"type":"system","subtype":"permission_denied","tool_name":"Write","tool_use_id":"toolu_W","agent_id":"a5cf","message":"Claude requested permissions to write to C:\\w\\index.html, but you haven't granted it yet."}"#,
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::Error { .. })),
            "{events:?}"
        );
    }

    const RESULT_OK: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"usage":{"input_tokens":5,"output_tokens":7}}"#;

    fn suggestions(events: &[HarnessEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::PromptSuggestion { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_prompt_suggestion_after_a_turn_is_offered_cleaned() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(
            r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"hi"}}"#,
        );
        parser.push_line(RESULT_OK);
        let events = parser.push_line(
            r#"{"type":"prompt_suggestion","suggestion":"  now run the tests \n","uuid":"u","session_id":"s"}"#,
        );
        assert_eq!(suggestions(&events), vec!["now run the tests".to_string()]);
        // An empty prediction is not one.
        let events = parser.push_line(r#"{"type":"prompt_suggestion","suggestion":"  "}"#);
        assert!(suggestions(&events).is_empty());
    }

    #[test]
    fn a_prompt_suggestion_is_dropped_once_the_next_prompt_was_written() {
        let mut parser = ClaudeStreamParser::new();
        parser.note_prompt_sent();
        parser.push_line(
            r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"hi"}}"#,
        );
        parser.push_line(RESULT_OK);
        // The person already sent the next message: the prediction is stale.
        parser.note_prompt_sent();
        let events =
            parser.push_line(r#"{"type":"prompt_suggestion","suggestion":"run the tests"}"#);
        assert!(suggestions(&events).is_empty());
        // And while that next turn runs.
        parser.push_line(
            r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"go"}}"#,
        );
        let events =
            parser.push_line(r#"{"type":"prompt_suggestion","suggestion":"run the tests"}"#);
        assert!(suggestions(&events).is_empty());
    }

    #[test]
    fn a_goal_reply_is_a_goal_change_not_an_error() {
        let mut parser = ClaudeStreamParser::new();
        // An earlier prompt was echoed, so this session echoes prompts; the
        // `/goal` prompt that follows is answered without an echo, and its
        // reply must still be that prompt's turn, not one Claude started.
        parser.note_prompt_sent();
        parser.push_line(
            r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"hi"}}"#,
        );
        parser.push_line(r#"{"type":"result","subtype":"success","is_error":false}"#);
        parser.note_prompt_sent();
        let started = parser.prompt_turns_started();
        let events = parser.push_line(
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"Goal set: all tests pass"}]},"parent_tool_use_id":null}"#,
        );
        assert_eq!(parser.prompt_turns_started(), started + 1);
        assert_eq!(
            events,
            vec![HarnessEvent::Goal {
                report: crate::NativeGoalReport::Set {
                    objective: "all tests pass".into()
                }
            }]
        );
        let events = parser.push_line(
            r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\n[all tests pass]: one test fails"},"parent_tool_use_id":null}"#,
        );
        assert_eq!(
            events,
            vec![HarnessEvent::Goal {
                report: crate::NativeGoalReport::NotMet {
                    objective: "all tests pass".into(),
                    reason: Some("one test fails".into())
                }
            }]
        );
        // A project's own Stop hook (a lint gate) is not the goal's check.
        let events = parser.push_line(
            r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\nlint failed in src/a.rs"},"parent_tool_use_id":null}"#,
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::Goal { .. })),
            "another Stop hook read as the goal: {events:?}"
        );
        let events = parser.push_line(
            r#"{"type":"system","subtype":"informational","content":"Goal cleared after an unrecoverable error (billing)"}"#,
        );
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::Goal {
                report: crate::NativeGoalReport::Dropped { .. }
            }]
        ));
        // Any other synthetic reply is still the CLI's error report.
        let events = parser.push_line(
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: 500"}]},"parent_tool_use_id":null}"#,
        );
        assert!(matches!(events.as_slice(), [HarnessEvent::Error { .. }]));
    }

    /// GPT P1 (ADR-144): Claude's usage-limit result is an error result, so
    /// the parser reports the limit and then a failed turn. The daemon's goal
    /// handles the armed limit before the failure (see the daemon's
    /// `a_claude_goal_waits_out_a_limit_the_parser_reports_as_a_failed_turn`).
    #[test]
    fn a_usage_limit_result_is_a_limit_then_a_failed_turn() {
        let mut parser = ClaudeStreamParser::new();
        let events = parser.push_line(
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|4102444800"}"#,
        );
        let shape: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::LimitHit {
                    auto_resume: true, ..
                } => Some("limit"),
                HarnessEvent::TurnCompleted {
                    status: TurnStatus::Failed,
                    ..
                } => Some("failed"),
                HarnessEvent::LimitHit { .. } | HarnessEvent::TurnCompleted { .. } => Some("other"),
                _ => None,
            })
            .collect();
        assert_eq!(shape, ["limit", "failed"]);
    }

    #[test]
    fn malformed_lines_are_counted_not_reported() {
        let mut parser = ClaudeStreamParser::new();
        assert!(parser.push_line("this is not json").is_empty());
        assert_eq!(parser.stray_lines_in_a_row(), 1);
        assert!(parser.push_line("").is_empty());
    }
}

#[cfg(test)]
mod reliability_tests;

#[cfg(test)]
mod cost_tests;
