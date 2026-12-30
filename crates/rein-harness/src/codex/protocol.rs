//! The Codex `app-server` JSON-RPC normaliser.
//!
//! `codex app-server` speaks newline-delimited JSON-RPC 2.0 over stdio. Three
//! frame shapes arrive on stdout:
//!
//! - responses to our requests (`id` + `result` or `error`),
//! - server-initiated requests (`id` + `method`), which are approvals and
//!   user-input prompts,
//! - notifications (`method` + `params`), which carry the turn stream.
//!
//! [`CodexParser`] normalises notifications. The session's stdout task routes
//! responses to their waiting request and turns server requests into
//! [`HarnessEvent::ApprovalRequested`] via [`approval_from_request`].
//!
//! A line that is not JSON becomes a diagnostic [`HarnessEvent::Error`] rather
//! than a panic (ADR-023).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, ToolCall, ToolCallStatus,
    TurnStatus, Usage,
};
use serde_json::{Value, json};

use super::limit;
use crate::tool_summary::input_summary;
use crate::{HarnessEvent, TurnReport};

const OUTPUT_PREVIEW_CHARS: usize = 2_000;
const SUMMARY_CHARS: usize = 140;
const DIAGNOSTIC_CHARS: usize = 320;
/// How many files a file-change approval names; the rest are counted.
const PROMPT_FILES: usize = 5;

/// The normaliser for one `codex app-server` process.
///
/// Feed it each notification line with [`push_line`](Self::push_line). Frames
/// that are responses or server requests are ignored here; the session routes
/// those separately.
#[derive(Debug)]
pub struct CodexParser {
    home: std::path::PathBuf,
    provider_override: bool,
    session_id: Option<String>,
    model: Option<String>,
    started: bool,
    state: AgentState,
    turn_id: Option<String>,
    tool_calls: HashMap<String, ToolMeta>,
    agent_deltas: HashSet<String>,
    failed_servers: HashSet<String>,
    touched: Vec<String>,
    last_turn: Option<TurnReport>,
    usage: Usage,
    usage_emitted: bool,
    /// The session's running total at the last token report, so each report
    /// adds only what is new (Codex repeats a report when rate limits change).
    last_total: Option<Usage>,
    limit_seen: bool,
    /// The account ran out by its last snapshot, and when it says capacity
    /// returns. Only a turn that then fails on a limit uses it (ADR-252): the
    /// request that reached 100% still answers, and credits can carry on.
    pending_limit: Option<limit::Reached>,
    error_seen: bool,
    /// Paces the proof of life sent for reasoning, which rein does not show
    /// (ADR-201).
    progress: crate::progress::ProgressThrottle,
    /// Reasoning and compaction items started and not yet completed, which
    /// may stream nothing for a long time (ADR-201).
    reasoning: crate::progress::ReasoningGate,
    /// Whether a turn that fails at capacity may continue on a retry instead
    /// of completing (ADR-212). The session sets it before each frame.
    capacity_retry: bool,
    /// A capacity `error` notice, held until its turn ends: a turn that is
    /// retried must not have raised a failure row first (ADR-212).
    held_error: Option<Value>,
    /// The failure a capacity retry stands in for, until the session takes it.
    capacity_failure: Option<Value>,
    /// A capacity retry is waiting for its replacement turn, which continues
    /// this turn's usage and duration instead of starting its own.
    continuing: bool,
    /// The duration of the native turns a capacity retry replaced.
    carried_duration_ms: u64,
    /// The `contextCompaction` item running now (ADR-245).
    compaction: Option<OpenCompaction>,
    /// The conversation's size at the last token report.
    last_context: Option<u64>,
    /// The last terminal error Codex reported in this turn, for a
    /// compaction the turn's end leaves unfinished.
    last_error: Option<String>,
    /// Images generated in this turn that the reply does not show yet.
    images: Vec<String>,
    /// The reply since the first of them, to see which it shows itself.
    image_reply: String,
}

/// A compaction Codex started and has not finished.
#[derive(Clone, Debug)]
struct OpenCompaction {
    /// The context before it, when a report came first.
    pre_tokens: Option<u64>,
    /// The last size reported while it ran: what it left (VT-7).
    post_tokens: Option<u64>,
}

#[derive(Clone, Debug)]
struct ToolMeta {
    name: String,
    summary: String,
    input: Option<Value>,
    started_at: DateTime<Utc>,
}

/// What the person reads when Codex rejected the thread's saved history.
const HISTORY_REJECTED_MESSAGE: &str = "Codex could not verify this thread's saved conversation history. Send the message again to continue in a fresh session with this thread's history.";

/// Whether a Codex failure is the provider rejecting the thread's stored
/// encrypted history (`invalid_encrypted_content`).
///
/// The code can travel as the error's own code, inside Codex's error info, or
/// only in the wrapped provider message, so each is read. The code is
/// specific enough that a plain substring match cannot misfire.
fn rejects_saved_history(error: &Value, message: &str) -> bool {
    const CODE: &str = "invalid_encrypted_content";
    message.contains(CODE)
        || [error, &error["data"], &error["error"]].iter().any(|part| {
            [
                "code",
                "type",
                "codexErrorInfo",
                "additionalDetails",
                "message",
            ]
            .iter()
            .any(|key| {
                part[*key]
                    .as_str()
                    .is_some_and(|value| value.contains(CODE))
            })
        })
}

/// The event a `willRetry` notice raises (ADR-201). Codex writes the count
/// into its message ("Reconnecting... 2/5"), so it is read from there.
fn retry_event(error: &Value) -> HarnessEvent {
    let detail = crate::context::provider_error(error, "");
    let (attempt, max_attempts) = attempt_count(&detail).unzip();
    HarnessEvent::ProviderRetry {
        message: crate::progress::retry_message(
            "Codex",
            Some(&truncate_chars(&detail, OUTPUT_PREVIEW_CHARS)),
        ),
        attempt,
        max_attempts,
        delay_ms: None,
    }
}

/// The first `n/m` count in a retry notice, when it has one.
fn attempt_count(text: &str) -> Option<(u32, u32)> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ':' | '[' | ']'))
        .find_map(|word| {
            let (attempt, max) = word.split_once('/')?;
            let attempt = attempt.parse::<u32>().ok().filter(|n| *n > 0)?;
            let max = max.parse::<u32>().ok().filter(|n| *n >= attempt)?;
            Some((attempt, max))
        })
}

fn is_unauthorized(info: &Value, message: &str) -> bool {
    if info == "unauthorized"
        || info.as_object().is_some_and(|fields| {
            fields
                .values()
                .any(|detail| detail["httpStatusCode"] == 401)
        })
    {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    limit::has_word(&lower, "unauthorized")
        || (limit::has_word(&lower, "401")
            && ["http", "status", "token", "refresh", "login", "sign in"]
                .iter()
                .any(|cue| lower.contains(cue)))
}

impl Default for CodexParser {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexParser {
    /// Creates a parser with no session state.
    pub fn new() -> Self {
        Self {
            home: "~/.codex".into(),
            provider_override: false,
            session_id: None,
            model: None,
            started: false,
            state: AgentState::Idle,
            turn_id: None,
            tool_calls: HashMap::new(),
            agent_deltas: HashSet::new(),
            failed_servers: HashSet::new(),
            touched: Vec::new(),
            last_turn: None,
            usage: Usage::default(),
            usage_emitted: false,
            last_total: None,
            limit_seen: false,
            pending_limit: None,
            error_seen: false,
            progress: crate::progress::ProgressThrottle::default(),
            reasoning: crate::progress::ReasoningGate::default(),
            capacity_retry: false,
            held_error: None,
            capacity_failure: None,
            continuing: false,
            carried_duration_ms: 0,
            compaction: None,
            last_context: None,
            last_error: None,
            images: Vec::new(),
            image_reply: String::new(),
        }
    }

    pub(super) fn for_session(spec: &crate::SessionSpec) -> Self {
        // Resolve relative overrides from the app-server's working directory.
        let env = |name: &str| {
            spec.env_overrides
                .get(name)
                .map(std::ffi::OsString::from)
                .or_else(|| std::env::var_os(name))
        };
        let user =
            env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_else(|| "~".into());
        let home = crate::resolve_home(
            rein_protocol::HarnessKind::Codex,
            std::path::Path::new(&user),
            env("CODEX_HOME").as_deref(),
            Some(&spec.workspace),
        )
        .unwrap_or_else(|_| "~/.codex".into());
        Self {
            home,
            provider_override: super::model_provider(&spec.env_overrides).is_some(),
            ..Self::new()
        }
    }

    /// Feeds one stdout line and returns the events it produced.
    pub fn push_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                return vec![HarnessEvent::Error {
                    message: format!(
                        "unparseable codex output ({error}): {}",
                        truncate_chars(line, DIAGNOSTIC_CHARS)
                    ),
                    retryable: false,
                }];
            }
        };
        self.push_value(&value)
    }

    /// Feeds one already-parsed frame and returns the events it produced.
    pub fn push_value(&mut self, value: &Value) -> Vec<HarnessEvent> {
        if value.get("id").is_some() {
            // Responses and server requests are routed by the session.
            return Vec::new();
        }
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return vec![HarnessEvent::Error {
                message: format!(
                    "unparseable codex output: {}",
                    truncate_chars(&value.to_string(), DIAGNOSTIC_CHARS)
                ),
                retryable: false,
            }];
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        self.on_notification(method, &params)
    }

    /// The Codex thread id, once `thread/started` or a handshake reported it.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The model reported by the thread.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The current agent-state hint.
    pub fn agent_state(&self) -> AgentState {
        self.state
    }

    /// The current turn id, once `turn/started` reported it.
    pub fn turn_id(&self) -> Option<&str> {
        self.turn_id.as_deref()
    }

    /// Paths touched by file-change items so far.
    pub fn touched_paths(&self) -> &[String] {
        &self.touched
    }

    /// The most recent completed turn.
    pub fn last_turn(&self) -> Option<&TurnReport> {
        self.last_turn.as_ref()
    }

    /// Says whether a turn that fails at capacity may continue on a retry
    /// (ADR-212). When it may, its `turn/completed` raises no failure and no
    /// completion, and [`take_capacity_failure`](Self::take_capacity_failure)
    /// returns what failed.
    pub(super) fn set_capacity_retry(&mut self, allowed: bool) {
        self.capacity_retry = allowed;
    }

    /// The capacity failure the last frame continued past, once.
    pub(super) fn take_capacity_failure(&mut self) -> Option<Value> {
        self.capacity_failure.take()
    }

    /// The failure row of a capacity notice whose turn never completed,
    /// because Codex stopped first (ADR-212): shown as it would have been.
    pub(super) fn take_held_notice(&mut self) -> Vec<HarnessEvent> {
        let Some(held) = self.held_error.take() else {
            return Vec::new();
        };
        let message = crate::context::provider_error(&held, "codex reported an error");
        self.terminal_error(&held, &message, false)
    }

    fn on_notification(&mut self, method: &str, params: &Value) -> Vec<HarnessEvent> {
        match method {
            "thread/started" => self.on_thread_started(params),
            "thread/status/changed" => {
                match params["status"]["type"].as_str().unwrap_or_default() {
                    "active" => self.state = AgentState::Thinking,
                    "systemError" => self.state = AgentState::Error,
                    "idle" if self.state == AgentState::Thinking => self.state = AgentState::Idle,
                    _ => {}
                }
                Vec::new()
            }
            "turn/started" => {
                self.turn_id = params["turn"]["id"].as_str().map(str::to_string);
                // A capacity retry's turn continues the person's turn: its
                // usage adds to what the failed attempt already reported.
                if !std::mem::take(&mut self.continuing) {
                    self.usage = Usage::default();
                    self.usage_emitted = false;
                    self.carried_duration_ms = 0;
                    self.images.clear();
                    self.image_reply.clear();
                }
                self.held_error = None;
                self.limit_seen = false;
                self.error_seen = false;
                self.agent_deltas.clear();
                let _ = self.reasoning.close_all();
                self.state = AgentState::Thinking;
                // The provider's own turn id is what a later `thread/fork`
                // names as `lastTurnId`, so the daemon records it with the
                // turn it belongs to.
                self.turn_id
                    .clone()
                    .map(|turn_id| vec![HarnessEvent::NativeTurnId { turn_id }])
                    .unwrap_or_default()
            }
            "item/agentMessage/delta" => {
                let Some(delta) = params["delta"].as_str() else {
                    return Vec::new();
                };
                if let Some(item_id) = params["itemId"].as_str() {
                    self.agent_deltas.insert(item_id.to_string());
                }
                self.state = AgentState::Thinking;
                self.note_reply(delta);
                if delta.is_empty() {
                    Vec::new()
                } else {
                    vec![HarnessEvent::TextDelta {
                        text: delta.to_string(),
                    }]
                }
            }
            "item/reasoning/textDelta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded"
            | "item/plan/delta" => {
                self.state = AgentState::Thinking;
                self.progress.tick().into_iter().collect()
            }
            "item/started" => self.on_item(params, false),
            "item/completed" => self.on_item(params, true),
            "thread/tokenUsage/updated" => self.on_usage(params),
            "account/rateLimits/updated" => {
                self.on_rate_limits(params);
                Vec::new()
            }
            "error" => self.on_error(params),
            "turn/completed" => self.on_turn_completed(params),
            "mcpServer/startupStatus/updated" | "mcpServer/startupStatus" => {
                // A failed optional server does not fail the turn. Keep its
                // private error (which may include headers) out of diagnostics.
                if params["status"] == "failed"
                    && let Some(name) = params["name"].as_str()
                    && self.failed_servers.insert(name.to_owned())
                {
                    if name == "rein" {
                        tracing::warn!("Codex could not start the rein MCP hub");
                    } else if let Some(server) = crate::models::stderr_summary(name) {
                        tracing::warn!(%server, "Codex could not start an MCP server");
                    }
                }
                Vec::new()
            }
            "warning"
            | "configWarning"
            | "account/updated"
            | "remoteControl/status/changed"
            | "thread/closed" => Vec::new(),
            _ => Vec::new(),
        }
    }

    fn on_thread_started(&mut self, params: &Value) -> Vec<HarnessEvent> {
        let thread = &params["thread"];
        if let Some(id) = thread["id"]
            .as_str()
            .or_else(|| thread["sessionId"].as_str())
        {
            self.session_id = Some(id.to_string());
        }
        if let Some(model) = thread["model"].as_str() {
            self.model = Some(model.to_string());
        }
        if self.started {
            return Vec::new();
        }
        let Some(session_id) = self.session_id.clone() else {
            return Vec::new();
        };
        self.started = true;
        self.state = AgentState::Idle;
        vec![HarnessEvent::SessionStarted { session_id }]
    }

    fn on_usage(&mut self, params: &Value) -> Vec<HarnessEvent> {
        let report = &params["tokenUsage"];
        let last = token_usage(&report["last"]);
        let total = token_usage(&report["total"]);
        // `last` is one model request and `total` the whole session. What this
        // report adds is the growth of the total since the previous report:
        // a turn with several requests adds each of them, and a repeated
        // report adds nothing. The first report of a session (or a total that
        // went backwards) has nothing to compare with, so it adds `last`.
        let added = match &self.last_total {
            Some(previous) if total.total_tokens() >= previous.total_tokens() => Usage {
                input_tokens: total.input_tokens.saturating_sub(previous.input_tokens),
                output_tokens: total.output_tokens.saturating_sub(previous.output_tokens),
                cached_input_tokens: total
                    .cached_input_tokens
                    .saturating_sub(previous.cached_input_tokens),
                ..Usage::default()
            },
            _ => last.clone(),
        };
        if total.total_tokens() > 0 {
            self.last_total = Some(total);
        }
        let duration_ms = self.usage.duration_ms;
        self.usage.merge(&added);
        self.usage.duration_ms = duration_ms;
        self.usage_emitted = true;
        self.state = AgentState::Thinking;
        let mut events = Vec::new();
        if added.total_tokens() > 0 {
            events.push(HarnessEvent::Usage { usage: added });
        }
        // The latest request's prompt and reply are what the conversation
        // now holds; the window is the model's.
        let window = report["modelContextWindow"]
            .as_u64()
            .filter(|window| *window > 0);
        // The reported `totalTokens` is the request's size. The report that
        // closes a compaction carries only it, with every part zero (VT-7),
        // so the parts' sum is only the fallback.
        let last_size = match u64_field(&report["last"], "totalTokens") {
            0 => last.total_tokens(),
            reported => reported,
        };
        if last_size > 0 {
            self.last_context = Some(last_size);
            // The last report inside a compaction is what it left (VT-7).
            if let Some(open) = self.compaction.as_mut() {
                open.post_tokens = Some(last_size);
            }
            events.push(HarnessEvent::ContextUsage {
                used_tokens: last_size,
                window,
                source: crate::ContextSource::Request,
            });
        }
        events
    }

    /// A snapshot of the account's windows. One at its limit does not pause
    /// the thread: the turn may still complete, and only its failure says
    /// otherwise.
    fn on_rate_limits(&mut self, params: &Value) {
        let id = &params["rateLimits"]["limitId"];
        if let Some(reset_at) = limit::rate_limit_hit(params, Utc::now()) {
            self.pending_limit = Some(limit::Reached {
                limit: id.clone(),
                reset_at,
            });
        } else if limit::rate_limit_free(params)
            && self
                .pending_limit
                .as_ref()
                .is_some_and(|reached| reached.limit == *id)
        {
            // The window it named is over; its clock says nothing about the
            // next refusal.
            self.pending_limit = None;
        }
    }

    fn on_error(&mut self, params: &Value) -> Vec<HarnessEvent> {
        if params["willRetry"] == true {
            // Codex owns the retry. Only a terminal refusal can pause or
            // fail this turn, and its message must still be shown. The notice
            // is shown on the turn and restarts its request window, so a
            // retry Codex never comes back from still ends (ADR-201). The
            // request it retries is dead, so any reasoning it had open ends
            // here: the retry's own reasoning items open a fresh hold.
            tracing::info!("Codex is retrying the provider request");
            let mut events: Vec<HarnessEvent> = self.reasoning.close_all().into_iter().collect();
            events.push(retry_event(&params["error"]));
            return events;
        }
        let error = &params["error"];
        // A capacity failure may yet be retried by the session (ADR-212), so
        // its notice waits for the turn's end, which decides.
        if is_capacity_failure(error) {
            self.held_error = Some(error.clone());
            return Vec::new();
        }
        let message = crate::context::provider_error(error, "codex reported an error");
        self.last_error = Some(message.clone());
        self.terminal_error(error, &message, false)
    }

    fn terminal_error(
        &mut self,
        error: &Value,
        message: &str,
        retryable: bool,
    ) -> Vec<HarnessEvent> {
        let info = &error["codexErrorInfo"];
        let unauthorized = is_unauthorized(info, message);
        if !unauthorized && let Some(signal) = limit::detect_limit(message, info, Utc::now()) {
            if self.limit_seen {
                return Vec::new();
            }
            self.limit_seen = true;
            self.state = AgentState::RateLimited;
            // The snapshot's clock is structured, the message's is prose. A
            // time that has passed is no reset any more: a resume at it would
            // run at once into the same limit.
            let now = Utc::now();
            let reset_at = self
                .pending_limit
                .as_ref()
                .and_then(|reached| reached.reset_at)
                .filter(|reset| *reset > now)
                .or(signal.reset_at.filter(|reset| *reset > now));
            return vec![HarnessEvent::LimitHit {
                reset_at,
                auto_resume: reset_at.is_some(),
            }];
        }
        if self.error_seen {
            return Vec::new();
        }
        self.error_seen = true;
        self.state = AgentState::Error;
        // The provider can no longer verify the encrypted reasoning this
        // thread saved, and it refuses every later turn the same way (t3code
        // #36643). The daemon drops the native thread, so the next send starts
        // fresh with the history (ADR-200).
        if rejects_saved_history(error, message) {
            return vec![
                HarnessEvent::NativeHistoryRejected {
                    message: truncate_chars(message, OUTPUT_PREVIEW_CHARS),
                },
                HarnessEvent::Error {
                    message: HISTORY_REJECTED_MESSAGE.into(),
                    retryable: true,
                },
            ];
        }
        let message = if unauthorized {
            let detail = crate::models::stderr_summary(message)
                .unwrap_or_else(|| "Codex authentication failed.".into());
            if self.provider_override {
                format!("{detail} Check the provider credentials for this route.")
            } else {
                format!(
                    "{detail} Run `codex login` with CODEX_HOME set to {}.",
                    self.home.display()
                )
            }
        } else {
            truncate_chars(message, OUTPUT_PREVIEW_CHARS)
        };
        vec![HarnessEvent::Error {
            message,
            retryable: retryable && !unauthorized,
        }]
    }

    fn on_item(&mut self, params: &Value, completed: bool) -> Vec<HarnessEvent> {
        let item = &params["item"];
        let id = item["id"].as_str().unwrap_or_default();
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" => {
                self.state = AgentState::Thinking;
                if !completed {
                    return Vec::new();
                }
                if self.agent_deltas.remove(id) {
                    return Vec::new();
                }
                let text = item["text"].as_str().unwrap_or_default();
                self.note_reply(text);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![HarnessEvent::TextDelta {
                        text: text.to_string(),
                    }]
                }
            }
            // Reasoning (with or without summaries, which an API-key account
            // may not get) and a compaction can run for a long time with
            // nothing on the wire: the turn's request window is held from the
            // item's start to its completion (ADR-201).
            kind @ ("reasoning" | "contextCompaction") => {
                if kind == "reasoning" {
                    self.state = AgentState::Thinking;
                }
                let key = format!("{kind}:{id}");
                let edge = if completed {
                    self.reasoning.close(&key)
                } else {
                    self.reasoning.open(key)
                };
                let mut events: Vec<HarnessEvent> = match edge {
                    Some(event) => vec![event],
                    None => self.progress.tick().into_iter().collect(),
                };
                // Codex shows no summary and no counts on the item (VT-7):
                // the counts come from the token reports around it.
                if kind == "contextCompaction" {
                    events.extend(self.on_compaction_item(completed));
                }
                events
            }
            "plan" | "userMessage" | "hookPrompt" | "functionCallOutput" => Vec::new(),
            "commandExecution" => self.on_command(item, completed),
            "fileChange" => self.on_file_change(item, completed),
            "mcpToolCall" => self.on_mcp_tool(item, completed),
            "dynamicToolCall" | "collabAgentToolCall" => self.on_dynamic_tool(item, completed),
            "webSearch" => self.on_web_search(item, completed),
            "imageView" => self.on_image_view(item, completed),
            "imageGeneration" => self.on_image_generation(item, completed),
            _ => Vec::new(),
        }
    }

    /// A `contextCompaction` item started or completed (ADR-245).
    fn on_compaction_item(&mut self, completed: bool) -> Option<HarnessEvent> {
        if !completed {
            self.compaction = Some(OpenCompaction {
                pre_tokens: self.last_context,
                post_tokens: None,
            });
            return Some(HarnessEvent::Compaction {
                trigger: rein_protocol::CompactionTrigger::Auto,
                phase: rein_protocol::CompactionStatus::Running,
                pre_tokens: self.last_context,
                post_tokens: None,
                native_summary: None,
                error: None,
            });
        }
        let open = self.compaction.take().unwrap_or(OpenCompaction {
            pre_tokens: None,
            post_tokens: None,
        });
        Some(HarnessEvent::Compaction {
            trigger: rein_protocol::CompactionTrigger::Auto,
            phase: rein_protocol::CompactionStatus::Completed,
            pre_tokens: open.pre_tokens,
            post_tokens: open.post_tokens,
            native_summary: None,
            error: None,
        })
    }

    fn on_command(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let command = item["command"].as_str().unwrap_or_default();
        let input = json!({
            "command": command,
            "cwd": item["cwd"].clone(),
        });
        self.state = AgentState::RunningTool;
        let status = if completed {
            tool_status(item["status"].as_str())
        } else {
            ToolCallStatus::Running
        };
        let output = if completed {
            item["aggregatedOutput"]
                .as_str()
                .filter(|output| !output.trim().is_empty())
                .map(|output| crate::command_output::preview(output, None))
        } else {
            None
        };
        self.tool_event(
            item,
            "command",
            &truncate_chars(command.trim(), SUMMARY_CHARS),
            Some(input),
            status,
            output,
        )
    }

    fn on_file_change(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let paths = file_change_paths(item);
        for path in &paths {
            if !self.touched.contains(path) {
                self.touched.push(path.clone());
            }
        }
        self.state = AgentState::Editing;
        let summary = truncate_chars(&paths.join(", "), SUMMARY_CHARS);
        let input = json!({ "changes": item["changes"].clone() });
        let status = if completed {
            tool_status(item["status"].as_str())
        } else {
            ToolCallStatus::Running
        };
        self.tool_event(item, "apply_patch", &summary, Some(input), status, None)
    }

    fn on_mcp_tool(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let server = item["server"].as_str().unwrap_or("mcp");
        let tool = item["tool"].as_str().unwrap_or("tool");
        let name = format!("mcp__{server}__{tool}");
        let summary = input_summary(&item["arguments"]);
        let input = Some(item["arguments"].clone()).filter(|value| !value.is_null());
        let status = if completed {
            tool_status(item["status"].as_str())
        } else {
            ToolCallStatus::Running
        };
        let output = if completed {
            item["result"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    item["error"]
                        .as_str()
                        .map(|error| truncate_chars(error, OUTPUT_PREVIEW_CHARS))
                })
                .or_else(|| (!item["result"].is_null()).then(|| value_preview(&item["result"])))
        } else {
            None
        };
        self.state = AgentState::RunningTool;
        self.tool_event(item, &name, &summary, input, status, output)
    }

    fn on_dynamic_tool(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let name = item["tool"].as_str().unwrap_or("tool");
        let summary = input_summary(&item["arguments"]);
        let input = Some(item["arguments"].clone()).filter(|value| !value.is_null());
        let status = if completed {
            tool_status(item["status"].as_str())
        } else {
            ToolCallStatus::Running
        };
        let output = if completed && !item["contentItems"].is_null() {
            Some(value_preview(&item["contentItems"]))
        } else {
            None
        };
        self.state = AgentState::RunningTool;
        self.tool_event(item, name, &summary, input, status, output)
    }

    fn on_web_search(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let query = item["query"].as_str().unwrap_or_default();
        let input = json!({ "query": query });
        let status = if completed {
            ToolCallStatus::Completed
        } else {
            ToolCallStatus::Running
        };
        let output = if completed && !item["results"].is_null() {
            Some(value_preview(&item["results"]))
        } else {
            None
        };
        self.state = AgentState::Searching;
        self.tool_event(
            item,
            "web_search",
            &truncate_chars(query.trim(), SUMMARY_CHARS),
            Some(input),
            status,
            output,
        )
    }

    fn on_image_view(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let path = item["path"].as_str().unwrap_or_default();
        let input = json!({ "path": path });
        let status = if completed {
            ToolCallStatus::Completed
        } else {
            ToolCallStatus::Running
        };
        self.state = AgentState::Reading;
        self.tool_event(
            item,
            "image_view",
            &truncate_chars(path, SUMMARY_CHARS),
            Some(input),
            status,
            None,
        )
    }

    /// Codex generates an image (ADR-252). The picture itself reaches the
    /// thread through the reply, at the turn's end.
    fn on_image_generation(&mut self, item: &Value, completed: bool) -> Vec<HarnessEvent> {
        let prompt = item["revisedPrompt"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let input = (!prompt.is_empty()).then(|| json!({ "prompt": prompt }));
        let (status, output) = if completed {
            let outcome = image_generation_outcome(item);
            if let Ok(Some(path)) = &outcome
                && !self.images.contains(path)
            {
                self.images.push(path.clone());
            }
            match outcome {
                Ok(path) => (ToolCallStatus::Completed, path),
                Err(reason) => (ToolCallStatus::Failed, Some(reason)),
            }
        } else {
            (ToolCallStatus::Running, None)
        };
        self.state = AgentState::RunningTool;
        self.tool_event(
            item,
            "image_generation",
            &truncate_chars(&prompt, SUMMARY_CHARS),
            input,
            status,
            output,
        )
    }

    /// Keeps the reply written after an image was made.
    fn note_reply(&mut self, text: &str) {
        if !self.images.is_empty() {
            self.image_reply.push_str(text);
        }
    }

    /// The turn's generated images its reply does not show, as Markdown images
    /// with their absolute paths: the thread's daemon copies a file an
    /// assistant message names (ADR-128). Decided at the turn's end, since the
    /// agent may show them itself in its last words.
    fn unshown_images(&mut self) -> Option<HarnessEvent> {
        let reply = std::mem::take(&mut self.image_reply);
        let lines: Vec<String> = std::mem::take(&mut self.images)
            .iter()
            .filter(|path| !shows_image(&reply, path))
            .filter_map(|path| image_line(path))
            .collect();
        (!lines.is_empty()).then(|| HarnessEvent::TextDelta {
            text: format!("\n\n{}\n", lines.join("\n\n")),
        })
    }

    /// The files an open `fileChange` item changes, for the approval that asks
    /// about it: the request itself names only the item (ADR-252).
    pub(super) fn open_file_changes(&self, item_id: &str) -> Option<String> {
        let meta = self.tool_calls.get(item_id)?;
        describe_file_changes(&meta.input.as_ref()?["changes"])
    }

    fn tool_event(
        &mut self,
        item: &Value,
        name: &str,
        summary: &str,
        input: Option<Value>,
        status: ToolCallStatus,
        output: Option<String>,
    ) -> Vec<HarnessEvent> {
        let Some(id) = item["id"].as_str() else {
            return Vec::new();
        };
        let (started_at, name, summary) = if status == ToolCallStatus::Running {
            let started_at = Utc::now();
            self.tool_calls.insert(
                id.to_string(),
                ToolMeta {
                    name: name.to_string(),
                    summary: summary.to_string(),
                    input: input.clone(),
                    started_at,
                },
            );
            (started_at, name.to_string(), summary.to_string())
        } else {
            match self.tool_calls.remove(id) {
                Some(meta) => (
                    meta.started_at,
                    meta.name,
                    if meta.summary.is_empty() {
                        summary.to_string()
                    } else {
                        meta.summary
                    },
                ),
                None => (Utc::now(), name.to_string(), summary.to_string()),
            }
        };
        let completed_at = (status != ToolCallStatus::Running).then(Utc::now);
        let input = input.or_else(|| self.tool_calls.get(id).and_then(|meta| meta.input.clone()));
        // Codex reports file edits as `fileChange` unified diffs (kept in the
        // input); it has no search tool, so only edits get stats.
        let stats = (status == ToolCallStatus::Completed)
            .then(|| crate::stats::derive(&name, input.as_ref(), output.as_deref(), None))
            .flatten();
        vec![HarnessEvent::ToolCall {
            tool_call: ToolCall {
                tool_call_id: id.to_string(),
                name,
                status,
                summary,
                input,
                output,
                started_at,
                completed_at,
                stats,
                is_command: None,
                mcp_app: None,
            },
        }]
    }

    fn on_turn_completed(&mut self, params: &Value) -> Vec<HarnessEvent> {
        // The turn's end closes whatever reasoning was open. The edge is sent
        // too, so the daemon never relies on the turn boundary to drop a hold.
        let closed = self.reasoning.close_all();
        let turn = &params["turn"];
        let status_text = turn["status"].as_str().unwrap_or("failed");
        let held = self.held_error.take();
        if status_text == "failed" && self.capacity_retry {
            let failure = held
                .iter()
                .chain(std::iter::once(&turn["error"]))
                .find(|error| is_capacity_failure(error))
                .cloned();
            if let Some(failure) = failure {
                return self.continue_after_capacity_failure(closed, turn, failure);
            }
        }
        let error_message = turn
            .get("error")
            .filter(|error| !error.is_null())
            .map(|error| crate::context::provider_error(error, ""));
        // The attempts a capacity retry replaced count too, also when this
        // end carries no timing of its own (a Stop during the backoff, or a
        // retry Codex refused).
        let duration_ms = turn["durationMs"]
            .as_u64()
            .or_else(|| duration_from_timestamps(turn))
            .unwrap_or(self.usage.duration_ms)
            .saturating_add(self.carried_duration_ms);
        self.usage.duration_ms = duration_ms;
        self.carried_duration_ms = 0;
        self.continuing = false;

        let mut events: Vec<HarnessEvent> = closed.into_iter().collect();
        events.extend(self.unshown_images());
        // A held capacity notice is reported as it would have been, first.
        if let Some(held) = held {
            let message = crate::context::provider_error(&held, "codex reported an error");
            events.extend(self.terminal_error(&held, &message, false));
        }
        if status_text == "failed" {
            events.extend(self.terminal_error(
                &turn["error"],
                error_message.as_deref().unwrap_or_default(),
                true,
            ));
        } else {
            self.state = AgentState::Done;
        }

        let status = match status_text {
            "completed" => TurnStatus::Completed,
            "interrupted" => TurnStatus::Interrupted,
            _ => TurnStatus::Failed,
        };
        let is_error = status == TurnStatus::Failed;

        self.last_turn = Some(TurnReport {
            num_turns: 1,
            duration_ms,
            duration_api_ms: 0,
            cost_micros: 0,
            is_error,
            stop_reason: error_message.clone(),
            subtype: Some(status_text.to_string()),
        });

        let usage = self.usage.clone();
        if !self.usage_emitted && usage.total_tokens() > 0 {
            events.push(HarnessEvent::Usage {
                usage: usage.clone(),
            });
        }
        events.extend(self.close_open_tools(status));
        // A compaction the turn ended without completing failed: the remote
        // compaction's error path has no `item/completed` (VT-7).
        if let Some(open) = self.compaction.take() {
            let error = error_message
                .clone()
                .filter(|message| !message.trim().is_empty())
                .or_else(|| self.last_error.clone())
                .unwrap_or_else(|| "Codex ended the turn before the compaction finished".into());
            events.push(HarnessEvent::Compaction {
                trigger: rein_protocol::CompactionTrigger::Auto,
                phase: if status == TurnStatus::Interrupted {
                    rein_protocol::CompactionStatus::Stopped
                } else {
                    rein_protocol::CompactionStatus::Failed
                },
                pre_tokens: open.pre_tokens,
                post_tokens: None,
                native_summary: None,
                error: (status != TurnStatus::Interrupted).then_some(error),
            });
        }
        self.last_error = None;
        events.push(HarnessEvent::TurnCompleted { status, usage });

        self.limit_seen = false;
        self.pending_limit = None;
        self.error_seen = false;
        self.usage_emitted = false;
        self.agent_deltas.clear();
        self.turn_id = None;
        events
    }

    /// Ends a native turn that failed at capacity without ending the
    /// person's turn: the session retries it with empty input (ADR-212).
    /// Its tools are closed, since the attempt that ran them is over, and its
    /// usage and duration carry into the replacement.
    fn continue_after_capacity_failure(
        &mut self,
        closed: Option<HarnessEvent>,
        turn: &Value,
        failure: Value,
    ) -> Vec<HarnessEvent> {
        self.carried_duration_ms += turn["durationMs"]
            .as_u64()
            .or_else(|| duration_from_timestamps(turn))
            .unwrap_or(0);
        let mut events: Vec<HarnessEvent> = closed.into_iter().collect();
        events.extend(self.close_open_tools(TurnStatus::Failed));
        self.capacity_failure = Some(failure);
        self.continuing = true;
        self.state = AgentState::Thinking;
        self.limit_seen = false;
        self.error_seen = false;
        self.agent_deltas.clear();
        self.turn_id = None;
        events
    }

    /// Fails every tool the turn left open.
    ///
    /// Codex can omit item/completed, even on a successful turn. A missing
    /// result is never evidence that the command succeeded.
    fn close_open_tools(&mut self, status: TurnStatus) -> Vec<HarnessEvent> {
        let completed_at = Utc::now();
        self.tool_calls
            .drain()
            .map(|(tool_call_id, meta)| HarnessEvent::ToolCall {
                tool_call: ToolCall {
                    tool_call_id,
                    name: meta.name,
                    status: ToolCallStatus::Failed,
                    summary: meta.summary,
                    input: meta.input,
                    output: Some(if status == TurnStatus::Interrupted {
                        "Interrupted".into()
                    } else {
                        "Codex ended the turn without reporting a tool result".into()
                    }),
                    started_at: meta.started_at,
                    completed_at: Some(completed_at),
                    stats: None,
                    is_command: None,
                    mcp_app: None,
                },
            })
            .collect()
    }
}

/// Whether Codex failed because the selected model is at capacity
/// (`serverOverloaded`), which a retry of the same turn can get past
/// (ADR-212). Codex writes unit variants as strings; the object form is read
/// too, so a variant that gains details is still recognised.
pub(super) fn is_capacity_failure(error: &Value) -> bool {
    const CODE: &str = "serverOverloaded";
    let info = &error["codexErrorInfo"];
    info.as_str() == Some(CODE) || info.get(CODE).is_some()
}

/// One server-initiated approval request, normalised for the session.
#[derive(Clone, Debug)]
pub struct ApprovalRequest {
    /// Opaque id echoed back by [`crate::HarnessSession::respond_approval`].
    pub approval_id: String,
    /// The JSON-RPC method that raised the request.
    pub method: String,
    /// What kind of hand is raised.
    pub kind: ApprovalKind,
    /// What the harness wants to do.
    pub prompt: String,
    /// Selectable answers.
    pub options: Vec<ApprovalOption>,
}

impl ApprovalRequest {
    /// Builds the event the daemon projects from this request.
    pub fn event(&self) -> HarnessEvent {
        HarnessEvent::ApprovalRequested {
            approval_id: self.approval_id.clone(),
            kind: self.kind,
            prompt: self.prompt.clone(),
            options: self.options.clone(),
            native_subagent: None,
            questions: Vec::new(),
        }
    }
}

// The ordinary question card journals its answer and sends one answer to
// every question in the batch. A single secret makes that unsafe for all.
pub(super) fn asks_for_secret(method: &str, params: &Value) -> bool {
    method == "item/tool/requestUserInput"
        && params["questions"]
            .as_array()
            .is_some_and(|questions| questions.iter().any(|q| q["isSecret"] == true))
}

/// Normalises a server-initiated Codex request into an approval.
///
/// Returns `None` for server requests the adapter does not implement (dynamic
/// tools, attestation, ChatGPT token refresh); the session answers those with a
/// JSON-RPC `method not found` error so Codex does not hang. A secret
/// question also returns `None` and gets a private-card instruction.
pub fn approval_from_request(method: &str, params: &Value) -> Option<ApprovalRequest> {
    if asks_for_secret(method, params) {
        return None;
    }
    match method {
        "item/commandExecution/requestApproval" => {
            let item_id = params["itemId"].as_str()?;
            let approval_id = params["approvalId"].as_str().unwrap_or(item_id).to_string();
            let command = params["command"].as_str().unwrap_or("a command");
            let prompt = match params["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
            {
                Some(reason) => format!("{command}\n{reason}"),
                None => command.to_string(),
            };
            Some(ApprovalRequest {
                approval_id,
                method: method.to_string(),
                kind: ApprovalKind::Command,
                prompt,
                options: command_options(params),
            })
        }
        "item/fileChange/requestApproval" => {
            let item_id = params["itemId"].as_str()?;
            let prompt = file_change_prompt(params, None);
            Some(ApprovalRequest {
                approval_id: item_id.to_string(),
                method: method.to_string(),
                kind: ApprovalKind::FileChange,
                prompt,
                options: file_change_options(params),
            })
        }
        "item/permissions/requestApproval" => {
            let item_id = params["itemId"].as_str()?;
            let prompt = params["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "Grant additional permissions: {}",
                        value_preview(&params["permissions"])
                    )
                });
            Some(ApprovalRequest {
                approval_id: item_id.to_string(),
                method: method.to_string(),
                kind: ApprovalKind::Permission,
                prompt,
                options: standard_options(),
            })
        }
        "item/tool/requestUserInput" => {
            let item_id = params["itemId"].as_str()?;
            let questions = params["questions"].as_array();
            let prompt = questions
                .and_then(|questions| {
                    questions
                        .iter()
                        .map(|question| {
                            let header = question["header"].as_str().unwrap_or_default();
                            let question = question["question"].as_str().unwrap_or_default();
                            if header.is_empty() {
                                question.to_string()
                            } else {
                                format!("{header}: {question}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                        .into()
                })
                .filter(|prompt: &String| !prompt.trim().is_empty())
                .unwrap_or_else(|| "Answer the agent's question".to_string());
            let options = questions
                .and_then(|questions| questions.first())
                .and_then(|question| question["options"].as_array())
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| {
                            let label = option["label"].as_str()?;
                            Some(ApprovalOption {
                                id: label.to_string(),
                                label: label.to_string(),
                                decision: None,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some(ApprovalRequest {
                approval_id: item_id.to_string(),
                method: method.to_string(),
                kind: ApprovalKind::Question,
                prompt,
                options,
            })
        }
        "applyPatchApproval" => {
            let call_id = params["callId"].as_str()?;
            let paths = params["fileChanges"]
                .as_object()
                .map(|changes| changes.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let prompt = params["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if paths.is_empty() {
                        "Apply the requested patch".to_string()
                    } else {
                        format!("Apply the requested patch to {paths}")
                    }
                });
            Some(ApprovalRequest {
                approval_id: call_id.to_string(),
                method: method.to_string(),
                kind: ApprovalKind::FileChange,
                prompt,
                options: legacy_options(),
            })
        }
        "execCommandApproval" => {
            let call_id = params["callId"].as_str()?;
            let approval_id = params["approvalId"].as_str().unwrap_or(call_id).to_string();
            let command = params["command"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|command| !command.is_empty())
                .unwrap_or_else(|| "a command".to_string());
            Some(ApprovalRequest {
                approval_id,
                method: method.to_string(),
                kind: ApprovalKind::Command,
                prompt: command,
                options: legacy_options(),
            })
        }
        _ => None,
    }
}

/// The text of a file-change approval: the files (`files`, from the item the
/// request names), the folder it would open for the rest of the session, then
/// Codex's reason.
pub(super) fn file_change_prompt(params: &Value, files: Option<String>) -> String {
    let field = |key: &str| {
        params[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let mut lines: Vec<String> = files.into_iter().collect();
    if let Some(root) = field("grantRoot") {
        lines.push(format!(
            "Allow writes anywhere in {root} for the rest of this session"
        ));
    }
    lines.extend(field("reason").map(str::to_owned));
    if lines.is_empty() {
        "Apply the requested file changes".to_owned()
    } else {
        lines.join("\n")
    }
}

/// Names a patch's files and what happens to each: "Edit src/a.rs, create
/// src/b.rs (+3 more)". A verb is written where it changes.
pub(super) fn describe_file_changes(changes: &Value) -> Option<String> {
    let mut parts = Vec::new();
    let mut last_verb = "";
    let mut more = 0_usize;
    for change in changes.as_array()? {
        let Some(path) = change["path"].as_str().filter(|path| !path.is_empty()) else {
            continue;
        };
        if parts.len() == PROMPT_FILES {
            more += 1;
            continue;
        }
        let kind = &change["kind"];
        let moved = kind["move_path"]
            .as_str()
            .filter(|to| !to.is_empty() && *to != path);
        let verb = match kind["type"].as_str().or_else(|| kind.as_str()) {
            Some("add") => "create",
            Some("delete") => "delete",
            _ if moved.is_some() => "move",
            _ => "edit",
        };
        let target = match moved {
            Some(to) if verb == "move" => format!("{path} to {to}"),
            _ => path.to_owned(),
        };
        parts.push(if verb == last_verb {
            target
        } else {
            format!("{verb} {target}")
        });
        last_verb = verb;
    }
    let mut text = parts.join(", ");
    // The verbs are ASCII, so the first byte is the first letter.
    text.get_mut(..1)?.make_ascii_uppercase();
    if more > 0 {
        text.push_str(&format!(" (+{more} more)"));
    }
    Some(text)
}

/// How an image generation ended: its file when Codex saved one, else why it
/// failed. Reads the app-server's item and both shapes a rollout keeps
/// (`saved_path` for the hosted tool, `savedPath` for Codex's own).
pub(crate) fn image_generation_outcome(item: &Value) -> Result<Option<String>, String> {
    let failure = &item["failure"];
    if !failure.is_null() {
        return Err(match failure["type"].as_str() {
            Some("usageLimitExceeded") => {
                match failure["resetsAt"]
                    .as_i64()
                    .and_then(|at| DateTime::<Utc>::from_timestamp(at, 0))
                {
                    Some(at) => format!(
                        "The image generation limit is reached. It resets at {}.",
                        at.format("%Y-%m-%d %H:%M UTC")
                    ),
                    None => "The image generation limit is reached.".to_owned(),
                }
            }
            Some(kind) => format!("Image generation failed: {kind}"),
            None => "Image generation failed".to_owned(),
        });
    }
    match item["status"].as_str().unwrap_or_default() {
        "failed" => Err("Image generation failed".to_owned()),
        "cancelled" => Err("Image generation was cancelled".to_owned()),
        // The hosted tool can complete an item still marked "generating".
        _ => Ok(item["savedPath"]
            .as_str()
            .or_else(|| item["saved_path"].as_str())
            .filter(|path| !path.trim().is_empty())
            .map(str::to_owned)),
    }
}

/// A Markdown image of a local file, or `None` for a path Markdown cannot
/// name. The daemon decodes `%` and cuts at `#`, so both are written encoded.
/// Markdown drops a backslash before punctuation (`C:\Users\me\.codex`), so a
/// Windows path is written with slashes.
fn image_line(path: &str) -> Option<String> {
    if path.contains(['<', '>', '\n', '\r']) {
        return None;
    }
    let slash = if path.as_bytes().get(1) == Some(&b':') {
        "/"
    } else {
        "%5C"
    };
    let target = path
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('\\', slash);
    Some(format!("![Generated image](<{target}>)"))
}

/// Whether `text` already shows `path` as a Markdown image. A path only named
/// or linked shows no picture.
fn shows_image(text: &str, path: &str) -> bool {
    let plain = |text: &str| text.replace("%20", " ").replace('\\', "/");
    let (text, path) = (plain(text), plain(path));
    text.match_indices(&path).any(|(at, _)| {
        let before = text[..at].trim_end_matches('<');
        before
            .strip_suffix("](")
            .and_then(|before| before.rfind('[').map(|open| &before[..open]))
            .is_some_and(|before| before.ends_with('!'))
    })
}

/// Builds the full JSON-RPC response frame for an approval decision.
///
/// Modern command and file-change prompts accept `accept`, `acceptForSession`,
/// `decline` and `cancel`. Legacy `execCommandApproval`/`applyPatchApproval`
/// prompts accept the older `ReviewDecision` shape. Permission questions that
/// the schema only models as a grant are answered with a JSON-RPC error when
/// the user declines.
pub fn approval_response(
    rpc_id: &Value,
    method: &str,
    params: &Value,
    decision: ApprovalDecision,
    option_id: Option<&str>,
) -> Value {
    if asks_for_secret(method, params) {
        return json_rpc_error(
            rpc_id,
            "Use Rein's request_secret tool for private input if available. Never ask for secrets in chat or ordinary questions.",
        );
    }
    // A command or patch option that is itself a denial or a cancel decides
    // so, whatever decision an older client sent with it. (A question's
    // option is its answer text, and is never read that way.)
    let decided = match (decision, option_id) {
        (ApprovalDecision::Approve, Some(option)) => option_decision(option),
        (decision, _) => decision,
    };
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            let selected = match decided {
                ApprovalDecision::Approve => match option_id {
                    Some("acceptForSession") => "acceptForSession",
                    _ => "accept",
                },
                ApprovalDecision::Deny => "decline",
                ApprovalDecision::Cancel => "cancel",
            };
            json!({ "id": rpc_id, "result": { "decision": selected } })
        }
        "item/permissions/requestApproval" => match decided {
            ApprovalDecision::Approve => {
                let permissions = params["permissions"].clone();
                json!({
                    "id": rpc_id,
                    "result": { "permissions": permissions, "scope": "turn" }
                })
            }
            _ => json_rpc_error(rpc_id, "permission denied by user"),
        },
        "item/tool/requestUserInput" => match decision {
            ApprovalDecision::Approve => {
                let answer = option_id.unwrap_or_default();
                let mut answers = serde_json::Map::new();
                if let Some(questions) = params["questions"].as_array() {
                    for question in questions {
                        if let Some(id) = question["id"].as_str() {
                            answers.insert(id.to_string(), json!({ "answers": [answer] }));
                        }
                    }
                }
                json!({ "id": rpc_id, "result": { "answers": answers } })
            }
            _ => json_rpc_error(rpc_id, "user declined to answer"),
        },
        "applyPatchApproval" | "execCommandApproval" => {
            let decision = match decided {
                ApprovalDecision::Approve => match option_id {
                    Some("approved_for_session") => json!("approved_for_session"),
                    _ => json!("approved"),
                },
                ApprovalDecision::Deny => json!({ "denied": { "rejection": "denied by user" } }),
                ApprovalDecision::Cancel => json!("abort"),
            };
            json!({ "id": rpc_id, "result": { "decision": decision } })
        }
        _ => json_rpc_error(rpc_id, "unsupported approval request"),
    }
}

fn command_options(params: &Value) -> Vec<ApprovalOption> {
    let decisions = params["availableDecisions"]
        .as_array()
        .map(|decisions| {
            decisions
                .iter()
                .filter_map(|decision| match decision {
                    Value::String(id) => {
                        let (id, label) = match id.as_str() {
                            "accept" => ("accept", "Approve"),
                            "acceptForSession" => ("acceptForSession", "Approve for session"),
                            "decline" => ("decline", "Deny"),
                            "cancel" => ("cancel", "Cancel"),
                            _ => return None,
                        };
                        Some(ApprovalOption {
                            id: id.to_string(),
                            label: label.to_string(),
                            decision: None,
                        })
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if decisions.is_empty() {
        standard_options()
    } else {
        with_decisions(decisions)
    }
}

/// What choosing a Codex option decides: its "Deny" and "Cancel" options are
/// a denial and a cancel, never an approval.
fn option_decision(id: &str) -> ApprovalDecision {
    match id {
        "decline" | "denied" => ApprovalDecision::Deny,
        "cancel" | "abort" => ApprovalDecision::Cancel,
        _ => ApprovalDecision::Approve,
    }
}

fn with_decisions(options: Vec<ApprovalOption>) -> Vec<ApprovalOption> {
    options
        .into_iter()
        .map(|option| ApprovalOption {
            decision: Some(option_decision(&option.id)),
            ..option
        })
        .collect()
}

fn file_change_options(params: &Value) -> Vec<ApprovalOption> {
    // The file-change schema has no availableDecisions; the full decision set
    // is always valid.
    let _ = params;
    standard_options()
}

fn standard_options() -> Vec<ApprovalOption> {
    with_decisions(vec![
        ApprovalOption {
            id: "accept".into(),
            label: "Approve".into(),
            decision: None,
        },
        ApprovalOption {
            id: "acceptForSession".into(),
            label: "Approve for session".into(),
            decision: None,
        },
        ApprovalOption {
            id: "decline".into(),
            label: "Deny".into(),
            decision: None,
        },
        ApprovalOption {
            id: "cancel".into(),
            label: "Cancel".into(),
            decision: None,
        },
    ])
}

fn legacy_options() -> Vec<ApprovalOption> {
    with_decisions(vec![
        ApprovalOption {
            id: "approved".into(),
            label: "Approve".into(),
            decision: None,
        },
        ApprovalOption {
            id: "approved_for_session".into(),
            label: "Approve for session".into(),
            decision: None,
        },
        ApprovalOption {
            id: "denied".into(),
            label: "Deny".into(),
            decision: None,
        },
        ApprovalOption {
            id: "abort".into(),
            label: "Abort turn".into(),
            decision: None,
        },
    ])
}

pub(super) fn json_rpc_error(id: &Value, message: &str) -> Value {
    json!({
        "id": id,
        "error": { "code": -32000, "message": message }
    })
}

fn tool_status(status: Option<&str>) -> ToolCallStatus {
    match status {
        Some("completed") => ToolCallStatus::Completed,
        Some("failed") => ToolCallStatus::Failed,
        Some("declined") => ToolCallStatus::Denied,
        _ => ToolCallStatus::Running,
    }
}

fn file_change_paths(item: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(changes) = item["changes"].as_array() {
        for change in changes {
            if let Some(path) = change["path"].as_str()
                && !path.is_empty()
                && !paths.contains(&path.to_string())
            {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

fn duration_from_timestamps(turn: &Value) -> Option<u64> {
    let started = turn["startedAt"].as_i64()?;
    let completed = turn["completedAt"].as_i64()?;
    u64::try_from((completed - started).max(0))
        .ok()
        .map(|seconds| seconds.saturating_mul(1_000))
}

/// One of Codex's token breakdowns (`last` or `total`). Codex counts cached
/// input inside `inputTokens`, as rein does.
fn token_usage(value: &Value) -> Usage {
    Usage {
        input_tokens: u64_field(value, "inputTokens"),
        output_tokens: u64_field(value, "outputTokens"),
        cached_input_tokens: u64_field(value, "cachedInputTokens"),
        ..Usage::default()
    }
}

fn u64_field(value: &Value, key: &str) -> u64 {
    value[key]
        .as_u64()
        .or_else(|| value[key].as_f64().map(|value| value as u64))
        .unwrap_or(0)
}

fn value_preview(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => truncate_chars(text.trim(), OUTPUT_PREVIEW_CHARS),
        other => truncate_chars(&other.to_string(), OUTPUT_PREVIEW_CHARS),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item_started(item: Value) -> Value {
        json!({
            "item": item,
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 1_794_548_672_613i64
        })
    }

    #[test]
    fn a_started_turn_reports_the_providers_own_turn_id() {
        let mut parser = CodexParser::new();
        let events = parser.push_value(&json!({
            "method": "turn/started",
            "params": {
                "threadId": "thread-1",
                "turn": { "id": "turn-provider-7" }
            }
        }));
        assert_eq!(
            events,
            vec![HarnessEvent::NativeTurnId {
                turn_id: "turn-provider-7".into()
            }],
            "the daemon records the id a later fork copies through"
        );
    }

    #[test]
    fn agent_message_deltas_are_not_duplicated_by_the_completed_item() {
        let mut parser = CodexParser::new();
        parser.push_value(&json!({
            "method": "thread/started",
            "params": { "thread": { "id": "thread-1", "model": "gpt-6.1-sol" } }
        }));
        let delta = parser.push_value(&json!({
            "method": "item/agentMessage/delta",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "agent-1",
                "delta": "pong"
            }
        }));
        assert_eq!(
            delta,
            vec![HarnessEvent::TextDelta {
                text: "pong".into()
            }]
        );
        let completed = parser.push_value(&json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1_794_548_674_063i64,
                "item": { "type": "agentMessage", "id": "agent-1", "text": "pong" }
            }
        }));
        assert!(completed.is_empty());
    }

    #[test]
    fn an_mcp_call_summarises_its_arguments_as_words_not_json() {
        let mut parser = CodexParser::new();
        let events = parser.push_value(&json!({
            "method": "item/started",
            "params": item_started(json!({
                "type": "mcpToolCall",
                "id": "mcp-1",
                "server": "github",
                "tool": "create_issue",
                "arguments": { "owner": "rein", "title": "Flaky auth test", "draft": true },
                "status": "inProgress"
            }))
        }));
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::ToolCall { tool_call }]
                if tool_call.name == "mcp__github__create_issue"
                    && tool_call.summary == "Flaky auth test"
        ));

        let silent = parser.push_value(&json!({
            "method": "item/started",
            "params": item_started(json!({
                "type": "dynamicToolCall",
                "id": "dyn-1",
                "tool": "sleep",
                "arguments": { "seconds": 5 },
                "status": "inProgress"
            }))
        }));
        assert!(matches!(
            silent.as_slice(),
            [HarnessEvent::ToolCall { tool_call }] if tool_call.summary.is_empty()
        ));
    }

    #[test]
    fn command_and_file_change_items_become_tool_calls() {
        let mut parser = CodexParser::new();
        let started = parser.push_value(&json!({
            "method": "item/started",
            "params": item_started(json!({
                "type": "commandExecution",
                "id": "cmd-1",
                "command": "ls",
                "cwd": "/workspace",
                "status": "inProgress"
            }))
        }));
        assert!(matches!(
            started.as_slice(),
            [HarnessEvent::ToolCall { tool_call }]
                if tool_call.status == ToolCallStatus::Running
                    && tool_call.summary == "ls"
        ));

        let completed = parser.push_value(&json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "type": "commandExecution",
                    "id": "cmd-1",
                    "command": "ls",
                    "cwd": "/workspace",
                    "status": "completed",
                    "exitCode": 0,
                    "aggregatedOutput": "a.rs\n"
                },
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1_794_548_672_700i64
            }
        }));
        assert!(matches!(
            completed.as_slice(),
            [HarnessEvent::ToolCall { tool_call }]
                if tool_call.status == ToolCallStatus::Completed
                    && tool_call.output.as_deref() == Some("a.rs")
        ));

        let file = parser.push_value(&json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "type": "fileChange",
                    "id": "patch-1",
                    "status": "completed",
                    "changes": [{"path": "/workspace/a.rs", "diff": "@@", "kind": "update"}]
                },
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1_794_548_672_800i64
            }
        }));
        assert!(matches!(
            file.as_slice(),
            [HarnessEvent::ToolCall { tool_call }]
                if tool_call.status == ToolCallStatus::Completed
                    && tool_call.summary == "/workspace/a.rs"
        ));
        assert_eq!(parser.touched_paths(), ["/workspace/a.rs".to_string()]);
    }

    #[test]
    fn a_secret_anywhere_in_a_codex_batch_never_opens_an_ordinary_question() {
        let method = "item/tool/requestUserInput";
        let mut params = json!({"itemId":"ask","questions":[
            {"id":"a","question":"Which account?"},
            {"id":"b","question":"PIN?","isSecret":true}
        ]});
        assert!(approval_from_request(method, &params).is_none());
        let frame = approval_response(
            &json!(23),
            method,
            &params,
            ApprovalDecision::Approve,
            Some("private-input"),
        );
        assert_eq!(frame["id"], 23);
        assert!(
            frame["error"]["message"]
                .as_str()
                .unwrap()
                .contains("request_secret")
        );
        assert!(!frame.to_string().contains("private-input"));
        params["questions"][1]["isSecret"] = json!(false);
        assert_eq!(
            approval_from_request(method, &params).unwrap().kind,
            ApprovalKind::Question
        );
    }

    #[test]
    fn approval_requests_expose_the_decision_options() {
        let request = approval_from_request(
            "item/commandExecution/requestApproval",
            &json!({
                "itemId": "cmd-1",
                "command": "cargo test",
                "reason": "needs network",
                "availableDecisions": ["accept", "acceptForSession", "decline", "cancel"]
            }),
        )
        .expect("approval");
        assert_eq!(request.kind, ApprovalKind::Command);
        assert_eq!(request.prompt, "cargo test\nneeds network");
        assert_eq!(request.options.len(), 4);
        assert_eq!(request.options[1].id, "acceptForSession");

        let response = approval_response(
            &json!(7),
            "item/commandExecution/requestApproval",
            &json!({}),
            ApprovalDecision::Approve,
            Some("acceptForSession"),
        );
        assert_eq!(response["result"]["decision"], "acceptForSession");
    }

    /// Codex's Deny and Cancel options say so, and choosing one declines or
    /// cancels: it is never sent as an approval.
    #[test]
    fn deny_and_cancel_options_decide_as_themselves() {
        let request = approval_from_request(
            "item/commandExecution/requestApproval",
            &json!({
                "itemId": "cmd-1",
                "command": "rm -rf build",
                "availableDecisions": ["accept", "decline", "cancel"]
            }),
        )
        .expect("approval");
        let decisions: Vec<(&str, Option<ApprovalDecision>)> = request
            .options
            .iter()
            .map(|option| (option.id.as_str(), option.decision))
            .collect();
        assert_eq!(
            decisions,
            [
                ("accept", Some(ApprovalDecision::Approve)),
                ("decline", Some(ApprovalDecision::Deny)),
                ("cancel", Some(ApprovalDecision::Cancel)),
            ]
        );
        let answer = |decision, option| {
            approval_response(
                &json!(7),
                "item/commandExecution/requestApproval",
                &json!({}),
                decision,
                Some(option),
            )["result"]["decision"]
                .clone()
        };
        assert_eq!(answer(ApprovalDecision::Deny, "decline"), "decline");
        assert_eq!(answer(ApprovalDecision::Cancel, "cancel"), "cancel");
        // An older client that sent every option as an approval still denies.
        assert_eq!(answer(ApprovalDecision::Approve, "decline"), "decline");
        assert_eq!(answer(ApprovalDecision::Approve, "cancel"), "cancel");
        let legacy = approval_response(
            &json!(9),
            "execCommandApproval",
            &json!({}),
            ApprovalDecision::Approve,
            Some("abort"),
        );
        assert_eq!(legacy["result"]["decision"], "abort");
        // A permissions request answered "approve" with a decline id is a
        // denial, not a grant.
        let permissions = approval_response(
            &json!(11),
            "item/permissions/requestApproval",
            &json!({ "permissions": { "network": true } }),
            ApprovalDecision::Approve,
            Some("decline"),
        );
        assert!(permissions.get("error").is_some(), "{permissions}");
        assert!(permissions.get("result").is_none(), "{permissions}");
    }

    #[test]
    fn legacy_patch_approvals_use_review_decision() {
        let request = approval_from_request(
            "applyPatchApproval",
            &json!({
                "callId": "call-1",
                "conversationId": "thread-1",
                "fileChanges": {"/workspace/a.rs": {"type": "update", "unified_diff": "@@"}}
            }),
        )
        .expect("approval");
        assert_eq!(request.kind, ApprovalKind::FileChange);
        assert!(request.prompt.contains("/workspace/a.rs"));

        let response = approval_response(
            &json!(9),
            "applyPatchApproval",
            &json!({}),
            ApprovalDecision::Deny,
            None,
        );
        assert_eq!(
            response["result"]["decision"]["denied"]["rejection"],
            "denied by user"
        );
    }

    fn token_report(last: (u64, u64, u64), total: (u64, u64, u64)) -> Value {
        let breakdown = |(input, cached, output): (u64, u64, u64)| {
            json!({
                "totalTokens": input + output,
                "inputTokens": input,
                "cachedInputTokens": cached,
                "outputTokens": output,
                "reasoningOutputTokens": 0
            })
        };
        json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "tokenUsage": {
                    "last": breakdown(last),
                    "total": breakdown(total),
                    "modelContextWindow": 272_000
                }
            }
        })
    }

    #[test]
    fn a_turn_with_several_requests_counts_each_and_reports_the_context() {
        let mut parser = CodexParser::new();
        parser.push_value(&json!({
            "method": "turn/started",
            "params": { "threadId": "thread-1", "turn": { "id": "turn-1" } }
        }));
        let mut events = parser.push_value(&token_report((1_000, 800, 50), (1_000, 800, 50)));
        events.extend(parser.push_value(&token_report((1_200, 1_000, 30), (2_200, 1_800, 80))));
        // A repeated report (Codex sends one when rate limits change) adds nothing.
        events.extend(parser.push_value(&token_report((1_200, 1_000, 30), (2_200, 1_800, 80))));
        events.extend(parser.push_value(&json!({
            "method": "turn/completed",
            "params": { "threadId": "thread-1", "turn": { "id": "turn-1", "status": "completed" } }
        })));

        let added: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Usage { usage } => Some((usage.input_tokens, usage.output_tokens)),
                _ => None,
            })
            .collect();
        assert_eq!(added, vec![(1_000, 50), (1_200, 30)]);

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
        assert_eq!(context.last(), Some(&(1_230, Some(272_000))));

        match events.last() {
            Some(HarnessEvent::TurnCompleted { usage, .. }) => {
                // The whole turn, not only its last request.
                assert_eq!(usage.input_tokens, 2_200);
                assert_eq!(usage.output_tokens, 80);
                assert_eq!(usage.cached_input_tokens, 1_800);
            }
            other => panic!("expected a completed turn, got {other:?}"),
        }
    }

    #[test]
    fn malformed_lines_become_diagnostics() {
        let mut parser = CodexParser::new();
        assert!(matches!(
            parser.push_line("this is not json").as_slice(),
            [HarnessEvent::Error {
                retryable: false,
                ..
            }]
        ));
        assert!(parser.push_line("").is_empty());
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing::span::{Attributes, Id, Record};

    #[derive(Clone, Default)]
    struct Notices(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for Notices {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut text = format!("{} ", event.metadata().level());
            event.record(
                &mut |_: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    text.push_str(&format!("{value:?}"));
                },
            );
            self.0.lock().unwrap().push(text);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn intermittent_banners_warn_only_at_session_milestones() {
        let notices = Notices::default();
        let _guard = tracing::subscriber::set_default(notices.clone());
        let _ = crate::codex::transport_tests::start(
            r#"
          i=0
          while [ "$i" -lt 101 ]; do
            echo 'private banner'
            echo '{"method":"keepalive"}'
            i=$((i+1))
          done
          exit 1"#,
        )
        .await;
        let messages = notices.0.lock().unwrap();
        let banners: Vec<_> = messages
            .iter()
            .filter(|line| line.contains("non-RPC output"))
            .collect();
        assert_eq!(banners.len(), 101);
        let warnings: Vec<_> = banners
            .iter()
            .enumerate()
            .filter_map(|(i, line)| line.starts_with("WARN ").then_some(i + 1))
            .collect();
        assert_eq!(warnings, [1, 10, 50, 100]);
        assert_eq!(
            banners
                .iter()
                .filter(|line| line.starts_with("DEBUG "))
                .count(),
            97
        );
        assert!(!messages.join("").contains("private banner"));
    }

    #[test]
    fn startup_failure_is_a_notice_once_per_server() {
        let notices = Notices::default();
        tracing::subscriber::with_default(notices.clone(), || {
            let mut parser = CodexParser::new();
            for (name, status) in [
                ("rein", "ready"),
                ("rein", "failed"),
                ("rein", "failed"),
                ("other", "failed"),
            ] {
                let events = parser.push_value(&json!({"method":"mcpServer/startupStatus/updated","params":{"name":name,"status":status,"error":"private detail"}}));
                assert!(events.is_empty());
            }
        });
        let messages = notices.0.lock().unwrap();
        assert_eq!(messages.len(), 2);
        assert!(messages[0].contains("hub") && messages[1].contains("other"));
        assert!(!messages.join("").contains("private detail"));
    }

    /// A turn the provider refused for the thread's saved encrypted history
    /// marks that history rejected ahead of the failure (ADR-200).
    #[test]
    fn a_rejected_saved_history_is_reported_once_per_turn() {
        for error in [
            json!({"message":"Invalid request","codexErrorInfo":"invalid_encrypted_content"}),
            json!({"message":"{\"error\":{\"code\":\"invalid_encrypted_content\",\"message\":\"The encrypted content could not be verified.\"}}"}),
            json!({"message":"Bad request","additionalDetails":"invalid_encrypted_content: could not decrypt"}),
        ] {
            let mut parser = CodexParser::new();
            let mut events = parser.push_value(
                &json!({"method":"error","params":{"willRetry":false,"error":error.clone()}}),
            );
            events.extend(parser.push_value(&json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":error}}})));
            let rejected = events
                .iter()
                .filter(|event| matches!(event, HarnessEvent::NativeHistoryRejected { .. }))
                .count();
            assert_eq!(rejected, 1, "{events:?}");
            assert!(
                matches!(
                    events.first(),
                    Some(HarnessEvent::NativeHistoryRejected { .. })
                ),
                "{events:?}"
            );
            assert!(
                events.iter().any(|event| matches!(event, HarnessEvent::Error { message, .. } if message.contains("fresh session"))),
                "{events:?}"
            );
            assert!(matches!(
                events.last(),
                Some(HarnessEvent::TurnCompleted {
                    status: TurnStatus::Failed,
                    ..
                })
            ));
        }
        let mut parser = CodexParser::new();
        let events = parser.push_value(&json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":{"message":"invalid request"}}}}));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::NativeHistoryRejected { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn retries_neither_pause_nor_suppress_a_final_failure() {
        let mut parser = CodexParser::new();
        for message in ["429 Too Many Requests", "reconnecting"] {
            let events = parser.push_value(&json!({"method":"error","params":{"willRetry":true,"error":{"message":message,"codexErrorInfo":"usageLimitExceeded"}}}));
            assert!(
                matches!(&events[..], [HarnessEvent::ProviderRetry { .. }]),
                "a retry is only a retry notice: {events:?}"
            );
        }
        let events = parser.push_value(&json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":{"message":"terminal"}}}}));
        assert!(
            matches!(&events[..], [HarnessEvent::Error {message,..},HarnessEvent::TurnCompleted{status:TurnStatus::Failed,..}] if message == "terminal")
        );
    }

    /// A retry notice is shown on the turn with Codex's own count and words,
    /// and restarts the turn's request window (ADR-201).
    #[test]
    fn a_retry_notice_carries_codex_s_count_and_words() {
        let mut parser = CodexParser::new();
        let events = parser.push_value(&json!({"method":"error","params":{"willRetry":true,"error":{"message":"Reconnecting... 2/5 (stream disconnected before completion)"}}}));
        assert_eq!(
            events,
            vec![HarnessEvent::ProviderRetry {
                message: "Codex is retrying a failed request: Reconnecting... 2/5 (stream disconnected before completion)".into(),
                attempt: Some(2),
                max_attempts: Some(5),
                delay_ms: None,
            }]
        );
        assert_eq!(attempt_count("offset 4290 of 2/1"), None);
        assert_eq!(attempt_count("Reconnecting... 10/10"), Some((10, 10)));
    }

    /// Reasoning is not shown, but it keeps the turn's request window open
    /// with a throttled proof of life (ADR-201).
    #[test]
    fn reasoning_is_reported_as_progress_at_most_once_per_interval() {
        let mut parser = CodexParser::new();
        let delta = json!({"method":"item/reasoning/textDelta","params":{"delta":"thinking"}});
        assert_eq!(parser.push_value(&delta), vec![HarnessEvent::Progress]);
        assert!(parser.push_value(&delta).is_empty());
    }

    /// Reasoning without summaries (an API-key account may get none) and a
    /// compaction stream nothing while they run: each holds the turn's
    /// request window from its item's start to its completion (ADR-201).
    #[test]
    fn a_reasoning_or_compaction_item_holds_the_window_until_it_completes() {
        let mut parser = CodexParser::new();
        let item = |method: &str, item: Value| json!({"method":method,"params":{"threadId":"thread-1","turnId":"turn-1","item":item}});
        let reasoning = |id: &str| json!({"type":"reasoning","id":id,"summary":[],"content":[]});
        let compaction = json!({"type":"contextCompaction","id":"cc_1"});
        assert_eq!(
            parser.push_value(&item("item/started", reasoning("rs_1"))),
            vec![HarnessEvent::Reasoning { open: true }]
        );
        assert_eq!(
            parser.push_value(&item("item/completed", reasoning("rs_1"))),
            vec![HarnessEvent::Reasoning { open: false }]
        );
        assert_eq!(
            parser.push_value(&item("item/started", compaction.clone())),
            vec![
                HarnessEvent::Reasoning { open: true },
                HarnessEvent::Compaction {
                    trigger: rein_protocol::CompactionTrigger::Auto,
                    phase: rein_protocol::CompactionStatus::Running,
                    pre_tokens: None,
                    post_tokens: None,
                    native_summary: None,
                    error: None,
                }
            ]
        );
        // Another item starting while one is open is proof of life only.
        assert_eq!(
            parser.push_value(&item("item/started", reasoning("rs_2"))),
            vec![HarnessEvent::Progress]
        );
        assert!(
            !parser
                .push_value(&item("item/completed", compaction))
                .contains(&HarnessEvent::Reasoning { open: false }),
            "rs_2 is still open"
        );
        assert_eq!(
            parser.push_value(&item("item/completed", reasoning("rs_2"))),
            vec![HarnessEvent::Reasoning { open: false }]
        );
        // A turn's end clears an item that never completed, and says so.
        parser.push_value(&item("item/started", reasoning("rs_3")));
        let events = parser.push_value(&json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}}));
        assert_eq!(
            events.first(),
            Some(&HarnessEvent::Reasoning { open: false })
        );
        assert!(matches!(
            events.last(),
            Some(HarnessEvent::TurnCompleted { .. })
        ));
        assert_eq!(
            parser.push_value(&item("item/started", reasoning("rs_4"))),
            vec![HarnessEvent::Reasoning { open: true }]
        );
    }

    #[allow(clippy::type_complexity)]
    fn compactions(
        events: &[HarnessEvent],
    ) -> Vec<(
        rein_protocol::CompactionStatus,
        Option<u64>,
        Option<u64>,
        Option<String>,
    )> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Compaction {
                    phase,
                    pre_tokens,
                    post_tokens,
                    error,
                    ..
                } => Some((*phase, *pre_tokens, *post_tokens, error.clone())),
                _ => None,
            })
            .collect()
    }

    /// VT-7: `thread/compact/start` runs as a turn with a `contextCompaction`
    /// item; what it left is the last token report inside it (ADR-245).
    #[test]
    fn a_compaction_item_is_reported_with_the_size_it_left() {
        let mut parser = CodexParser::new();
        parser.push_value(&json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","tokenUsage":{
            "total":{"totalTokens":70000,"inputTokens":69000,"outputTokens":1000},
            "last":{"totalTokens":69000,"inputTokens":68000,"outputTokens":1000},"modelContextWindow":258400}}}));
        let events: Vec<HarnessEvent> =
            include_str!("../../tests/fixtures/codex/compact_start.ndjson")
                .lines()
                .flat_map(|line| parser.push_line(line))
                .collect();
        assert_eq!(
            compactions(&events),
            vec![
                (
                    rein_protocol::CompactionStatus::Running,
                    Some(69_000),
                    None,
                    None
                ),
                (
                    rein_protocol::CompactionStatus::Completed,
                    Some(69_000),
                    Some(2_388),
                    None
                ),
            ]
        );
        // The compaction's turn ends like any other.
        assert!(matches!(
            events.last(),
            Some(HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            })
        ));
    }

    /// VT-7's failure path: a remote compaction that errors never sends
    /// `item/completed`; the turn's end fails the record.
    #[test]
    fn a_turn_that_ends_without_completing_its_compaction_fails_it() {
        let mut parser = CodexParser::new();
        let started = json!({"method":"item/started","params":{"threadId":"t","turnId":"u","item":{"type":"contextCompaction","id":"cc"}}});
        parser.push_value(
            &json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"u"}}}),
        );
        parser.push_value(&started);
        parser.push_value(&json!({"method":"error","params":{"threadId":"t","turnId":"u","willRetry":false,"error":{"message":"Error running remote compact task: stream closed"}}}));
        let events = parser.push_value(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","status":"failed","error":null}}}));
        let found = compactions(&events);
        assert_eq!(found.len(), 1, "{events:?}");
        assert_eq!(found[0].0, rein_protocol::CompactionStatus::Failed);
        assert!(
            found[0]
                .3
                .as_deref()
                .is_some_and(|error| error.contains("remote compact task")),
            "{found:?}"
        );
        // An interrupted one is stopped, with no error.
        parser.push_value(&started);
        let events = parser.push_value(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","status":"interrupted"}}}));
        assert_eq!(
            compactions(&events),
            vec![(rein_protocol::CompactionStatus::Stopped, None, None, None)]
        );
    }

    /// A retry notice means the request in flight died, so the reasoning it
    /// had open ends with it; the retried request's reasoning opens a fresh
    /// hold that its own completion ends (ADR-201).
    #[test]
    fn a_retry_notice_ends_the_reasoning_hold() {
        let mut parser = CodexParser::new();
        let item = |method: &str, id: &str| json!({"method":method,"params":{"threadId":"thread-1","turnId":"turn-1","item":{"type":"reasoning","id":id,"summary":[],"content":[]}}});
        assert_eq!(
            parser.push_value(&item("item/started", "rs_1")),
            vec![HarnessEvent::Reasoning { open: true }]
        );
        let events = parser.push_value(&json!({"method":"error","params":{"willRetry":true,"error":{"message":"Reconnecting... 1/5 (stream disconnected before completion)"}}}));
        assert!(
            matches!(
                &events[..],
                [
                    HarnessEvent::Reasoning { open: false },
                    HarnessEvent::ProviderRetry { .. }
                ]
            ),
            "the hold ends before the retry is shown: {events:?}"
        );
        assert_eq!(
            parser.push_value(&item("item/started", "rs_2")),
            vec![HarnessEvent::Reasoning { open: true }]
        );
        assert_eq!(
            parser.push_value(&item("item/completed", "rs_2")),
            vec![HarnessEvent::Reasoning { open: false }]
        );
    }

    fn exhausted() -> Value {
        json!({"method":"account/rateLimits/updated","params":{"rateLimits":{
            "primary":{"usedPercent":100,"resetsAt":4_102_444_800_i64},"rateLimitReachedType":"primary"}}})
    }

    fn limits(events: &[HarnessEvent]) -> Vec<Option<i64>> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::LimitHit { reset_at, .. } => Some(reset_at.map(|at| at.timestamp())),
                _ => None,
            })
            .collect()
    }

    /// The request that used the last of the allowance still answers, and
    /// credits can carry on after it: a snapshot at 100% is no limit by
    /// itself. A failed turn's limit takes its reset from it.
    #[test]
    fn a_full_snapshot_is_a_limit_only_when_the_turn_fails_on_it() {
        let end = |status: &str, error: Value| json!({"method":"turn/completed","params":{"turn":{"id":"t","status":status,"error":error}}});
        let limited = json!({"message":"try later","codexErrorInfo":"usageLimitExceeded"});
        for (end, expected) in [
            (end("completed", Value::Null), vec![]),
            (end("interrupted", Value::Null), vec![]),
            (end("failed", json!({"message":"upstream failure"})), vec![]),
            (end("failed", limited.clone()), vec![Some(4_102_444_800)]),
        ] {
            let mut parser = CodexParser::new();
            assert!(parser.push_value(&exhausted()).is_empty());
            let events = parser.push_value(&end);
            assert_eq!(limits(&events), expected, "{end}");
            // It is not kept for a later turn.
            let later = parser.push_value(&json!({"method":"turn/completed","params":{
                "turn":{"id":"u","status":"failed","error":limited}}}));
            assert_eq!(limits(&later), [None], "{end}");
        }
    }

    /// Credits carried the turn past a full window. What it names is over by
    /// the time they run out: a resume then would run into the same refusal.
    #[test]
    fn a_reset_that_is_over_never_beats_the_failures_own() {
        let snapshot = |limit: &str, primary: Value| {
            json!({"method":"account/rateLimits/updated","params":{"rateLimits":{
                "limitId":limit,"primary":primary}}})
        };
        let full = |reset: i64| json!({"usedPercent":100,"resetsAt":reset});
        let future = 4_102_444_800;
        for (snapshots, message, expected) in [
            // The clock has passed.
            (
                vec![snapshot("codex", full(1_700_000_000))],
                "resets at 2099-11-13T15:00:00Z",
                Some(4_098_265_200),
            ),
            (
                vec![snapshot("codex", full(1_700_000_000))],
                "try later",
                None,
            ),
            (vec![], "resets at 2020-11-13T15:00:00Z", None),
            // The window has room again.
            (
                vec![
                    snapshot("codex", full(future)),
                    snapshot("codex", json!({"usedPercent":3,"resetsAt":future})),
                ],
                "try later",
                None,
            ),
            // Another limit's room, or an update without a window, says
            // nothing about it.
            (
                vec![
                    snapshot("codex", full(future)),
                    snapshot("image", json!({"usedPercent":3})),
                    snapshot("codex", Value::Null),
                ],
                "try later",
                Some(future),
            ),
        ] {
            let mut parser = CodexParser::new();
            for snapshot in &snapshots {
                parser.push_value(snapshot);
            }
            let events = parser.push_value(&json!({"method":"turn/completed","params":{"turn":{
                "id":"t","status":"failed",
                "error":{"message":message,"codexErrorInfo":"usageLimitExceeded"}}}}));
            assert_eq!(limits(&events), [expected], "{snapshots:?} {message}");
        }
    }

    #[test]
    fn a_file_change_approval_names_its_files() {
        let mut parser = CodexParser::new();
        let change = |path: &str, kind: &str| json!({"path":path,"kind":{"type":kind},"diff":""});
        let mut item = json!({"type":"fileChange","id":"patch","status":"inProgress","changes":[
            change("src/a.rs", "update"), change("src/b.rs", "update"), change("src/c.rs", "add"),
            {"path":"d.rs","kind":{"type":"update","move_path":"e.rs"}}, change("f.rs", "delete"),
            change("g.rs", "add"), change("h.rs", "add")]});
        parser.push_value(&json!({"method":"item/started","params":{"item":item}}));
        let files = parser.open_file_changes("patch");
        assert_eq!(
            files.as_deref(),
            Some(
                "Edit src/a.rs, src/b.rs, create src/c.rs, move d.rs to e.rs, delete f.rs (+2 more)"
            )
        );
        assert_eq!(
            file_change_prompt(
                &json!({"reason":"needs write access","grantRoot":"/srv"}),
                Some("Edit src/a.rs".into())
            ),
            "Edit src/a.rs\nAllow writes anywhere in /srv for the rest of this session\nneeds write access"
        );
        // An item rein never saw keeps the plain text.
        assert_eq!(parser.open_file_changes("other"), None);
        assert_eq!(
            file_change_prompt(&json!({"reason":" "}), None),
            "Apply the requested file changes"
        );
        item["status"] = json!("completed");
        parser.push_value(&json!({"method":"item/completed","params":{"item":item}}));
        assert_eq!(parser.open_file_changes("patch"), None);
    }

    fn image(method: &str, fields: Value) -> Value {
        let mut item = json!({"type":"imageGeneration","id":"img","status":"in_progress"});
        for (key, value) in fields.as_object().unwrap() {
            item[key] = value.clone();
        }
        json!({"method":method,"params":{"item":item}})
    }

    fn end_turn(parser: &mut CodexParser, status: &str) -> (Vec<ToolCall>, String) {
        let events = parser.push_value(
            &json!({"method":"turn/completed","params":{"turn":{"id":"t","status":status}}}),
        );
        let mut calls = Vec::new();
        let mut text = String::new();
        for event in events {
            match event {
                HarnessEvent::ToolCall { tool_call } => calls.push(tool_call),
                HarnessEvent::TextDelta { text: delta } => text.push_str(&delta),
                _ => {}
            }
        }
        (calls, text)
    }

    #[test]
    fn a_generated_image_is_a_tool_call_and_a_picture() {
        let made = json!({"status":"completed","revisedPrompt":"A blue square","result":"cG5n",
            "savedPath":"/home/me/.codex/generated images/100%.png"});
        let mut parser = CodexParser::new();
        let started = parser.push_value(&image("item/started", json!({})));
        assert!(
            matches!(&started[..], [HarnessEvent::ToolCall { tool_call }]
                if tool_call.name == "image_generation" && tool_call.status == ToolCallStatus::Running),
            "{started:?}"
        );
        let done = parser.push_value(&image("item/completed", made.clone()));
        let [HarnessEvent::ToolCall { tool_call }] = &done[..] else {
            panic!("{done:?}");
        };
        assert_eq!(tool_call.status, ToolCallStatus::Completed);
        assert_eq!(tool_call.summary, "A blue square");
        assert_eq!(
            tool_call.output.as_deref(),
            Some("/home/me/.codex/generated images/100%.png"),
            "the path, never the image's bytes"
        );
        let (calls, text) = end_turn(&mut parser, "completed");
        assert!(calls.is_empty());
        assert_eq!(
            text.trim(),
            "![Generated image](</home/me/.codex/generated images/100%25.png>)"
        );
        // Once: the next turn does not show it again.
        assert_eq!(end_turn(&mut parser, "completed").1, "");
    }

    /// The agent usually shows its image itself; only naming or linking the
    /// file does not show it.
    #[test]
    fn an_image_the_reply_shows_is_not_repeated() {
        for (reply, repeated) in [
            ("Here: ![icon](/tmp/icon.png)", false),
            ("Here: ![icon](</tmp/icon.png>)", false),
            ("Saved as `/tmp/icon.png`", true),
            ("See [the icon](/tmp/icon.png)", true),
        ] {
            let mut parser = CodexParser::new();
            parser.push_value(&image(
                "item/completed",
                json!({"status":"completed","savedPath":"/tmp/icon.png"}),
            ));
            // In pieces, as it streams.
            let (head, tail) = reply.split_at(16);
            for delta in [head, tail] {
                parser.push_value(&json!({"method":"item/agentMessage/delta","params":{"itemId":"m","delta":delta}}));
            }
            let (_, text) = end_turn(&mut parser, "completed");
            assert_eq!(!text.is_empty(), repeated, "{reply}: {text}");
        }
    }

    #[test]
    fn a_failed_or_stopped_image_shows_no_picture() {
        for (fields, reason) in [
            (json!({"status":"failed"}), "Image generation failed"),
            (
                json!({"status":"cancelled"}),
                "Image generation was cancelled",
            ),
            (
                json!({"status":"failed","savedPath":"/tmp/x.png",
                    "failure":{"type":"usageLimitExceeded","limitId":"image","resetsAt":1_794_805_200}}),
                "The image generation limit is reached. It resets at 2026-11-16 05:00 UTC.",
            ),
        ] {
            let mut parser = CodexParser::new();
            let events = parser.push_value(&image("item/completed", fields));
            assert!(
                matches!(&events[..], [HarnessEvent::ToolCall { tool_call }]
                    if tool_call.status == ToolCallStatus::Failed
                        && tool_call.output.as_deref() == Some(reason)),
                "{events:?}"
            );
            assert_eq!(end_turn(&mut parser, "completed").1, "");
        }

        // Nothing saved: a finished call, no broken picture.
        let mut parser = CodexParser::new();
        parser.push_value(&image("item/completed", json!({"status":"completed"})));
        assert_eq!(end_turn(&mut parser, "completed").1, "");

        // Stopped in the middle: the call closes.
        let mut parser = CodexParser::new();
        parser.push_value(&image("item/started", json!({})));
        let (calls, text) = end_turn(&mut parser, "interrupted");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, ToolCallStatus::Failed);
        assert_eq!(text, "");
    }

    #[test]
    fn a_windows_image_path_is_written_with_slashes() {
        assert_eq!(
            image_line(r"C:\Users\me\.codex\a.png").as_deref(),
            Some("![Generated image](<C:/Users/me/.codex/a.png>)")
        );
        assert!(shows_image("![a](C:/Users/me/a.png)", r"C:\Users\me\a.png"));
        assert_eq!(image_line("/tmp/a>b.png"), None);
    }

    #[test]
    fn terminal_limits_require_quota_evidence() {
        for (info, message, expected) in [
            (json!("usageLimitExceeded"), "try later", true),
            (json!("rateLimitExceeded"), "try later", false),
            (json!("rateLimitExceeded"), "429 Too Many Requests", true),
            (
                json!({"responseTooManyFailedAttempts":{"httpStatusCode":429}}),
                "gave up",
                true,
            ),
            (
                json!({"responseTooManyFailedAttempts":{"httpStatusCode":500}}),
                "gave up",
                false,
            ),
            (Value::Null, "Too many requests at offset 4290", false),
            (Value::Null, "429", false),
            (Value::Null, "Too many requests", false),
            (Value::Null, "429 Too Many Requests", true),
            (Value::Null, "Usage limit reached", true),
        ] {
            let error = json!({"codexErrorInfo":info,"message":message});
            for frame in [
                json!({"method":"error","params":{"error":error}}),
                json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":error}}}),
            ] {
                let events = CodexParser::new().push_value(&frame);
                assert_eq!(
                    matches!(events.first(), Some(HarnessEvent::LimitHit { .. })),
                    expected,
                    "{frame}"
                );
            }
        }
    }

    #[test]
    fn a_turn_closes_only_its_unfinished_tools() {
        for status in ["completed", "interrupted", "failed"] {
            let mut parser = CodexParser::new();
            let item = json!({"type":"commandExecution","id":"cmd","command":"pwd"});
            let started =
                parser.push_value(&json!({"method":"item/started","params":{"item":item}}));
            let Some(HarnessEvent::ToolCall { tool_call: open }) = started.first() else {
                panic!()
            };
            for method in ["item/started", "item/completed"] {
                parser.push_value(
                    &json!({"method":method,"params":{"item":{"type":"webSearch","id":"done"}}}),
                );
            }
            let events = parser.push_value(
                &json!({"method":"turn/completed","params":{"turn":{"status":status}}}),
            );
            let tools: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::ToolCall { tool_call } => Some(tool_call),
                    _ => None,
                })
                .collect();
            assert_eq!(tools.len(), 1);
            let closed = tools[0];
            assert_eq!(closed.tool_call_id, "cmd");
            assert_eq!(closed.started_at, open.started_at);
            assert_eq!(closed.input, open.input);
            assert_eq!(closed.status, ToolCallStatus::Failed);
            assert!(closed.completed_at.is_some());
            assert!(matches!(
                events.last(),
                Some(HarnessEvent::TurnCompleted { .. })
            ));
            assert!(parser.tool_calls.is_empty());
        }
    }

    #[test]
    fn unauthorized_preserves_provider_detail_and_names_the_right_credentials() {
        let detail = "401 Unauthorized: invalid API key";
        let credential = "sensitive".repeat(3);
        let error = json!({"message":format!("{detail} token={credential}")});
        for provider in ["cliproxyapi", "rein-proxy_0", ""] {
            let mut spec = crate::test_spec();
            spec.env_overrides
                .insert(crate::ENV_MODEL_PROVIDER.into(), provider.into());
            for frame in [
                json!({"method":"error","params":{"error":error}}),
                json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":error}}}),
            ] {
                let events = CodexParser::for_session(&spec).push_value(&frame);
                let Some(HarnessEvent::Error {
                    message,
                    retryable: false,
                }) = events.first()
                else {
                    panic!("unexpected events {events:?}");
                };
                assert!(message.contains(detail), "{message}");
                assert!(!message.contains(&credential));
                assert_eq!(message.contains("codex login"), provider.is_empty());
                assert_eq!(message.contains("CODEX_HOME"), provider.is_empty());
                assert_eq!(
                    message.contains("provider credentials"),
                    !provider.is_empty()
                );
            }
        }
    }

    #[test]
    fn expired_login_is_not_retryable() {
        for error in [
            json!({"codexErrorInfo":"unauthorized","message":"expired"}),
            json!({"message":"401 Unauthorized"}),
            json!({"message":"401 token refresh failed"}),
            json!({"codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":401}}}),
        ] {
            for frame in [
                json!({"method":"error","params":{"error":error}}),
                json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":error}}}),
            ] {
                let events = CodexParser::new().push_value(&frame);
                assert!(
                    matches!(events.first(), Some(HarnessEvent::Error{message,retryable:false}) if message.contains("codex login") && message.contains("CODEX_HOME")),
                    "{events:?}"
                );
            }
        }
    }
}

/// Turns that fail at capacity (ADR-212).
#[cfg(test)]
mod capacity_tests {
    use super::*;

    const AT_CAPACITY: &str = "Selected model is at capacity. Please try a different model.";

    fn overloaded() -> Value {
        json!({ "message": AT_CAPACITY, "codexErrorInfo": "serverOverloaded" })
    }

    fn started(turn: &str) -> Value {
        json!({"method":"turn/started","params":{"threadId":"thread-1","turn":{"id":turn}}})
    }

    fn error_notice() -> Value {
        json!({"method":"error","params":{"threadId":"thread-1","willRetry":false,"error":overloaded()}})
    }

    fn failed(turn: &str) -> Value {
        json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{
            "id":turn,"status":"failed","durationMs":1_000,"error":overloaded()}}})
    }

    fn usage(total_output: u64) -> Value {
        let breakdown = |output: u64| {
            json!({"totalTokens": 100 + output, "inputTokens": 100, "cachedInputTokens": 0,
                   "outputTokens": output, "reasoningOutputTokens": 0})
        };
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-1","tokenUsage":{
            "last": breakdown(10), "total": breakdown(total_output)}}})
    }

    fn completions(events: &[HarnessEvent]) -> Vec<(TurnStatus, Usage)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TurnCompleted { status, usage } => Some((*status, usage.clone())),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[HarnessEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Error { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn only_codex_s_capacity_code_counts_as_at_capacity() {
        assert!(is_capacity_failure(&overloaded()));
        assert!(is_capacity_failure(
            &json!({"codexErrorInfo": {"serverOverloaded": {}}})
        ));
        assert!(!is_capacity_failure(
            &json!({"message": AT_CAPACITY, "codexErrorInfo": null})
        ));
        assert!(!is_capacity_failure(
            &json!({"codexErrorInfo": "usageLimitExceeded"})
        ));
    }

    /// The failed attempt raises no failure row and no completion; the
    /// replacement continues the same turn, whose usage and duration
    /// include both attempts.
    #[test]
    fn a_retried_capacity_failure_continues_the_same_turn() {
        let mut parser = CodexParser::new();
        parser.set_capacity_retry(true);
        parser.push_value(&started("turn-1"));
        parser.push_value(&usage(10));
        assert!(
            parser.push_value(&error_notice()).is_empty(),
            "the notice waits for the turn's end"
        );
        let events = parser.push_value(&failed("turn-1"));
        assert!(completions(&events).is_empty(), "{events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(parser.take_capacity_failure(), Some(overloaded()));
        assert_eq!(parser.take_capacity_failure(), None, "taken once");
        assert_eq!(parser.agent_state(), AgentState::Thinking);
        assert_eq!(parser.turn_id(), None);

        let events = parser.push_value(&started("turn-2"));
        assert!(matches!(
            &events[..],
            [HarnessEvent::NativeTurnId { turn_id }] if turn_id == "turn-2"
        ));
        parser.push_value(&usage(20));
        let events = parser.push_value(&json!({"method":"turn/completed","params":{
            "threadId":"thread-1","turn":{"id":"turn-2","status":"completed","durationMs":500}}}));
        let done = completions(&events);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, TurnStatus::Completed);
        assert_eq!(done[0].1.output_tokens, 20, "both attempts' output");
        assert_eq!(parser.last_turn().map(|turn| turn.duration_ms), Some(1_500));

        // The next turn of the conversation starts from nothing again.
        parser.push_value(&started("turn-3"));
        parser.push_value(&usage(25));
        let events = parser.push_value(&json!({"method":"turn/completed","params":{
            "threadId":"thread-1","turn":{"id":"turn-3","status":"completed","durationMs":200}}}));
        assert_eq!(completions(&events)[0].1.output_tokens, 5);
        assert_eq!(parser.last_turn().map(|turn| turn.duration_ms), Some(200));
    }

    /// With no retry left (or after Stop), the failure reads as before:
    /// one row with Codex's words, and a failed turn.
    #[test]
    fn a_capacity_failure_with_no_retry_left_fails_the_turn() {
        let mut parser = CodexParser::new();
        parser.set_capacity_retry(false);
        parser.push_value(&started("turn-1"));
        assert!(parser.push_value(&error_notice()).is_empty());
        let events = parser.push_value(&failed("turn-1"));
        assert_eq!(errors(&events), vec![AT_CAPACITY.to_string()]);
        let done = completions(&events);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, TurnStatus::Failed);
        assert_eq!(parser.take_capacity_failure(), None);
    }

    /// Another failure is never retried, even while retries are allowed.
    #[test]
    fn other_failures_are_not_retried() {
        let mut parser = CodexParser::new();
        parser.set_capacity_retry(true);
        parser.push_value(&started("turn-1"));
        let events = parser.push_value(&json!({"method":"turn/completed","params":{
            "threadId":"thread-1","turn":{"id":"turn-1","status":"failed",
            "error":{"message":"upstream failure","codexErrorInfo":null}}}}));
        assert_eq!(errors(&events), vec!["upstream failure".to_string()]);
        assert_eq!(completions(&events)[0].0, TurnStatus::Failed);
        assert_eq!(parser.take_capacity_failure(), None);
    }

    /// A Stop during the backoff (or a retry Codex refused) ends the turn
    /// with a completion that has no timing: the failed attempt's time still
    /// counts.
    #[test]
    fn an_end_without_timing_keeps_the_failed_attempts_duration() {
        for status in ["interrupted", "failed"] {
            let mut parser = CodexParser::new();
            parser.set_capacity_retry(true);
            parser.push_value(&started("turn-1"));
            parser.push_value(&failed("turn-1"));
            assert!(parser.take_capacity_failure().is_some());
            parser.set_capacity_retry(false);
            let mut turn = json!({"id":"turn-1","status":status});
            if status == "failed" {
                turn["error"] = overloaded();
            }
            let events = parser.push_value(&json!({"method":"turn/completed","params":{
                "threadId":"thread-1","turn":turn}}));
            let done = completions(&events);
            assert_eq!(done.len(), 1, "{status}: {events:?}");
            assert_eq!(done[0].1.duration_ms, 1_000, "{status}");
            assert_eq!(
                parser.last_turn().map(|turn| turn.duration_ms),
                Some(1_000),
                "{status}"
            );
        }
    }

    /// A notice whose turn never completed (Codex exited first) is still
    /// shown once, when the session asks for it.
    #[test]
    fn a_held_notice_is_shown_when_codex_stops_first() {
        let mut parser = CodexParser::new();
        parser.set_capacity_retry(true);
        parser.push_value(&started("turn-1"));
        assert!(parser.push_value(&error_notice()).is_empty());
        assert_eq!(
            errors(&parser.take_held_notice()),
            vec![AT_CAPACITY.to_string()]
        );
        assert!(parser.take_held_notice().is_empty(), "once");
    }

    /// A capacity notice the turn then survived is still reported, as it was
    /// before notices were held.
    #[test]
    fn a_held_notice_is_reported_when_the_turn_ends_otherwise() {
        let mut parser = CodexParser::new();
        parser.set_capacity_retry(true);
        parser.push_value(&started("turn-1"));
        parser.push_value(&error_notice());
        let events = parser.push_value(&json!({"method":"turn/completed","params":{
            "threadId":"thread-1","turn":{"id":"turn-1","status":"interrupted"}}}));
        assert_eq!(errors(&events), vec![AT_CAPACITY.to_string()]);
        assert_eq!(completions(&events)[0].0, TurnStatus::Interrupted);
    }
}
