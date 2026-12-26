//! What Pi's stdout records mean for the thread.
//!
//! [`Projection`] is the whole turn state machine, without any I/O: a record
//! goes in, the events for the daemon and the records to write back to Pi come
//! out. The transport in [`super`] owns the pipes.
//!
//! A turn ends at `agent_settled`, never at `agent_end`: Pi retries, compacts
//! and runs queued messages after a low-level run ends. The one exception is a
//! prompt Pi handled without a run (an extension command), which its
//! `response` says.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentState, CompactionStatus, CompactionTrigger, ToolCall, ToolCallStatus, TurnStatus, Usage,
};
use serde_json::{Value, json};

use crate::progress::{ProgressThrottle, ReasoningGate, retry_message};
use crate::{ContextSource, HarnessEvent, TurnReport};

/// Said when Pi accepts a prompt without saying what it did with it.
pub(super) const TOO_OLD: &str =
    "This version of Pi is too old for rein. Update it to 0.99 or later.";

/// How much of a tool's output a row keeps.
const OUTPUT_CHARS: usize = 2_000;
/// The shortest gap between two partial outputs of one tool: Pi repeats the
/// whole output so far in each.
const PARTIAL_INTERVAL: Duration = Duration::from_millis(500);
const TOUCHED_PATH_LIMIT: usize = 512;
/// Most different extension errors shown in one session.
const EXTENSION_ERROR_LIMIT: usize = 20;

/// What one record asks for.
#[derive(Debug, Default)]
pub(super) struct Step {
    /// For the daemon, in order.
    pub events: Vec<HarnessEvent>,
    /// For Pi's stdin, in order.
    pub replies: Vec<Value>,
}

/// What a run used and how its newest reply ended.
#[derive(Debug)]
struct Tally {
    started: Instant,
    usage: Usage,
    requests: u64,
    stop: Option<String>,
    error: Option<String>,
}

impl Tally {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            usage: Usage::default(),
            requests: 0,
            stop: None,
            error: None,
        }
    }

    /// How the run ended, from its newest reply.
    fn status(&self, interrupted: bool) -> TurnStatus {
        match self.stop.as_deref() {
            _ if interrupted => TurnStatus::Interrupted,
            Some("aborted") => TurnStatus::Interrupted,
            Some("error") => TurnStatus::Failed,
            Some("length") => TurnStatus::TokenLimit,
            _ => TurnStatus::Completed,
        }
    }

    fn usage(&self) -> Usage {
        Usage {
            duration_ms: millis(self.started.elapsed()),
            ..self.usage.clone()
        }
    }
}

/// The prompt rein is waiting on.
#[derive(Debug)]
struct Turn {
    /// The id of its command.
    id: String,
    /// Whether the command is `compact` rather than `prompt`.
    compact: bool,
    /// Pi took it into a run, so `agent_settled` ends it.
    accepted: bool,
    interrupted: bool,
    tally: Tally,
}

#[derive(Debug)]
struct Tool {
    name: String,
    args: Option<Value>,
    started_at: DateTime<Utc>,
    last_partial: Option<Instant>,
}

/// The turn state of one Pi process.
#[derive(Debug, Default)]
pub(super) struct Projection {
    turn: Option<Turn>,
    /// A run an extension started by itself, with no prompt from rein.
    own_run: Option<Tally>,
    run_active: bool,
    tools: HashMap<String, Tool>,
    /// Context windows by `provider/model`.
    windows: HashMap<String, u64>,
    gate: ReasoningGate,
    progress: ProgressThrottle,
    extension_errors: HashSet<String>,
    agent_state: Option<AgentState>,
    last_turn: Option<TurnReport>,
    touched: Vec<String>,
}

impl Projection {
    pub fn set_windows(&mut self, windows: HashMap<String, u64>) {
        self.windows = windows;
    }

    pub fn agent_state(&self) -> AgentState {
        self.agent_state.unwrap_or(AgentState::Idle)
    }

    pub fn last_turn(&self) -> Option<TurnReport> {
        self.last_turn.clone()
    }

    pub fn touched(&self) -> Vec<String> {
        self.touched.clone()
    }

    /// Opens a turn for the command `id`. Called before the command is
    /// written, so its first record finds the turn. `false` when one runs.
    pub fn begin(&mut self, id: &str, compact: bool) -> bool {
        if self.turn.is_some() {
            return false;
        }
        self.turn = Some(Turn {
            id: id.to_owned(),
            compact,
            accepted: false,
            interrupted: false,
            tally: Tally::new(),
        });
        self.agent_state = Some(AgentState::Thinking);
        true
    }

    /// Takes back a turn whose command never reached Pi.
    pub fn withdraw(&mut self, id: &str) {
        if self.turn.as_ref().is_some_and(|turn| turn.id == id) {
            self.turn = None;
            self.agent_state = Some(AgentState::Error);
        }
    }

    /// Marks the running turn stopped. `false` when nothing runs.
    pub fn interrupt(&mut self) -> bool {
        if let Some(turn) = self.turn.as_mut() {
            turn.interrupted = true;
            return true;
        }
        self.run_active
    }

    /// The process is gone: ends whatever was running.
    pub fn close(&mut self) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        self.run_active = false;
        if let Some(run) = self.own_run.take() {
            events.push(HarnessEvent::ProviderTurnCompleted {
                status: TurnStatus::Failed,
                usage: run.usage(),
            });
        }
        if let Some(turn) = self.turn.take() {
            self.settle(turn, TurnStatus::Failed, &mut events);
        }
        self.agent_state = Some(AgentState::Error);
        events
    }

    /// Applies one record from Pi's stdout.
    pub fn record(&mut self, record: &Value) -> Step {
        let mut step = Step::default();
        let kind = text(record, "type").unwrap_or_default();
        match kind {
            "response" => self.response(record, &mut step),
            "agent_start" => {
                if !self.run_active && self.turn.is_none() {
                    self.own_run = Some(Tally::new());
                    self.agent_state = Some(AgentState::Thinking);
                    step.events.push(HarnessEvent::ProviderTurnStarted);
                }
                self.run_active = true;
            }
            "agent_settled" => {
                self.settled(record["aborted"] == true, &mut step.events);
            }
            "extension_ui_request" => dialog(record, &mut step),
            "extension_error" => {
                let error = text(record, "error").unwrap_or("unknown error");
                let message = format!("A Pi extension failed: {error}");
                if self.extension_errors.len() < EXTENSION_ERROR_LIMIT
                    && self.extension_errors.insert(message.clone())
                {
                    step.events.push(HarnessEvent::Notice { message });
                }
            }
            // Pi can compact while it prepares a prompt, before any run.
            "compaction_start" => {
                step.events.extend(self.gate.open("compaction"));
                step.events
                    .push(compaction(record, CompactionStatus::Running));
            }
            "compaction_end" => {
                step.events.extend(self.gate.close("compaction"));
                self.add_usage(&record["result"]["usage"], &mut step.events);
                let phase = if record["result"].is_object() {
                    CompactionStatus::Completed
                } else if record["aborted"] == true {
                    CompactionStatus::Stopped
                } else {
                    CompactionStatus::Failed
                };
                step.events.push(compaction(record, phase));
                if let Some(used_tokens) = record["result"]["estimatedTokensAfter"].as_u64() {
                    step.events.push(HarnessEvent::ContextUsage {
                        used_tokens,
                        window: None,
                        source: ContextSource::Compaction,
                    });
                }
            }
            "auto_retry_start" | "summarization_retry_scheduled" => {
                step.events.push(HarnessEvent::ProviderRetry {
                    message: retry_message("Pi", text(record, "errorMessage")),
                    attempt: small(&record["attempt"]),
                    max_attempts: small(&record["maxAttempts"]),
                    delay_ms: record["delayMs"].as_u64(),
                });
            }
            // What is left describes a run. One that belongs to no turn (the
            // rest of a refused one) has nowhere to go.
            _ if self.turn.is_none() && self.own_run.is_none() => {}
            "message_start" => {
                // rein's prompt was queued behind an extension's run; from
                // here on the run answers the prompt.
                if record["message"]["role"] == "user"
                    && self.turn.as_ref().is_some_and(|turn| turn.accepted)
                    && let Some(run) = self.own_run.take()
                {
                    step.events.push(HarnessEvent::ProviderTurnCompleted {
                        status: run.status(false),
                        usage: run.usage(),
                    });
                }
            }
            "message_update" => self.update(&record["assistantMessageEvent"], &mut step.events),
            "message_end" => self.message(&record["message"], &mut step.events),
            "tool_execution_start" | "tool_execution_update" | "tool_execution_end" => {
                step.events.extend(self.tool(kind, record));
            }
            _ => {}
        }
        step
    }

    /// The answer to the turn's own command. Other commands are answered to
    /// their caller.
    fn response(&mut self, record: &Value, step: &mut Step) {
        let own_run = self.own_run.is_some();
        let run_active = self.run_active;
        let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| Some(turn.id.as_str()) == record["id"].as_str())
        else {
            return;
        };
        if record["success"] != true {
            let message = text(record, "error").unwrap_or("Pi refused the message");
            turn.tally.stop = Some("error".into());
            turn.tally.error = Some(message.to_owned());
            self.finish(&mut step.events);
            return;
        }
        if turn.compact {
            self.finish(&mut step.events);
            return;
        }
        match record["data"]["disposition"].as_str() {
            Some("started" | "queued") => turn.accepted = true,
            // An extension command ran. It may have started a run of its own
            // while it did, and that run is this turn's.
            Some("handled") if run_active && !own_run => turn.accepted = true,
            Some("handled") => {
                self.finish(&mut step.events);
                return;
            }
            _ => {
                turn.tally.stop = Some("error".into());
                turn.tally.error = Some(TOO_OLD.into());
                step.replies.push(json!({"type": "abort"}));
                self.finish(&mut step.events);
                return;
            }
        }
        // Pi drops an abort it reads before the run exists, so a Stop that
        // came that early is sent again now.
        if turn.interrupted {
            step.replies.push(json!({"type": "abort"}));
        }
    }

    fn settled(&mut self, aborted: bool, events: &mut Vec<HarnessEvent>) {
        self.run_active = false;
        if let Some(run) = self.own_run.take() {
            events.extend(self.gate.close_all());
            self.agent_state = Some(AgentState::Idle);
            let status = run.status(aborted);
            if let Some(message) = run.error.clone().filter(|_| status == TurnStatus::Failed) {
                events.push(HarnessEvent::Error {
                    message,
                    retryable: true,
                });
            }
            events.push(HarnessEvent::ProviderTurnCompleted {
                status,
                usage: run.usage(),
            });
        }
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.accepted) {
            turn.interrupted |= aborted;
            self.finish(events);
        }
    }

    /// Ends rein's turn as its newest reply ended.
    fn finish(&mut self, events: &mut Vec<HarnessEvent>) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        let status = turn.tally.status(turn.interrupted);
        if status == TurnStatus::Failed {
            events.push(HarnessEvent::Error {
                message: turn
                    .tally
                    .error
                    .clone()
                    .unwrap_or_else(|| "Pi's model request failed".into()),
                retryable: true,
            });
        }
        self.settle(turn, status, events);
    }

    fn settle(&mut self, turn: Turn, status: TurnStatus, events: &mut Vec<HarnessEvent>) {
        events.extend(self.gate.close_all());
        self.tools.clear();
        let usage = turn.tally.usage();
        self.last_turn = Some(TurnReport {
            num_turns: turn.tally.requests,
            duration_ms: usage.duration_ms,
            duration_api_ms: 0,
            cost_micros: usage.cost_micros,
            is_error: status == TurnStatus::Failed,
            stop_reason: turn.tally.stop,
            subtype: None,
        });
        self.agent_state = Some(match status {
            TurnStatus::Completed => AgentState::Done,
            TurnStatus::Interrupted => AgentState::Idle,
            TurnStatus::Failed | TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
                AgentState::Error
            }
        });
        events.push(HarnessEvent::TurnCompleted { status, usage });
    }

    /// The run records count towards: an extension's own until rein's prompt
    /// takes over.
    fn tally(&mut self) -> Option<&mut Tally> {
        self.own_run
            .as_mut()
            .or(self.turn.as_mut().map(|turn| &mut turn.tally))
    }

    fn update(&mut self, event: &Value, events: &mut Vec<HarnessEvent>) {
        match text(event, "type").unwrap_or_default() {
            "text_delta" => {
                if let Some(delta) = text(event, "delta").filter(|delta| !delta.is_empty()) {
                    self.agent_state = Some(AgentState::Thinking);
                    events.push(HarnessEvent::TextDelta {
                        text: delta.to_owned(),
                    });
                }
            }
            "thinking_start" => events.extend(self.gate.open("thinking")),
            "thinking_end" => events.extend(self.gate.close("thinking")),
            // Neither is shown while it streams; both prove Pi is alive.
            "thinking_delta" | "toolcall_delta" => events.extend(self.progress.tick()),
            _ => {}
        }
    }

    fn message(&mut self, message: &Value, events: &mut Vec<HarnessEvent>) {
        match text(message, "role") {
            Some("assistant") => {}
            // A tool that called a model reports what that used.
            Some("toolResult") => return self.add_usage(&message["usage"], events),
            _ => return,
        }
        // A reply cut off while it was thinking never ends that block.
        events.extend(self.gate.close("thinking"));
        let stop = text(message, "stopReason").map(str::to_owned);
        let failed = matches!(stop.as_deref(), Some("error" | "aborted"));
        let error = text(message, "errorMessage").map(str::to_owned);
        if let Some(tally) = self.tally() {
            tally.requests += 1;
            tally.error = error.filter(|_| stop.as_deref() == Some("error"));
            tally.stop = stop;
        }
        self.add_usage(&message["usage"], events);
        let used_tokens = message["usage"]["totalTokens"].as_u64().unwrap_or(0);
        if !failed && used_tokens > 0 {
            let model = format!(
                "{}/{}",
                text(message, "provider").unwrap_or_default(),
                text(message, "model").unwrap_or_default()
            );
            events.push(HarnessEvent::ContextUsage {
                used_tokens,
                window: self.windows.get(&model).copied(),
                source: ContextSource::Request,
            });
        }
    }

    fn add_usage(&mut self, usage: &Value, events: &mut Vec<HarnessEvent>) {
        let usage = usage_of(usage);
        if usage == Usage::default() {
            return;
        }
        if let Some(tally) = self.tally() {
            tally.usage.merge(&usage);
            events.push(HarnessEvent::Usage { usage });
        }
    }

    fn tool(&mut self, kind: &str, record: &Value) -> Option<HarnessEvent> {
        let id = text(record, "toolCallId")?.to_owned();
        let tool = self.tools.entry(id.clone()).or_insert_with(|| Tool {
            name: text(record, "toolName").unwrap_or("tool").to_owned(),
            args: None,
            started_at: Utc::now(),
            last_partial: None,
        });
        // `tool_execution_end` carries no arguments.
        if let Some(args) = record.get("args").filter(|args| !args.is_null()) {
            tool.args = Some(args.clone());
        }
        let finished = kind == "tool_execution_end";
        if kind == "tool_execution_update" {
            if tool
                .last_partial
                .is_some_and(|last| last.elapsed() < PARTIAL_INTERVAL)
            {
                return None;
            }
            tool.last_partial = Some(Instant::now());
        }
        let result = &record[if finished { "result" } else { "partialResult" }];
        let output = output_of(result);
        let status = match (finished, record["isError"] == true) {
            (false, _) => ToolCallStatus::Running,
            (true, false) => ToolCallStatus::Completed,
            (true, true) => ToolCallStatus::Failed,
        };
        self.agent_state = Some(if finished {
            AgentState::Thinking
        } else {
            match tool.name.as_str() {
                "find" | "ls" => AgentState::Searching,
                name => crate::state_for_tool(name),
            }
        });
        // Pi's `diff` is made for its terminal; `patch` is the unified one.
        let patch = result["details"]["patch"]
            .as_str()
            .map(|patch| json!({ "diff": patch }));
        let stats = (status == ToolCallStatus::Completed)
            .then(|| {
                crate::stats::derive(
                    &tool.name,
                    tool.args.as_ref(),
                    output.as_deref(),
                    patch.as_ref(),
                )
            })
            .flatten();
        let call = ToolCall {
            tool_call_id: id.clone(),
            name: tool.name.clone(),
            status,
            summary: tool
                .args
                .as_ref()
                .map(crate::tool_summary::input_summary)
                .unwrap_or_default(),
            input: tool.args.clone(),
            is_command: match tool.name.as_str() {
                "bash" | "powershell" => Some(true),
                "read" | "edit" | "write" | "grep" | "find" | "ls" => Some(false),
                _ => None,
            },
            output: output.map(|output| clip(output.trim_end(), OUTPUT_CHARS)),
            started_at: tool.started_at,
            completed_at: finished.then(Utc::now),
            stats,
            mcp_app: None,
        };
        if status == ToolCallStatus::Completed {
            for path in crate::tool_paths(&call.name, call.input.as_ref()) {
                if self.touched.len() < TOUCHED_PATH_LIMIT && !self.touched.contains(&path) {
                    self.touched.push(path);
                }
            }
        }
        if finished {
            self.tools.remove(&id);
        }
        Some(HarnessEvent::ToolCall { tool_call: call })
    }
}

/// An extension's use of Pi's terminal UI.
///
/// rein has no card for these questions, and an unanswered one would hold the
/// run forever, so each is dismissed: a confirmation reads that as "no".
fn dialog(record: &Value, step: &mut Step) {
    match text(record, "method").unwrap_or_default() {
        "select" | "confirm" | "input" | "editor" => {
            step.replies.push(json!({
                "type": "extension_ui_response",
                "id": record["id"],
                "cancelled": true,
            }));
            let title = text(record, "title").unwrap_or("a question");
            step.events.push(HarnessEvent::Notice {
                message: format!(
                    "A Pi extension asked “{}”. rein can't show its questions, so it was dismissed.",
                    crate::tool_summary::one_line(title)
                ),
            });
        }
        "notify" => {
            if let Some(message) = text(record, "message").filter(|text| !text.trim().is_empty()) {
                step.events.push(HarnessEvent::Notice {
                    message: clip(message.trim(), OUTPUT_CHARS),
                });
            }
        }
        // Status lines, widgets, titles and the editor belong to a terminal.
        _ => {}
    }
}

fn compaction(record: &Value, phase: CompactionStatus) -> HarnessEvent {
    let result = &record["result"];
    HarnessEvent::Compaction {
        trigger: match text(record, "reason") {
            Some("manual") => CompactionTrigger::Manual,
            _ => CompactionTrigger::Auto,
        },
        phase,
        pre_tokens: result["tokensBefore"].as_u64(),
        post_tokens: result["estimatedTokensAfter"].as_u64(),
        native_summary: None,
        error: text(record, "errorMessage").map(str::to_owned),
    }
}

/// Pi counts cached input apart from `input`; rein's counter includes it.
/// `reasoning` is already part of `output`.
fn usage_of(usage: &Value) -> Usage {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let (read, write) = (count("cacheRead"), count("cacheWrite"));
    let dollars = usage["cost"]["total"].as_f64().unwrap_or(0.0);
    Usage {
        input_tokens: count("input").saturating_add(read).saturating_add(write),
        output_tokens: count("output"),
        cached_input_tokens: read,
        cache_write_tokens: write,
        // A cast from a float saturates, and turns NaN into zero.
        cost_micros: (dollars * 1_000_000.0).round() as u64,
        ..Usage::default()
    }
}

/// The text of a tool result.
fn output_of(result: &Value) -> Option<String> {
    let parts: Vec<&str> = result["content"]
        .as_array()?
        .iter()
        .filter_map(|block| match text(block, "type")? {
            "text" => text(block, "text"),
            "image" => Some("[image]"),
            _ => None,
        })
        .collect();
    let output = parts.join("\n");
    (!output.trim().is_empty()).then_some(output)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn small(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|value| u32::try_from(value).ok())
}

fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
