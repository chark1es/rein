//! The OpenCode v2 event-stream normaliser.
//!
//! `opencode serve` publishes server-sent events on `GET /api/event`. Each
//! event is one JSON value in a `data:` line:
//!
//! ```text
//! data: {"id":"evt_...","type":"session.text.delta","data":{...}}
//! : heartbeat
//! ```
//!
//! [`OpenCodeParser`] accepts raw SSE lines (and bare JSON values, for tests)
//! and normalises the session, text, tool, permission, form, usage and execution
//! events into [`HarnessEvent`]. Unknown event types and fields are ignored:
//! the v2 surface is marked experimental, and the adapter must survive an
//! added field rather than fail the turn (ADR-005, ADR-023).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, ToolCall, ToolCallStatus,
    TurnStatus, Usage,
};
use serde_json::{Value, json};

use super::forms::{DeclinedForm, Declining, Form, GLOBAL_OWNER};
use super::limit;
use crate::tool_summary::{input_summary, one_line};
use crate::{HarnessEvent, TurnReport};

const OUTPUT_PREVIEW_CHARS: usize = 2_000;
const DIAGNOSTIC_CHARS: usize = 320;
/// The most touched paths one session keeps, as the ACP adapter does.
const TOUCHED_PATH_LIMIT: usize = 512;
/// The most approval ids remembered as already shown.
const SEEN_APPROVAL_LIMIT: usize = 4_096;

/// The open turn, as a reconcile after an event-stream gap sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TurnProbe {
    /// Changes whenever a new turn opens, so a reconcile never settles a
    /// turn other than the one it read history for.
    pub(super) generation: u64,
    /// Another candidate end invalidates an in-flight status read.
    revision: u64,
    /// Fallback for older servers that omit all message identities.
    pub(super) since_ms: i64,
}

/// How OpenCode's history says an execution ended (`idle` message).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct HistoryEnd {
    /// `succeeded`, `failed` or `interrupted`.
    pub(super) outcome: String,
    pub(super) idle_id: Option<String>,
    pub(super) error: Value,
    pub(super) created_ms: f64,
    pub(super) parts: Vec<HistoryPart>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum HistoryPart {
    Text {
        starts_message: bool,
        message: String,
        ordinal: u64,
        text: String,
    },
    Tool(Value),
}

#[derive(Debug, Default)]
struct TextBlock {
    message: String,
    ordinal: u64,
    shown: String,
    /// Deltas after reconnect may be missing a middle. Wait for this
    /// block's complete text before committing them to the journal.
    /// Each connection contributes one contiguous piece, possibly empty.
    resumed: Vec<String>,
    interleaved: bool,
    ended: bool,
}

impl TextBlock {
    fn matches(&self, message: &str, ordinal: u64) -> bool {
        self.ordinal == ordinal && self.message == message
    }

    fn suffix<'a>(&self, full: &'a str) -> Option<&'a str> {
        if self.interleaved {
            return None;
        }
        let suffix = full.strip_prefix(&self.shown)?;
        // To rule out a stale copy, require every live piece in order, without
        // overlap. Only the current connection reaches the end of the block.
        if let Some((tail, earlier)) = self.resumed.split_last() {
            let mut middle = suffix.strip_suffix(tail.as_str())?;
            for piece in earlier {
                middle = middle.split_once(piece.as_str())?.1;
            }
        }
        Some(suffix)
    }
}

impl HistoryEnd {
    /// The live event this end stands for.
    pub(super) fn event(&self, session_id: &str) -> Option<Value> {
        let event_type = match self.outcome.as_str() {
            "succeeded" => "session.execution.succeeded",
            "failed" => "session.execution.failed",
            "interrupted" => "session.execution.interrupted",
            _ => return None,
        };
        Some(json!({
            "type": event_type,
            "created": self.created_ms,
            "data": { "sessionID": session_id, "error": self.error },
        }))
    }
}

/// A newest-first page, split at idle messages. Each slice starts with
/// its own end. Visit the executions oldest first to replay them in order.
fn saved_executions(messages: &[Value]) -> Vec<&[Value]> {
    let mut end = messages.len();
    let mut executions = Vec::new();
    for (index, message) in messages.iter().enumerate().rev() {
        if message["type"] == "idle" {
            executions.push(&messages[index..end]);
            end = index;
        }
    }
    executions
}

const STATUS_ATTEMPTS: u8 = 3;

/// The normaliser for one OpenCode server event stream.
#[derive(Debug)]
pub struct OpenCodeParser {
    pub(super) admission: crate::admission::Admission,
    /// An inbox read cannot rule out a POST still on its way.
    pub(super) steer_write: std::sync::Weak<()>,
    // A read of an idle turn can be cancelled by a reconnect or timeout.
    idle_read: Option<(TurnProbe, std::sync::Weak<()>)>,
    session_id: Option<String>,
    model: Option<String>,
    started: bool,
    state: AgentState,
    tool_calls: HashMap<String, ToolMeta>,
    finished_tools: HashSet<String>,
    reply: Vec<TextBlock>,
    // A gap can hide a pending steer's delivery and the execution boundary.
    // Keep new replies out of the original's prefix and retired ids until
    // history or a receipt places them, or no more steers are pending.
    unplaced: Option<Vec<TextBlock>>,
    may_have_missed_start: bool,
    touched: Vec<String>,
    last_turn: Option<TurnReport>,
    turn_usage: Usage,
    turn_steps: u64,
    turn_started_ms: Option<f64>,
    turn_finish: Option<String>,
    turn_done: bool,
    ending: bool,
    /// Durable events are ordered within a session, even across clock changes.
    last_seq: Option<u64>,
    turn_seq: Option<u64>,
    execution: Option<String>,
    // Known before any stream activity. Keep it separate from messages
    // observed live, which prove that the server has started this prompt.
    prompt_id: Option<String>,
    messages: HashSet<String>,
    retired: HashSet<String>,
    /// An unidentifiable end must wait for the server to confirm idle.
    unconfirmed: Option<Value>,
    end_revision: u64,
    require_history: bool,
    recovered: bool,
    sending: bool,
    sent: bool,
    status_errors: u8,
    busy_checks: u8,
    /// The error of a failed step or compaction in this execution. Neither
    /// ends the execution (OpenCode may retry or continue), but a later
    /// `session.execution.failed` without an error of its own reports it.
    turn_error: Option<Value>,
    /// A turn is running: rein sent a prompt or OpenCode started an
    /// execution, and no end has been applied yet.
    turn_open: bool,
    turn_generation: u64,
    turn_since_ms: i64,
    /// `session.execution.started` was seen for the open turn.
    execution_seen: bool,
    /// OpenCode reported the session idle with no execution end seen.
    wants_reconcile: bool,
    /// The session's own approvals shown and not yet answered.
    open_approvals: HashSet<String>,
    /// Own approvals whose reply rein is sending right now.
    answering: HashSet<String>,
    /// Of those, the ones OpenCode confirmed (`permission.replied`) while the
    /// reply was still on its way: it took the answer, whatever the reply's
    /// response says.
    confirmed: HashSet<String>,
    /// Every approval id raised so far, so a reconcile never asks twice.
    seen_approvals: HashSet<String>,
    /// The questions shown and not settled, by form id, the subagents'
    /// included: how an answer finds its fields again (ADR-252).
    forms: HashMap<String, Form>,
    /// Forms rein cannot show, for the event stream to cancel.
    declined_forms: Vec<DeclinedForm>,
    /// Those the event stream is cancelling, by id. OpenCode waits for each
    /// until it says otherwise, so they stay here until then.
    declining: HashMap<String, (DeclinedForm, Declining)>,
    /// OpenCode is retrying a request the provider refused for capacity, and
    /// the reset it named. Only the execution's failure makes it a limit
    /// (ADR-252): a retry that works must not pause the thread.
    pending_limit: Option<limit::LimitSignal>,
    /// Paces the proof of life sent for reasoning, which rein does not show
    /// (ADR-201).
    progress: crate::progress::ProgressThrottle,
    /// Context windows from OpenCode's model catalogue, by `provider/model`.
    windows: HashMap<String, u64>,
    /// The compaction running now and the summary text its deltas carried
    /// so far (ADR-245).
    compaction: Option<CompactionCapture>,
}

/// A compaction OpenCode is running.
#[derive(Clone, Debug)]
struct CompactionCapture {
    trigger: rein_protocol::CompactionTrigger,
    text: String,
}

/// The trigger OpenCode names in `reason`.
fn compaction_trigger(data: &Value) -> rein_protocol::CompactionTrigger {
    match data["reason"].as_str() {
        Some("manual") => rein_protocol::CompactionTrigger::Manual,
        Some("overflow") => rein_protocol::CompactionTrigger::Overflow,
        _ => rein_protocol::CompactionTrigger::Auto,
    }
}

#[derive(Clone, Debug)]
struct ToolMeta {
    name: String,
    summary: String,
    input: Option<Value>,
    started_at: DateTime<Utc>,
}

impl Default for OpenCodeParser {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeParser {
    /// Creates a parser with no session state.
    pub fn new() -> Self {
        Self {
            session_id: None,
            model: None,
            started: false,
            state: AgentState::Idle,
            tool_calls: HashMap::new(),
            finished_tools: HashSet::new(),
            reply: Vec::new(),
            unplaced: None,
            may_have_missed_start: false,
            touched: Vec::new(),
            last_turn: None,
            turn_usage: Usage::default(),
            turn_steps: 0,
            turn_started_ms: None,
            turn_finish: None,
            turn_done: false,
            ending: false,
            last_seq: None,
            turn_seq: None,
            execution: None,
            prompt_id: None,
            messages: HashSet::new(),
            retired: HashSet::new(),
            unconfirmed: None,
            end_revision: 0,
            require_history: false,
            recovered: false,
            sending: false,
            sent: false,
            status_errors: 0,
            busy_checks: 0,
            turn_error: None,
            turn_open: false,
            turn_generation: 0,
            turn_since_ms: 0,
            execution_seen: false,
            wants_reconcile: false,
            open_approvals: HashSet::new(),
            answering: HashSet::new(),
            confirmed: HashSet::new(),
            seen_approvals: HashSet::new(),
            forms: HashMap::new(),
            declined_forms: Vec::new(),
            declining: HashMap::new(),
            admission: crate::admission::Admission::persistent_inbox(),
            idle_read: None,
            steer_write: std::sync::Weak::new(),
            pending_limit: None,
            progress: crate::progress::ProgressThrottle::default(),
            windows: HashMap::new(),
            compaction: None,
        }
    }

    /// Takes the context windows OpenCode's model catalogue reports, so each
    /// step's context reading names the window of the model that ran it.
    pub fn set_model_windows(&mut self, windows: HashMap<String, u64>) {
        self.windows = windows;
    }

    /// Feeds one SSE line or bare JSON value and returns the events it produced.
    pub fn push_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with(':') {
            return Vec::new();
        }
        let payload = line
            .strip_prefix("data:")
            .map(str::trim_start)
            .unwrap_or(line);
        if payload.is_empty() || payload == "[DONE]" {
            return Vec::new();
        }
        let value: Value = match serde_json::from_str(payload) {
            Ok(value) => value,
            Err(error) => {
                return vec![HarnessEvent::Error {
                    message: format!(
                        "unparseable opencode event ({error}): {}",
                        truncate_chars(payload, DIAGNOSTIC_CHARS)
                    ),
                    retryable: false,
                }];
            }
        };
        self.push_value(&value)
    }

    /// Feeds one already-parsed event and returns the events it produced.
    pub fn push_value(&mut self, value: &Value) -> Vec<HarnessEvent> {
        let Some(event_type) = value["type"].as_str().filter(|value| !value.is_empty()) else {
            return vec![HarnessEvent::Error {
                message: format!(
                    "unparseable opencode event: {}",
                    truncate_chars(&value.to_string(), DIAGNOSTIC_CHARS)
                ),
                retryable: false,
            }];
        };
        let data = &value["data"];
        let created = created_ms(value);
        if self.stale(value) {
            return Vec::new();
        }
        if self.needs_status(value) {
            self.end_revision = self.end_revision.wrapping_add(1);
            // With no event from our new prompt yet, an old end can arrive
            // before the POST has even reached the server.
            self.require_history =
                self.recovered && !self.execution_seen && self.messages.is_empty();
            self.busy_checks = 0;
            self.unconfirmed = Some(value.clone());
            self.ending = true;
            return Vec::new();
        }
        if let Some(seq) = self.sequence(value) {
            self.last_seq = Some(seq);
            if matches!(
                event_type,
                "session.execution.started" | "session.inbox.enqueued"
            ) && self
                .admission
                .steer_live(data["inboxID"].as_str().unwrap_or_default())
                .is_none()
            {
                self.turn_seq = Some(seq);
            }
        }
        if event_type == "session.execution.started" {
            self.execution = data["executionID"].as_str().map(str::to_owned);
        }
        if let Some(message) = data["assistantMessageID"].as_str()
            && self.unplaced.is_none()
        {
            self.messages.insert(message.to_owned());
        }
        let mut events = Vec::new();

        if let Some(session_id) = data["sessionID"]
            .as_str()
            .filter(|session| *session != GLOBAL_OWNER)
        {
            if let Some(event) = self.ensure_session(session_id) {
                events.push(event);
            }
        }
        let inbox = data["inboxID"].as_str().unwrap_or_default();
        let own_steer = self.admission.is_pending(inbox);
        // A steer is not a new execution. Its enqueue cannot reset the
        // running execution's accumulated usage or tool state.
        if self.admission.steer_live(inbox).is_some() && event_type == "session.inbox.enqueued" {
            return events;
        }
        if event_type == "session.inbox.enqueued" && !inbox.is_empty() {
            self.messages.insert(inbox.to_owned());
        }
        let mut before_receipt = Vec::new();
        let receipts = match event_type {
            "session.inbox.delivered" if own_steer => {
                before_receipt = self.resume_after_steer(Some(inbox));
                if self.turn_done && self.admission.holds() {
                    // The next execution can lose its start and end too.
                    self.reset_turn();
                    self.open_turn(event_ms(created));
                    self.messages.insert(inbox.to_owned());
                }
                self.turn_done = false;
                vec![(inbox.to_owned(), true)]
            }
            "session.inbox.cancelled" if own_steer => vec![(inbox.to_owned(), false)],
            _ => Vec::new(),
        };
        if matches!(
            event_type,
            "session.execution.succeeded"
                | "session.execution.interrupted"
                | "session.execution.failed"
                | "session.execution.started"
                | "session.inbox.enqueued"
        ) {
            events.extend(self.flush_resumed_text());
        }
        events.extend(self.on_event(event_type, data, created));
        self.admission.observe(receipts, &mut events);
        if own_steer && event_type == "session.inbox.cancelled" {
            before_receipt = self.resume_after_steer(None);
        }
        if !before_receipt.is_empty() {
            events.splice(..0, before_receipt);
        }
        self.flush_at_completion(&mut events);
        events
    }

    fn sequence(&self, value: &Value) -> Option<u64> {
        let durable = &value["durable"];
        let aggregate = durable["aggregateID"].as_str()?;
        (Some(aggregate) == self.session_id()).then(|| durable["seq"].as_u64())?
    }

    pub(super) fn stale(&self, value: &Value) -> bool {
        let data = &value["data"];
        let kind = value["type"].as_str().unwrap_or_default();
        if self
            .sequence(value)
            .zip(self.last_seq)
            .is_some_and(|(seq, last)| seq <= last)
            || ["executionID", "assistantMessageID", "inboxID"]
                .iter()
                .filter_map(|key| data[*key].as_str())
                .any(|id| self.retired.contains(id))
        {
            return true;
        }
        if kind != "session.execution.started"
            && let (Some(id), Some(own)) = (data["executionID"].as_str(), &self.execution)
        {
            return id != own;
        }
        // Anonymous fragments have no stronger evidence of ownership.
        self.turn_open
            && self.sequence(value).is_none()
            && data["assistantMessageID"].is_null()
            && data["executionID"].is_null()
            && created_ms(value).is_some_and(|time| time < self.turn_since_ms as f64)
            && ((kind == "session.execution.started" && self.recovered)
                || kind.starts_with("session.text.")
                || kind.starts_with("session.tool."))
    }

    pub(super) fn needs_status(&self, value: &Value) -> bool {
        if !self.turn_open
            || !matches!(
                value["type"].as_str(),
                Some(
                    "session.execution.succeeded"
                        | "session.execution.failed"
                        | "session.execution.interrupted"
                )
            )
        {
            return false;
        }
        // The live end may belong to a later steer. Settle the posted
        // prompt from its own saved outcome before replaying the inbox.
        if self.unplaced.is_some() && self.prompt_id.is_some() {
            return true;
        }
        let data = &value["data"];
        if self
            .sequence(value)
            .zip(self.turn_seq)
            .is_some_and(|(seq, start)| seq > start)
            || data["executionID"]
                .as_str()
                .is_some_and(|id| self.execution.as_deref() == Some(id))
            || data["assistantMessageID"]
                .as_str()
                .is_some_and(|id| self.messages.contains(id))
        {
            return false;
        }
        self.recovered
            || (self.sent
                && (self.last_turn.is_some()
                    || created_ms(value).is_some_and(|time| time <= self.turn_since_ms as f64)))
    }

    fn pending_user(&self, message: &Value) -> bool {
        message["type"] == "user"
            && message["id"]
                .as_str()
                .is_some_and(|id| self.admission.is_pending(id))
    }

    fn seen_execution(&self, segment: &[Value]) -> bool {
        segment[0]["executionID"]
            .as_str()
            .into_iter()
            .chain(segment.iter().filter_map(|m| m["id"].as_str()))
            .any(|id| self.retired.contains(id))
    }

    /// The gap may include steers and unrelated executions. Look back to
    /// the last retired execution for the prompt we posted or saw live.
    /// A known message outweighs the clock, including after a backwards jump.
    pub(super) fn open_history_end(&self, messages: &[Value], since: i64) -> Option<HistoryEnd> {
        let segments = saved_executions(messages);
        if let Some(prompt) = self.prompt_id.as_deref()
            && let Some(segment) = segments
                .iter()
                .rev()
                .take_while(|segment| !self.seen_execution(segment))
                .find(|segment| {
                    segment[1..]
                        .iter()
                        .any(|m| m["type"] == "user" && m["id"] == prompt)
                })
        {
            return super::stream::history_end(segment, None);
        }
        let mut fallback = None;
        for (index, segment) in segments.into_iter().rev().enumerate() {
            let idle = &segment[0];
            let body = &segment[1..];
            if self.seen_execution(segment) {
                break;
            }
            let execution = idle["executionID"].as_str().zip(self.execution.as_deref());
            let mut ids = body.iter().filter_map(|m| m["id"].as_str());
            if execution.map_or_else(
                || ids.any(|id| self.messages.contains(id)),
                |(id, own)| id == own,
            ) {
                return super::stream::history_end(segment, None);
            }
            if body.iter().any(|m| self.pending_user(m)) {
                // Without an execution id the steer may have joined the
                // open run itself. Prefer its oldest possible delivery.
                if execution.is_none() && self.prompt_id.is_none() {
                    fallback = super::stream::history_end(segment, None);
                }
                continue;
            }
            if index == 0
                && execution.is_none()
                && (self.prompt_id.is_none()
                    || !body
                        .iter()
                        .any(|m| m["type"] == "user" && m["id"].is_string()))
                && (self.messages.is_empty() || !body.iter().any(|m| m["id"].is_string()))
                && idle["time"]["created"].as_f64() != Some(since as f64)
            {
                fallback = super::stream::history_end(segment, Some(since));
            }
        }
        fallback
    }

    pub(super) fn awaiting_post(&mut self) -> bool {
        if self.sending && !self.execution_seen {
            self.wants_reconcile = true;
            return true;
        }
        false
    }

    pub(super) fn status_failed(&mut self, probe: &TurnProbe) -> Vec<HarnessEvent> {
        if self.turn_probe().as_ref() != Some(probe) {
            return Vec::new();
        }
        self.status_errors += 1;
        if self.status_errors < STATUS_ATTEMPTS {
            return Vec::new();
        }
        self.apply_end(&json!({
            "type":"session.execution.failed",
            "data":{"error":{"message":"OpenCode reported an end, but its session status could not be checked. Check the session before sending again."}}
        }), false)
    }

    pub(super) fn checking_end(&self) -> bool {
        self.unconfirmed.is_some() || self.status_errors != 0
    }

    pub(super) fn confirm_status(&mut self, probe: &TurnProbe, active: bool) -> Vec<HarnessEvent> {
        if self.turn_probe().as_ref() != Some(probe) || self.sending {
            return Vec::new();
        }
        if active {
            // This end did not describe the execution still running. An
            // idle check later can recover its real end from history, but
            // can never revive the discarded outcome.
            self.status_errors = 0;
            self.busy_checks = (self.busy_checks + 1).min(4);
            self.require_history = true;
            self.ending = false;
            return Vec::new();
        }
        if self.require_history {
            return self.status_failed(probe);
        }
        let Some(event) = self.unconfirmed.take() else {
            return Vec::new();
        };
        self.apply_end(&event, false)
    }

    fn apply_end(&mut self, event: &Value, from_history: bool) -> Vec<HarnessEvent> {
        let mut events: Vec<_> = self.flush_resumed_text().into_iter().collect();
        events.extend(self.on_event(
            event["type"].as_str().unwrap_or_default(),
            &event["data"],
            created_ms(event),
        ));
        self.admission.observe_end(&mut events, from_history);
        self.flush_at_completion(&mut events);
        events
    }

    /// The OpenCode session id, once an event reported it.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The model reported by the event stream (`provider/model`).
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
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

    /// Adopts a session id learned from the create/resume HTTP response.
    ///
    /// Returns `true` when the caller must publish a
    /// [`HarnessEvent::SessionStarted`]; it returns `false` when the event
    /// stream already announced the session, so the event is never doubled.
    pub fn adopt_session(&mut self, session_id: &str) -> bool {
        self.session_id = Some(session_id.to_string());
        if self.started {
            return false;
        }
        self.started = true;
        self.state = AgentState::Idle;
        true
    }

    /// Opens a turn for a prompt rein is about to send. Returns the turn's
    /// generation, for [`Self::abandon_send`].
    pub(super) fn begin_send(&mut self, now_ms: i64) -> u64 {
        // A new prompt is a new turn, even if its `execution.started` is
        // lost: nothing of the last turn carries into it.
        // A new dispatch invalidates reads of an abandoned or unconfirmed
        // execution even if its end never made it onto the stream.
        if self.turn_open {
            self.turn_open = false;
            self.retired.extend(self.execution.take());
            self.retired.extend(self.messages.drain());
        }
        self.retired.extend(self.prompt_id.take());
        self.unplaced = None;
        self.reset_turn();
        self.sent = true;
        self.turn_seq = None;
        self.execution_seen = false;
        self.open_turn(now_ms)
    }

    pub(super) fn begin_post(&mut self, now_ms: i64, prompt_id: Option<String>) -> u64 {
        self.sending = true;
        let generation = self.begin_send(now_ms);
        self.prompt_id = prompt_id;
        generation
    }

    pub(super) fn posted(&mut self) {
        self.sending = false;
    }

    /// The prompt that opened turn `generation` was not taken.
    pub(super) fn abandon_send(&mut self, generation: u64) {
        if self.turn_open && self.turn_generation == generation && !self.execution_seen {
            self.turn_open = false;
            self.retired.extend(self.prompt_id.take());
            self.unconfirmed = None;
            self.turn_done = true;
            self.state = AgentState::Idle;
        }
    }

    fn open_turn(&mut self, since_ms: i64) -> u64 {
        if !self.turn_open {
            self.turn_open = true;
            self.turn_generation = self.turn_generation.wrapping_add(1);
            self.turn_since_ms = since_ms;
        }
        self.turn_generation
    }

    /// Whether the turn's end was reported and nothing holds it back: a steer
    /// written now would not join it, and OpenCode would run it as a turn of
    /// its own.
    pub(super) fn turn_ended(&self) -> bool {
        self.ending
            || (self.turn_done && !self.admission.holds())
            || self.idle_read.as_ref().is_some_and(|(probe, read)| {
                read.upgrade().is_some() && &self.current_probe() == probe
            })
    }

    /// Stop accepting new steers before waiting for missing history. The
    /// execution already ended even though the journal is still catching up.
    pub(super) fn mark_ending(&mut self, session: &str, probe: &TurnProbe) -> bool {
        if self.session_id() != Some(session)
            || !self.turn_open
            || self.turn_generation != probe.generation
        {
            return false;
        }
        self.ending = true;
        true
    }

    // A live start resets the reply and a delivery changes the prompt
    // we look for. First recover any separate, completed original.
    pub(super) fn steer_boundary(&self, gap: &TurnProbe, value: &Value) -> bool {
        let data = &value["data"];
        self.unplaced.is_some()
            && self.prompt_id.is_some()
            && self.turn_probe().as_ref() == Some(gap)
            && data["sessionID"].as_str() == self.session_id()
            && !self.stale(value)
            && match value["type"].as_str() {
                Some("session.execution.started") => {
                    (self.execution_seen || !self.reply.is_empty())
                        && self.admission.pending_ids().next().is_some()
                }
                Some("session.inbox.delivered") => data["inboxID"]
                    .as_str()
                    .is_some_and(|id| self.admission.is_pending(id)),
                _ => false,
            }
    }

    pub(super) fn before_steer(
        &mut self,
        gap: &TurnProbe,
        value: &Value,
        messages: &[Value],
    ) -> Vec<HarnessEvent> {
        if !self.steer_boundary(gap, value) {
            return Vec::new();
        }
        for segment in saved_executions(messages) {
            if segment.iter().any(|m| self.pending_user(m))
                || !segment
                    .iter()
                    .any(|m| m["type"] == "user" && m["id"].as_str() == self.prompt_id.as_deref())
            {
                continue;
            }
            if let Some(end) = super::stream::history_end(segment, None) {
                return self.settle_from_history(gap, &end);
            }
        }
        Vec::new()
    }

    /// Pin the current revision of a live end across the history reads.
    /// A previous ambiguous end may already have changed it since reconnect.
    pub(super) fn mark_gap_end(
        &mut self,
        session: &str,
        gap: &TurnProbe,
        value: &Value,
    ) -> Option<TurnProbe> {
        if !matches!(
            value["type"].as_str(),
            Some(
                "session.execution.succeeded"
                    | "session.execution.failed"
                    | "session.execution.interrupted"
            )
        ) || self.stale(value)
            || self.needs_status(value)
            || !self.mark_ending(session, gap)
        {
            return None;
        }
        self.turn_probe()
    }

    /// The open turn, if any.
    pub(super) fn turn_probe(&self) -> Option<TurnProbe> {
        self.turn_open.then(|| self.current_probe())
    }

    // The execution may be closed while its end still waits for receipts.
    fn current_probe(&self) -> TurnProbe {
        TurnProbe {
            generation: self.turn_generation,
            revision: self.end_revision,
            since_ms: self.turn_since_ms,
        }
    }

    pub(super) fn guard_idle_read(&mut self) -> Arc<()> {
        let probe = self.current_probe();
        if let Some((current, read)) = &self.idle_read
            && *current == probe
            && let Some(read) = read.upgrade()
        {
            return read;
        }
        let read = Arc::new(());
        self.idle_read = Some((probe, Arc::downgrade(&read)));
        read
    }

    /// A block in progress may have lost more than its end.
    pub(super) fn reconnected(&mut self) -> Option<TurnProbe> {
        let probe = self.turn_probe()?;
        if self.prompt_id.is_some() && self.admission.pending_ids().next().is_some() {
            for block in self.unplaced.get_or_insert_default() {
                if !block.ended && block.resumed.last().is_some_and(|part| !part.is_empty()) {
                    block.resumed.push(String::new());
                }
            }
        }
        // The gap may also have covered the start of a new block.
        self.may_have_missed_start = true;
        if let Some(last) = self.reply.last_mut().filter(|block| !block.ended)
            && last.resumed.last().is_none_or(|piece| !piece.is_empty())
        {
            last.resumed.push(String::new());
        }
        Some(probe)
    }

    // A live delivery puts these fragments before the steer. If the last
    // steer went away without delivery, they belong to the original prompt.
    fn resume_after_steer(&mut self, delivered: Option<&str>) -> Vec<HarnessEvent> {
        if delivered.is_none() && (!self.turn_open || self.admission.pending_ids().next().is_some())
        {
            return Vec::new();
        }
        let Some(blocks) = self.unplaced.take() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        for block in blocks {
            events.extend(self.flush_resumed_text());
            self.messages.insert(block.message.clone());
            self.reply.push(block);
        }
        // Without a delivery the last block can still be in progress.
        // Keep its tail in resumed until a full copy can fill the gap.
        if delivered.is_some() || self.reply.last().is_some_and(|block| block.ended) {
            events.extend(self.flush_resumed_text());
        }
        if let Some(inbox) = delivered {
            self.may_have_missed_start = false;
            // An idle read begun before delivery can only describe the
            // previous execution. Look up this delivery instead.
            self.end_revision = self.end_revision.wrapping_add(1);
            self.prompt_id = Some(inbox.to_owned());
        }
        events
    }

    pub(super) fn withdraw_steer(&mut self, id: &str) -> Vec<HarnessEvent> {
        let end = self.admission.withdraw(id);
        let mut events = self.resume_after_steer(None);
        events.extend(end);
        self.flush_at_completion(&mut events);
        events
    }

    pub(super) fn flush_unplaced(&mut self) -> Option<HarnessEvent> {
        let text: String = self
            .unplaced
            .take()?
            .into_iter()
            .flat_map(|block| block.resumed)
            .collect();
        (!text.is_empty()).then_some(HarnessEvent::TextDelta { text })
    }

    fn flush_at_completion(&mut self, events: &mut Vec<HarnessEvent>) {
        if self.unplaced.is_some()
            && let Some(index) = events
                .iter()
                .position(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
            && let Some(text) = self.flush_unplaced()
        {
            events.insert(index, text);
        }
    }

    pub(super) fn close_inbox(&mut self) -> Vec<HarnessEvent> {
        let mut events = self.admission.close();
        self.flush_at_completion(&mut events);
        events
    }

    /// No complete copy arrived. Keep the live deltas we actually received.
    pub(super) fn flush_resumed_text(&mut self) -> Option<HarnessEvent> {
        let last = self.reply.last_mut()?;
        let text = std::mem::take(&mut last.resumed).concat();
        if text.is_empty() {
            return None;
        }
        last.shown.push_str(&text);
        Some(HarnessEvent::TextDelta { text })
    }

    /// An execution can close the parser turn while its completion still
    /// waits for inbox receipts. Snapshot both the execution and its writes.
    pub(super) fn held_inbox(&self) -> Option<(u64, Vec<String>)> {
        (self.turn_done
            && !self.turn_open
            && self.admission.holds()
            && self.steer_write.upgrade().is_none())
        .then(|| {
            (
                self.turn_generation,
                self.admission.pending_ids().map(str::to_owned).collect(),
            )
        })
    }

    /// The inbox is empty and the session stayed idle through the read.
    /// A missing receipt can belong to the held execution itself, or to a
    /// whole later execution whose delivery, reply and end we all missed.
    pub(super) fn settle_inbox_history(&mut self, messages: &[Value]) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        for segment in saved_executions(messages) {
            if !self.admission.holds() {
                break;
            }
            let delivered: HashSet<_> = segment[1..]
                .iter()
                .filter(|m| self.pending_user(m))
                .filter_map(|m| m["id"].as_str().map(str::to_owned))
                .collect();
            if delivered.is_empty() {
                continue;
            }
            if self.seen_execution(segment) {
                events.extend(self.admission.confirm_delivered(&delivered));
                continue;
            }

            // Like a live delivery, carry held usage into the next result.
            // Keep its receipts ahead of that reply, after all earlier replies.
            let receipts = self
                .admission
                .pending_ids()
                .filter(|id| delivered.contains(*id))
                .map(|id| (id.to_owned(), true))
                .collect();
            let mut accepted = Vec::new();
            self.admission.observe(receipts, &mut accepted);
            events.extend(accepted);
            let end = super::stream::history_end(segment, None).expect("starts with idle");
            self.reset_turn();
            self.open_turn(event_ms(Some(end.created_ms)));
            self.messages.extend(delivered);
            self.execution = segment[0]["executionID"].as_str().map(str::to_owned);
            let probe = self.turn_probe().expect("just opened");
            events.extend(self.settle_from_history(&probe, &end));
        }
        if self.admission.holds() {
            // A failed execution may fill the page without identifying the
            // steer. Give history time to catch up, then release only the
            // verified completion and leave unproven deliveries uncertain.
            if events.is_empty()
                && messages
                    .first()
                    .is_none_or(|end| end["outcome"] != "succeeded")
            {
                self.status_errors += 1;
                if self.status_errors < STATUS_ATTEMPTS {
                    return events;
                }
                self.status_errors = 0;
                events.push(HarnessEvent::Notice {
                    message: "OpenCode stopped, but its history did not confirm the pending steer. Check the session before sending it again.".into(),
                });
            }
            events.extend(self.close_inbox());
        }
        events
    }

    /// A fresh idle needs a prompt read. For a still-running execution
    /// double the delay between checks, up to sixteen settle intervals.
    pub(super) fn take_reconcile_request(&mut self) -> Option<u32> {
        if std::mem::take(&mut self.wants_reconcile) {
            return Some(1);
        }
        if self.turn_done && self.admission.holds() {
            let delay = 1 << self.busy_checks;
            self.busy_checks = (self.busy_checks + 1).min(4);
            return Some(delay);
        }
        self.checking_end().then(|| 1 << self.busy_checks)
    }

    /// Settles the open turn `probe` from OpenCode's history: the same end
    /// the live event would have applied, after any missing text and tool
    /// results. A turn that changed meanwhile, or already
    /// ended, is left alone.
    pub(super) fn settle_from_history(
        &mut self,
        probe: &TurnProbe,
        end: &HistoryEnd,
    ) -> Vec<HarnessEvent> {
        if self.turn_probe().as_ref() != Some(probe) {
            return Vec::new();
        }
        let Some(own) = self.session_id.clone() else {
            return Vec::new();
        };
        if self.awaiting_post() {
            return Vec::new();
        }
        let Some(event) = end.event(&own) else {
            // An older server can say idle without a result we understand.
            // Retry within the same budget as a failed status read. On the
            // final attempt keep the verified reply before reporting failure.
            self.require_history = true;
            self.ending = true;
            let mut events = if self.status_errors + 1 == STATUS_ATTEMPTS {
                self.recover_before_end(probe, end)
            } else {
                Vec::new()
            };
            events.extend(self.status_failed(probe));
            return events;
        };
        let mut events = self.recover_before_end(probe, end);
        events.extend(self.apply_end(&event, true));
        self.recovered = true;
        events
    }

    /// The journal is append-only. A truncated page, reordered block or
    /// changed prefix cannot be spliced into text already on screen. Still
    /// recover independent tool results by their own ids.
    pub(super) fn recover_before_end(
        &mut self,
        probe: &TurnProbe,
        end: &HistoryEnd,
    ) -> Vec<HarnessEvent> {
        if !self.turn_open || self.turn_generation != probe.generation {
            return Vec::new();
        }
        let mut events = Vec::new();
        self.messages.extend(end.idle_id.clone());
        self.messages
            .extend(end.parts.iter().filter_map(|part| match part {
                HistoryPart::Text { message, .. } if !message.is_empty() => Some(message.clone()),
                _ => None,
            }));
        let mut index = 0;
        let mut matches = true;
        for part in &end.parts {
            match part {
                HistoryPart::Text {
                    starts_message,
                    message,
                    ordinal,
                    text,
                } => {
                    if !matches || text.is_empty() {
                        continue;
                    }
                    if let Some(block) = self.reply.get(index)
                        && ((!message.is_empty()
                            && !block.message.is_empty()
                            && !block.matches(message, *ordinal))
                            || block.suffix(text).is_none()
                            || (index + 1 < self.reply.len() && text != &block.shown))
                    {
                        matches = false;
                        tracing::warn!("opencode history differs from the streamed reply");
                        continue;
                    }
                    // The page may be older than the live tail. Use the
                    // same ordered fragment check as for a shown prefix.
                    if let Some(blocks) = &mut self.unplaced
                        && let Some(at) = blocks
                            .iter()
                            .position(|block| block.matches(message, *ordinal))
                    {
                        if blocks[at].suffix(text).is_none() {
                            matches = false;
                            continue;
                        }
                        blocks.remove(at);
                    }
                    let offset = self.reply.get_mut(index).map_or(0, |block| {
                        block.resumed.clear();
                        block.shown.len()
                    });
                    if offset < text.len() {
                        // History used to join whole messages with a blank
                        // line. Keep blocks and a streamed prefix together.
                        let tail = &text[offset..];
                        let text = if index > 0 && *starts_message && offset == 0 {
                            format!("\n\n{tail}")
                        } else {
                            tail.to_owned()
                        };
                        events.push(HarnessEvent::TextDelta { text });
                    }
                    index += 1;
                }
                HistoryPart::Tool(part) => {
                    let Some(id) = part["id"].as_str() else {
                        continue;
                    };
                    let state = &part["state"];
                    let failed = match state["status"].as_str() {
                        Some("completed") => false,
                        Some("error") => true,
                        _ => continue,
                    };
                    if self.finished_tools.contains(id) {
                        continue;
                    }
                    if !self.tool_calls.contains_key(id) {
                        self.on_tool_input_started(part);
                    }
                    if let Some(meta) = self.tool_calls.get_mut(id)
                        && let Some(input) = state.get("input").filter(|input| !input.is_null())
                    {
                        meta.summary = tool_summary(&meta.name, input);
                        meta.input = Some(input.clone());
                    }
                    if let Some(name) = part["name"].as_str() {
                        self.record_touched(name, state.get("input"));
                    }
                    events.extend(self.finish_tool(id, state, failed));
                }
            }
        }
        events
    }

    /// The session's own approvals shown and not yet answered.
    pub(super) fn open_approvals(&self) -> HashSet<String> {
        self.open_approvals.clone()
    }

    /// Whether an approval with this id was already raised.
    pub(super) fn has_seen_approval(&self, approval_id: &str) -> bool {
        self.seen_approvals.contains(approval_id)
    }

    /// The question an approval id stands for, while it is not settled.
    pub(super) fn form(&self, approval_id: &str) -> Option<&Form> {
        self.forms.get(approval_id)
    }

    /// The forms rein could not show since the last call, to be cancelled.
    pub(super) fn take_declined_forms(&mut self) -> Vec<DeclinedForm> {
        std::mem::take(&mut self.declined_forms)
    }

    /// The forms being cancelled that OpenCode still waits for.
    pub(super) fn declining(&self) -> HashSet<String> {
        self.declining
            .iter()
            .filter(|(_, (_, state))| *state == Declining::Open)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// What is known of a form being cancelled.
    pub(super) fn declining_state(&self, id: &str) -> Declining {
        self.declining
            .get(id)
            .map_or(Declining::Gone, |(_, state)| *state)
    }

    /// The form is no longer rein's to cancel.
    pub(super) fn finish_declining(&mut self, id: &str) {
        self.declining.remove(id);
    }

    /// OpenCode named the form again: it still waits, so the next attempt
    /// need not.
    pub(super) fn decline_again(&mut self, id: &str) {
        if let Some((form, Declining::Open)) = self.declining.get(id) {
            form.news.notify_one();
        }
    }

    /// OpenCode no longer waits for the form, if it is one being cancelled.
    pub(super) fn note_declined(&mut self, id: &str, end: Declining) {
        if let Some((form, state)) = self.declining.get_mut(id)
            && *state == Declining::Open
        {
            *state = end;
            form.news.notify_one();
        }
    }

    /// Closes the forms of `session` that were being cancelled before a
    /// reconcile read its list (`before`), and are not in it.
    pub(super) fn note_declined_missing(
        &mut self,
        session: &str,
        before: &HashSet<String>,
        listed: &HashSet<String>,
    ) {
        let gone: Vec<String> = self
            .declining
            .iter()
            .filter(|(id, (form, _))| {
                form.session == session && before.contains(*id) && !listed.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.note_declined(&id, Declining::Closed);
        }
    }

    /// rein answered an approval, or it was withdrawn: it is no longer open
    /// here.
    pub(super) fn note_answered(&mut self, approval_id: &str) {
        self.open_approvals.remove(approval_id);
        self.forms.remove(approval_id);
    }

    /// rein is sending its reply to an approval: a `permission.replied` that
    /// arrives meanwhile confirms that reply instead of withdrawing the card.
    pub(super) fn note_answering(&mut self, approval_id: &str) {
        self.confirmed.remove(approval_id);
        self.answering.insert(approval_id.to_owned());
    }

    /// The reply came back (or gave up). Returns whether OpenCode confirmed
    /// it on its event stream in the meantime.
    pub(super) fn finish_answering(&mut self, approval_id: &str) -> bool {
        self.answering.remove(approval_id);
        self.confirmed.remove(approval_id)
    }

    /// Withdraws the approvals that were open before a reconcile read
    /// OpenCode's list (`before`), are still open, and OpenCode no longer
    /// lists. One raised after the read started is kept.
    pub(super) fn withdraw_missing(
        &mut self,
        before: &HashSet<String>,
        listed: &HashSet<String>,
    ) -> Vec<HarnessEvent> {
        let mut gone: Vec<String> = self
            .open_approvals
            .iter()
            .filter(|id| before.contains(*id) && !listed.contains(*id))
            // Filed under no session, so no session's list names it.
            .filter(|id| {
                self.forms
                    .get(*id)
                    .is_none_or(|form| form.session != GLOBAL_OWNER)
            })
            .cloned()
            .collect();
        gone.sort();
        gone.into_iter()
            .map(|approval_id| {
                self.note_answered(&approval_id);
                HarnessEvent::ApprovalWithdrawn { approval_id }
            })
            .collect()
    }

    /// Marks the session as working before the first stream event arrives.
    pub fn note_thinking(&mut self) {
        if !matches!(
            self.state,
            AgentState::AwaitingApproval | AgentState::RateLimited
        ) {
            self.state = AgentState::Thinking;
        }
    }

    fn ensure_session(&mut self, session_id: &str) -> Option<HarnessEvent> {
        // The stream carries every session on the server, a subagent's child
        // sessions included (ADR-156): only the first id is this session's.
        if self
            .session_id
            .as_deref()
            .is_some_and(|own| own != session_id)
        {
            return None;
        }
        if self.adopt_session(session_id) {
            Some(HarnessEvent::SessionStarted {
                session_id: session_id.to_string(),
            })
        } else {
            None
        }
    }

    fn on_event(
        &mut self,
        event_type: &str,
        data: &Value,
        created: Option<f64>,
    ) -> Vec<HarnessEvent> {
        if (event_type.starts_with("session.tool.") || event_type.starts_with("session.text."))
            && (self.turn_done
                || data["id"]
                    .as_str()
                    .is_some_and(|id| self.finished_tools.contains(id)))
        {
            return Vec::new();
        }
        match event_type {
            "server.connected" | "session.created" => Vec::new(),
            "session.model.selected" | "session.agent.selected" => {
                if let Some(model) = data.get("model") {
                    self.set_model(model);
                }
                Vec::new()
            }
            "session.inbox.enqueued" => {
                self.reset_turn();
                self.open_turn(event_ms(created));
                self.state = AgentState::Queued;
                Vec::new()
            }
            "session.inbox.delivered" => {
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.execution.started" => {
                self.reset_turn();
                // Every execution is a new generation, even inside a turn
                // already open (a prompt rein sent, or a subagent wake): a
                // reconcile that read history before this start then finds
                // its probe stale and cannot settle this execution with an
                // older end. The turn keeps its start time.
                if self.turn_open {
                    self.turn_generation = self.turn_generation.wrapping_add(1);
                } else {
                    self.open_turn(event_ms(created));
                }
                self.execution_seen = true;
                self.turn_started_ms = created;
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.step.started" => {
                self.turn_steps = self.turn_steps.saturating_add(1);
                self.turn_started_ms.get_or_insert(created.unwrap_or(0.0));
                if let Some(model) = data.get("model") {
                    self.set_model(model);
                }
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.step.streamed" => {
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.step.ended" => self.on_step_ended(data, created),
            "session.step.failed" => self.on_step_failed(data, created),
            "session.text.started" => {
                self.may_have_missed_start = false;
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.text.delta" => self.on_text(data, false),
            "session.text.ended" => self.on_text(data, true),
            "session.reasoning.delta" => {
                self.state = AgentState::Thinking;
                self.progress.tick().into_iter().collect()
            }
            "session.compaction.delta" => {
                // The summary streams here; `ended` carries it whole, and
                // the deltas stand in when it does not (ADR-245).
                if let (Some(capture), Some(text)) =
                    (self.compaction.as_mut(), data["text"].as_str())
                    && capture.text.len() < rein_protocol::NATIVE_SUMMARY_MAX_BYTES
                {
                    capture.text.push_str(text);
                }
                self.state = AgentState::Thinking;
                self.progress.tick().into_iter().collect()
            }
            "session.reasoning.started" | "session.reasoning.ended" => {
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "session.compaction.started" => {
                self.state = AgentState::Thinking;
                let trigger = compaction_trigger(data);
                self.compaction = Some(CompactionCapture {
                    trigger,
                    text: String::new(),
                });
                vec![HarnessEvent::Compaction {
                    trigger,
                    phase: rein_protocol::CompactionStatus::Running,
                    pre_tokens: None,
                    post_tokens: None,
                    native_summary: None,
                    error: None,
                }]
            }
            "session.compaction.ended" => {
                self.state = AgentState::Thinking;
                let capture = self.compaction.take();
                let trigger = capture
                    .as_ref()
                    .map_or_else(|| compaction_trigger(data), |capture| capture.trigger);
                let text = data["text"]
                    .as_str()
                    .map(str::to_owned)
                    .filter(|text| !text.trim().is_empty())
                    .or_else(|| capture.map(|capture| capture.text))
                    .filter(|text| !text.trim().is_empty());
                vec![HarnessEvent::Compaction {
                    trigger,
                    phase: rein_protocol::CompactionStatus::Completed,
                    pre_tokens: None,
                    post_tokens: None,
                    native_summary: text.map(|text| rein_protocol::NativeSummary {
                        source: rein_protocol::NativeSummarySource::OpencodeDelta,
                        text: rein_protocol::compaction::cut_to_bytes(
                            text.trim(),
                            rein_protocol::NATIVE_SUMMARY_MAX_BYTES,
                        )
                        .to_owned(),
                    }),
                    error: None,
                }]
            }
            "session.compaction.failed" => {
                // Not the end of the execution: OpenCode continues or fails
                // the execution itself, and only `session.execution.*` ends
                // the turn.
                tracing::warn!(
                    target: "rein_harness::opencode",
                    "opencode compaction failed; waiting for the execution's own end"
                );
                self.remember_error(data);
                self.state = AgentState::Thinking;
                let trigger = self
                    .compaction
                    .take()
                    .map_or_else(|| compaction_trigger(data), |capture| capture.trigger);
                let error = data["error"]["message"]
                    .as_str()
                    .or_else(|| data["error"].as_str())
                    .unwrap_or("OpenCode could not compact the conversation")
                    .to_owned();
                vec![HarnessEvent::Compaction {
                    trigger,
                    phase: rein_protocol::CompactionStatus::Failed,
                    pre_tokens: None,
                    post_tokens: None,
                    native_summary: None,
                    error: Some(truncate_chars(&error, DIAGNOSTIC_CHARS)),
                }]
            }
            "session.tool.input.started" => self.on_tool_input_started(data),
            "session.tool.input.ended" => self.on_tool_input_ended(data),
            "session.tool.called" => self.on_tool_called(data),
            "session.tool.progress" => {
                self.state = AgentState::RunningTool;
                Vec::new()
            }
            "session.tool.success" => self.on_tool_finished(data, false),
            "session.tool.failed" => self.on_tool_finished(data, true),
            "permission.asked" => self.on_permission_asked(data),
            "form.created" => self.on_form_created(&data["form"]),
            "permission.replied" | "form.replied" | "form.cancelled" => {
                self.note_form_ended(event_type, data);
                let mut events = Vec::new();
                for key in ["requestID", "permissionID", "id"] {
                    if let Some(id) = data[key].as_str() {
                        let open = self.open_approvals.remove(id);
                        if self.answering.contains(id) {
                            // The reply rein is sending landed.
                            self.confirmed.insert(id.to_owned());
                        } else if open {
                            self.forms.remove(id);
                            // Settled without a reply rein saw go through: one
                            // that timed out but landed, or an answer from
                            // OpenCode's own UI. The card comes down.
                            events.push(HarnessEvent::ApprovalWithdrawn {
                                approval_id: id.to_owned(),
                            });
                        }
                    }
                }
                self.state = AgentState::Thinking;
                events
            }
            "session.usage.updated" => {
                self.note_usage(data);
                Vec::new()
            }
            "session.execution.succeeded" => self.on_execution_succeeded(data, created),
            "session.execution.failed" => self.on_execution_failed(data, created),
            "session.execution.interrupted" => self.on_execution_interrupted(data, created),
            "session.retry.scheduled" => self.on_retry_scheduled(data),
            "session.status" => self.on_status(data),
            "session.idle" => {
                self.note_idle();
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// OpenCode went idle. Idle is not an end (it carries no outcome), but
    /// idle after a started execution whose end never arrived means the end
    /// was lost: the event stream reconciles with history to settle it.
    fn note_idle(&mut self) {
        self.state = AgentState::Idle;
        if self.turn_open && self.execution_seen && !self.turn_done {
            self.wants_reconcile = true;
        }
    }

    fn on_text(&mut self, data: &Value, ended: bool) -> Vec<HarnessEvent> {
        let text = data[if ended { "text" } else { "delta" }]
            .as_str()
            .unwrap_or_default();
        if text.is_empty() || self.turn_done {
            return Vec::new();
        }
        let after_gap = std::mem::take(&mut self.may_have_missed_start);
        let message = data["assistantMessageID"].as_str().unwrap_or_default();
        let ordinal = data["ordinal"].as_u64().unwrap_or_default();
        if !message.is_empty()
            && !self.messages.contains(message)
            && let Some(blocks) = &mut self.unplaced
        {
            let index = blocks
                .iter()
                .position(|b| b.matches(message, ordinal))
                .unwrap_or_else(|| {
                    blocks.push(TextBlock {
                        message: message.to_owned(),
                        ordinal,
                        resumed: vec![String::new()],
                        ..TextBlock::default()
                    });
                    blocks.len() - 1
                });
            let block = &mut blocks[index];
            if !block.ended {
                if ended {
                    if block.suffix(text).is_some() {
                        block.resumed = vec![text.to_owned()];
                        block.ended = true;
                    }
                } else if let Some(piece) = block.resumed.last_mut() {
                    piece.push_str(text);
                }
            }
            return self.progress.tick().into_iter().collect();
        }
        let mut events = Vec::new();
        if !self
            .reply
            .last()
            .is_some_and(|block| block.matches(message, ordinal))
        {
            if let Some(index) = self
                .reply
                .iter()
                .position(|block| block.matches(message, ordinal))
            {
                // More than one block can be open. Preserve live deltas in
                // arrival order. History cannot extend an interleaved prefix.
                if !self.reply[index].ended {
                    if ended {
                        self.reply[index].ended = true;
                    } else {
                        events.extend(self.flush_resumed_text());
                        self.reply[index].interleaved = true;
                        self.reply.last_mut().expect("the later block").interleaved = true;
                        events.push(HarnessEvent::TextDelta {
                            text: text.to_owned(),
                        });
                    }
                }
                return events;
            }
            events.extend(self.flush_resumed_text());
            self.reply.push(TextBlock {
                message: message.to_owned(),
                ordinal,
                resumed: if after_gap && !ended {
                    vec![String::new()]
                } else {
                    Vec::new()
                },
                ..TextBlock::default()
            });
        }
        let block = self.reply.last_mut().expect("the current block");
        if block.ended {
            return events;
        }
        let delta = if ended {
            block.ended = true;
            let Some(suffix) = block.suffix(text) else {
                return events;
            };
            block.resumed.clear();
            suffix
        } else if let Some(resumed) = block.resumed.last_mut() {
            resumed.push_str(text);
            events.extend(self.progress.tick());
            return events;
        } else {
            text
        };
        if !delta.is_empty() {
            self.state = AgentState::Thinking;
            block.shown.push_str(delta);
            events.push(HarnessEvent::TextDelta {
                text: delta.to_owned(),
            });
        }
        events
    }

    fn on_tool_input_started(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let Some(id) = data["id"].as_str() else {
            return Vec::new();
        };
        let name = data["name"].as_str().unwrap_or("tool").to_string();
        self.state = state_for_tool(&name);
        self.tool_calls.insert(
            id.to_string(),
            ToolMeta {
                summary: String::new(),
                name,
                input: None,
                started_at: Utc::now(),
            },
        );
        Vec::new()
    }

    fn on_tool_input_ended(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let Some(id) = data["id"].as_str() else {
            return Vec::new();
        };
        let input = data["text"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        if let Some(meta) = self.tool_calls.get_mut(id) {
            if let Some(input) = input {
                meta.summary = tool_summary(&meta.name, &input);
                meta.input = Some(input);
            }
        }
        Vec::new()
    }

    fn on_tool_called(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let Some(id) = data["id"].as_str() else {
            return Vec::new();
        };
        let meta = self
            .tool_calls
            .entry(id.to_string())
            .or_insert_with(|| ToolMeta {
                name: "tool".into(),
                summary: String::new(),
                input: None,
                started_at: Utc::now(),
            });
        let input = Some(data["input"].clone()).filter(|value| !value.is_null());
        if let Some(input) = &input {
            meta.summary = tool_summary(&meta.name, input);
            meta.input = Some(input.clone());
        }
        let name = meta.name.clone();
        let summary = meta.summary.clone();
        let input = meta.input.clone();
        let started_at = meta.started_at;
        self.state = state_for_tool(&name);
        self.record_touched(&name, input.as_ref());

        vec![HarnessEvent::ToolCall {
            tool_call: complete_tool_call(
                id.to_string(),
                name,
                ToolCallStatus::Running,
                summary,
                input,
                None,
                None,
                started_at,
            ),
        }]
    }

    fn on_tool_finished(&mut self, data: &Value, failed: bool) -> Vec<HarnessEvent> {
        let Some(id) = data["id"].as_str() else {
            return Vec::new();
        };
        self.finish_tool(id, data, failed)
    }

    fn finish_tool(&mut self, id: &str, data: &Value, failed: bool) -> Vec<HarnessEvent> {
        if !self.finished_tools.insert(id.to_owned()) {
            return Vec::new();
        }
        let meta = self.tool_calls.remove(id).unwrap_or_else(|| ToolMeta {
            name: "tool".into(),
            summary: String::new(),
            input: None,
            started_at: Utc::now(),
        });
        let output = if failed {
            data["error"]["message"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    data["content"]
                        .as_array()
                        .map(|content| content_text(content))
                        .filter(|text| !text.is_empty())
                })
        } else {
            data["content"]
                .as_array()
                .map(|content| content_text(content))
                .filter(|text| !text.is_empty())
                .or_else(|| data["metadata"]["output"].as_str().map(str::to_string))
        };
        // Older readers know no interrupted tool status. Close the call
        // without reporting a tool error and retain the reason in its output.
        let interrupted = failed && data["error"]["type"] == "aborted";
        let output = if interrupted {
            Some(output.map_or_else(
                || "Interrupted".into(),
                |reason| format!("Interrupted: {reason}"),
            ))
        } else {
            output
        };
        let status = if failed && !interrupted {
            ToolCallStatus::Failed
        } else {
            ToolCallStatus::Completed
        };
        self.state = if self.state == AgentState::AwaitingApproval {
            AgentState::Thinking
        } else {
            state_for_tool(&meta.name)
        };

        // Count from the whole result, not the truncated preview; OpenCode's
        // `metadata` carries `filediff` and `diff` for edits.
        let metadata = data.get("metadata").filter(|metadata| !metadata.is_null());
        let mut call = complete_tool_call(
            id.to_string(),
            meta.name,
            status,
            meta.summary,
            meta.input,
            output,
            metadata,
            meta.started_at,
        );
        let command = matches!(call.name.as_str(), "shell" | "bash");
        call.output = call.output.map(|output| match command {
            true => crate::command_output::preview(&output, None),
            false => truncate_chars(output.trim(), OUTPUT_PREVIEW_CHARS),
        });
        vec![HarnessEvent::ToolCall { tool_call: call }]
    }

    fn on_permission_asked(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let Some(id) = data["id"].as_str() else {
            return Vec::new();
        };
        // The live stream and a reconcile can both report one ask: raise it
        // once, or the person gets a second card that answers nothing.
        if self.seen_approvals.contains(id) {
            return Vec::new();
        }
        let action = data["action"].as_str().unwrap_or("permission");
        let resources = data["resources"]
            .as_array()
            .map(|resources| {
                resources
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let prompt = data["message"]
            .as_str()
            .filter(|message| !message.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| permission_prompt(action, &resources));
        self.state = AgentState::AwaitingApproval;
        self.note_seen(id);
        let asker = data["sessionID"].as_str();
        if asker.is_none() || asker == self.session_id.as_deref() {
            self.open_approvals.insert(id.to_string());
        }

        vec![HarnessEvent::ApprovalRequested {
            approval_id: id.to_string(),
            kind: permission_kind(action),
            prompt,
            options: vec![
                ApprovalOption {
                    id: "once".into(),
                    label: "Allow once".into(),
                    decision: Some(ApprovalDecision::Approve),
                },
                ApprovalOption {
                    id: "always".into(),
                    label: "Always allow".into(),
                    decision: Some(ApprovalDecision::Approve),
                },
                ApprovalOption {
                    id: "reject".into(),
                    label: "Deny".into(),
                    decision: Some(ApprovalDecision::Deny),
                },
            ],
            native_subagent: None,
            questions: Vec::new(),
        }]
    }

    /// Remembers an ask, so it is raised once.
    fn note_seen(&mut self, id: &str) {
        if self.seen_approvals.len() >= SEEN_APPROVAL_LIMIT {
            self.seen_approvals.clear();
        }
        self.seen_approvals.insert(id.to_string());
    }

    /// `form.replied` and `form.cancelled` end a form rein is cancelling, a
    /// subagent's included.
    pub(super) fn note_form_ended(&mut self, event_type: &str, data: &Value) {
        let end = match event_type {
            "form.cancelled" => Declining::Closed,
            "form.replied" => Declining::Gone,
            _ => return,
        };
        if let Some(id) = data["id"].as_str() {
            self.note_declined(id, end);
        }
    }

    /// OpenCode asks the person a question and waits for the answer
    /// (ADR-252). A form rein cannot show is never left open: it is queued to
    /// be cancelled, and the person is told once OpenCode confirms that.
    fn on_form_created(&mut self, form: &Value) -> Vec<HarnessEvent> {
        let Some(id) = form["id"].as_str() else {
            return Vec::new();
        };
        if self.declining.contains_key(id) {
            self.decline_again(id);
            return Vec::new();
        }
        if self.seen_approvals.contains(id) {
            return Vec::new();
        }
        self.note_seen(id);
        let shown = match Form::parse(form) {
            Ok(shown) => shown,
            Err(reason) => {
                let declined = DeclinedForm {
                    session: form["sessionID"].as_str().unwrap_or_default().to_owned(),
                    id: id.to_owned(),
                    message: format!(
                        "The user's app cannot show this question: it asks for {reason}. \
                         Ask in your reply instead, or continue without an answer."
                    ),
                    reason,
                    news: Arc::default(),
                };
                self.declining
                    .insert(id.to_owned(), (declined.clone(), Declining::Open));
                self.declined_forms.push(declined);
                return Vec::new();
            }
        };
        self.state = AgentState::AwaitingApproval;
        if shown.session == GLOBAL_OWNER || Some(shown.session.as_str()) == self.session_id() {
            self.open_approvals.insert(id.to_owned());
        }
        let asked = HarnessEvent::ApprovalRequested {
            approval_id: id.to_owned(),
            kind: ApprovalKind::Question,
            prompt: shown.prompt(),
            options: shown.buttons(),
            native_subagent: None,
            questions: shown.questions(),
        };
        self.forms.insert(id.to_owned(), shown);
        vec![asked]
    }

    fn on_step_ended(&mut self, data: &Value, created: Option<f64>) -> Vec<HarnessEvent> {
        // The provider answered: whatever it refused before is over.
        self.pending_limit = None;
        let usage = step_usage(data, self.duration_ms(created));
        self.merge_turn_usage(&usage);
        if let Some(finish) = data["finish"].as_str() {
            self.turn_finish = Some(finish.to_string());
        }
        self.state = AgentState::Thinking;
        let mut events = Vec::new();
        // A step is one model request: its prompt and reply are what the
        // conversation holds now. Reasoning is left out, as T3 Code does: the
        // provider drops it from the next request's prompt.
        let tokens = &data["tokens"];
        let context = usage
            .input_tokens
            .saturating_add(u64_field(tokens, "output"));
        if usage.total_tokens() > 0 || usage.cost_micros > 0 {
            events.push(HarnessEvent::Usage { usage });
        }
        if context > 0 {
            let window = self
                .model
                .as_deref()
                .and_then(|model| self.windows.get(model))
                .copied();
            events.push(HarnessEvent::ContextUsage {
                used_tokens: context,
                window,
                source: crate::ContextSource::Request,
            });
        }
        events
    }

    /// A failed step is one model request that failed. OpenCode may retry
    /// it (`session.retry.scheduled`) or carry on, so the turn stays open; the
    /// step's usage still counts and its error is kept for the end.
    fn on_step_failed(&mut self, data: &Value, created: Option<f64>) -> Vec<HarnessEvent> {
        let usage = step_usage(data, self.duration_ms(created));
        self.merge_turn_usage(&usage);
        self.remember_error(data);
        self.state = AgentState::Thinking;
        if usage.total_tokens() > 0 || usage.cost_micros > 0 {
            vec![HarnessEvent::Usage { usage }]
        } else {
            Vec::new()
        }
    }

    fn remember_error(&mut self, data: &Value) {
        let error = &data["error"];
        if !error.is_null() {
            self.turn_error = Some(error.clone());
        }
    }

    fn note_usage(&mut self, data: &Value) {
        // `session.usage.updated` is a cumulative session snapshot. The turn
        // total comes from `session.step.ended`; this snapshot is a fallback
        // for servers that omit step accounting.
        if self.turn_usage.total_tokens() == 0 {
            self.turn_usage = session_usage(data, self.turn_usage.duration_ms);
        }
    }

    fn on_execution_succeeded(&mut self, _data: &Value, created: Option<f64>) -> Vec<HarnessEvent> {
        if self.turn_done {
            return Vec::new();
        }
        self.turn_done = true;
        self.state = AgentState::Done;
        let usage = self.finish_turn(TurnStatus::Completed, created);
        vec![HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage,
        }]
    }

    fn on_execution_failed(&mut self, data: &Value, created: Option<f64>) -> Vec<HarnessEvent> {
        if self.turn_done {
            return Vec::new();
        }
        self.turn_done = true;
        let kept = self.turn_error.take();
        let error = match (&data["error"], &kept) {
            (Value::Null, Some(kept)) => kept,
            (error, _) => error,
        };
        let now = Utc::now();

        // The retries OpenCode announced ended here. The failure says whether
        // it was a limit; one that says nothing is the refusal last retried.
        let pending = self.pending_limit.take();
        let signal = match &pending {
            Some(pending) if error.is_null() => Some(pending.clone()),
            _ => limit::detect_limit(error, now),
        };
        if let Some(signal) = signal {
            // A wait the last retry already sat out is no reset any more.
            let reset_at = signal
                .reset_at
                .or_else(|| pending.and_then(|pending| pending.reset_at))
                .filter(|reset| *reset > now);
            self.state = AgentState::RateLimited;
            let usage = self.finish_turn(TurnStatus::Failed, created);
            return vec![
                HarnessEvent::LimitHit {
                    reset_at,
                    auto_resume: reset_at.is_some(),
                },
                HarnessEvent::TurnCompleted {
                    status: TurnStatus::Failed,
                    usage,
                },
            ];
        }

        self.state = AgentState::Error;
        let message = crate::context::provider_error(error, "opencode reported an error");
        let status = error["status"].as_u64();
        let retryable = status
            .map(|status| status >= 500 || status == 408 || status == 429)
            .unwrap_or(true);
        let usage = self.finish_turn(TurnStatus::Failed, created);
        vec![
            HarnessEvent::Error {
                message: truncate_chars(&message, OUTPUT_PREVIEW_CHARS),
                retryable,
            },
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Failed,
                usage,
            },
        ]
    }

    fn on_execution_interrupted(
        &mut self,
        _data: &Value,
        created: Option<f64>,
    ) -> Vec<HarnessEvent> {
        if self.turn_done {
            return Vec::new();
        }
        self.turn_done = true;
        self.state = AgentState::Idle;
        let usage = self.finish_turn(TurnStatus::Interrupted, created);
        vec![HarnessEvent::TurnCompleted {
            status: TurnStatus::Interrupted,
            usage,
        }]
    }

    fn on_retry_scheduled(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let error = &data["error"];
        let now = Utc::now();
        // A capacity refusal OpenCode is retrying is not a limit yet: it often
        // works seconds later. It is kept for the execution's end.
        self.pending_limit = limit::detect_limit(error, now);
        let next = limit::event_clock(&data["at"])
            .or_else(|| limit::retry_after_reset(error, now))
            .or_else(|| self.pending_limit.as_ref()?.reset_at);

        self.state = AgentState::Scheduled;
        // OpenCode counts the first request as attempt 1, so its first retry
        // is attempt 2 (t3code's v2 adapter shows it as 1).
        let attempt = data["attempt"]
            .as_u64()
            .and_then(|attempt| u32::try_from(attempt.saturating_sub(1)).ok())
            .filter(|attempt| *attempt > 0);
        vec![opencode_retry(
            error["message"].as_str().or_else(|| error.as_str()),
            attempt,
            next,
            now,
        )]
    }

    fn on_status(&mut self, data: &Value) -> Vec<HarnessEvent> {
        let status = &data["status"];
        match status["type"].as_str().unwrap_or_default() {
            "busy" => {
                self.state = AgentState::Thinking;
                Vec::new()
            }
            "idle" => {
                self.note_idle();
                Vec::new()
            }
            "retry" => {
                let message = status["message"].as_str().unwrap_or_default();
                let now = Utc::now();
                let text = format!(
                    "{message} {}",
                    status["action"]["message"].as_str().unwrap_or_default()
                );
                self.pending_limit = limit::detect_limit(&Value::String(text), now);
                self.state = AgentState::Scheduled;
                let attempt = status["attempt"]
                    .as_u64()
                    .and_then(|attempt| u32::try_from(attempt).ok())
                    .filter(|attempt| *attempt > 0);
                vec![opencode_retry(
                    Some(message).filter(|message| !message.is_empty()),
                    attempt,
                    limit::event_clock(&status["next"]),
                    now,
                )]
            }
            _ => Vec::new(),
        }
    }

    fn set_model(&mut self, model: &Value) {
        let Some(id) = model["id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        self.model = Some(match model["providerID"].as_str() {
            Some(provider) if !provider.is_empty() && !id.starts_with(&format!("{provider}/")) => {
                format!("{provider}/{id}")
            }
            _ => id.to_string(),
        });
    }

    fn record_touched(&mut self, name: &str, input: Option<&Value>) {
        if !is_mutating_tool(name) {
            return;
        }
        let Some(input) = input else {
            return;
        };
        for key in ["filePath", "file_path", "path"] {
            if let Some(path) = input[key].as_str().filter(|path| !path.is_empty()) {
                if self.touched.len() < TOUCHED_PATH_LIMIT
                    && !self.touched.iter().any(|known| known == path)
                {
                    self.touched.push(path.to_string());
                }
            }
        }
    }

    fn reset_turn(&mut self) {
        self.ending = false;
        self.unconfirmed = None;
        self.status_errors = 0;
        self.turn_usage = Usage::default();
        self.turn_steps = 0;
        self.turn_started_ms = None;
        self.turn_finish = None;
        self.turn_done = false;
        self.turn_error = None;
        self.pending_limit = None;
        self.may_have_missed_start = false;
        self.reply.clear();
        self.tool_calls.clear();
        self.finished_tools.clear();
        self.state = AgentState::Thinking;
    }

    fn duration_ms(&self, created: Option<f64>) -> u64 {
        let (Some(start), Some(end)) = (self.turn_started_ms, created) else {
            return 0;
        };
        (end - start).max(0.0) as u64
    }

    fn merge_turn_usage(&mut self, usage: &Usage) {
        self.turn_usage.input_tokens = self
            .turn_usage
            .input_tokens
            .saturating_add(usage.input_tokens);
        self.turn_usage.output_tokens = self
            .turn_usage
            .output_tokens
            .saturating_add(usage.output_tokens);
        self.turn_usage.cached_input_tokens = self
            .turn_usage
            .cached_input_tokens
            .saturating_add(usage.cached_input_tokens);
        self.turn_usage.cache_write_tokens = self
            .turn_usage
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens);
        self.turn_usage.cost_micros = self
            .turn_usage
            .cost_micros
            .saturating_add(usage.cost_micros);
        self.turn_usage.duration_ms = usage.duration_ms;
    }

    fn finish_turn(&mut self, status: TurnStatus, created: Option<f64>) -> Usage {
        self.turn_error = None;
        self.ending = false;
        self.unconfirmed = None;
        self.recovered = false;
        self.sent = false;
        self.status_errors = 0;
        self.turn_seq = None;
        self.retired.extend(self.prompt_id.take());
        self.retired.extend(self.execution.take());
        self.retired.extend(self.messages.drain());
        self.turn_open = false;
        self.busy_checks = 0;
        self.may_have_missed_start = false;
        self.reply.clear();
        self.finished_tools.clear();
        self.execution_seen = false;
        self.wants_reconcile = false;
        self.pending_limit = None;
        // No question outlives the execution that asked it. A subagent's own
        // run, and what it asks, can outlive this turn. So does a form filed
        // under no session: OpenCode still waits for it, and it is kept for
        // the refusal the daemon sends for a request the turn left open.
        for id in std::mem::take(&mut self.open_approvals) {
            if self
                .forms
                .get(&id)
                .is_some_and(|form| form.session != GLOBAL_OWNER)
            {
                self.forms.remove(&id);
            }
        }
        if let Some(own) = self.session_id.clone() {
            for (form, state) in self.declining.values_mut() {
                if form.session == own && *state == Declining::Open {
                    *state = Declining::Gone;
                    form.news.notify_one();
                }
            }
        }
        let duration_ms = self.duration_ms(created).max(self.turn_usage.duration_ms);
        self.turn_usage.duration_ms = duration_ms;
        let usage = self.turn_usage.clone();
        let subtype = match status {
            TurnStatus::Completed => "completed",
            TurnStatus::Failed => "failed",
            TurnStatus::Interrupted => "interrupted",
            TurnStatus::TokenLimit => "token_limit",
            TurnStatus::TurnLimit => "turn_limit",
        };
        self.last_turn = Some(TurnReport {
            num_turns: self.turn_steps.max(1),
            duration_ms,
            duration_api_ms: duration_ms,
            cost_micros: usage.cost_micros,
            is_error: matches!(status, TurnStatus::Failed),
            stop_reason: self.turn_finish.clone(),
            subtype: Some(subtype.to_string()),
        });
        usage
    }
}

/// Maps an OpenCode tool name to the agent state the UI renders.
///
/// OpenCode's built-in names are lowercase (`shell`, `read`, `edit`, `grep`,
/// `glob`, `webfetch`); MCP tools are named `mcp__server__tool`. The shared
/// Claude mapping already handles those shapes.
pub fn state_for_tool(name: &str) -> AgentState {
    let lower = name.to_ascii_lowercase();
    if lower == "shell" || lower == "bash" || lower == "task" {
        return AgentState::RunningTool;
    }
    crate::state_for_tool(name)
}

fn permission_kind(action: &str) -> ApprovalKind {
    match action.to_ascii_lowercase().as_str() {
        "shell" | "bash" | "command" => ApprovalKind::Command,
        "edit" | "write" | "patch" | "apply_patch" | "multiedit" => ApprovalKind::FileChange,
        _ => ApprovalKind::Permission,
    }
}

fn permission_prompt(action: &str, resources: &str) -> String {
    let resources = if resources.is_empty() {
        "unknown resource"
    } else {
        resources
    };
    match action {
        "shell" => format!("Run command: {resources}"),
        "edit" | "write" | "patch" | "apply_patch" => format!("Edit {resources}"),
        other => format!("{other}: {resources}"),
    }
}

fn is_mutating_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower == "applypatch"
}

fn tool_summary(name: &str, input: &Value) -> String {
    let rule = match name.to_ascii_lowercase().as_str() {
        "shell" | "bash" => input["command"].as_str(),
        "edit" | "write" | "patch" | "apply_patch" | "multiedit" | "read" => input["filePath"]
            .as_str()
            .or_else(|| input["file_path"].as_str())
            .or_else(|| input["path"].as_str()),
        "grep" | "glob" => input["pattern"].as_str().or_else(|| input["path"].as_str()),
        _ => None,
    };
    // A tool rein has no rule for reads as its most telling string field,
    // never its raw JSON. The row already shows the tool's name, so with
    // nothing to say the summary stays empty.
    rule.map(one_line)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| input_summary(input))
}

fn content_text(content: &[Value]) -> String {
    content
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(clippy::too_many_arguments)]
fn complete_tool_call(
    tool_call_id: String,
    name: String,
    status: ToolCallStatus,
    summary: String,
    input: Option<Value>,
    output: Option<String>,
    structured: Option<&Value>,
    started_at: DateTime<Utc>,
) -> ToolCall {
    let stats = (status == ToolCallStatus::Completed)
        .then(|| crate::stats::derive(&name, input.as_ref(), output.as_deref(), structured))
        .flatten();
    let completed_at = matches!(
        status,
        ToolCallStatus::Completed | ToolCallStatus::Failed | ToolCallStatus::Denied
    )
    .then(Utc::now);
    ToolCall {
        tool_call_id,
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
    }
}

/// The context window of every model in an OpenCode `GET /api/model` reply,
/// by `provider/model`: the input limit where a model names one, else its
/// whole context.
pub fn model_windows(reply: &Value) -> HashMap<String, u64> {
    reply["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let provider = model["providerID"].as_str()?;
            let id = model["id"].as_str()?;
            let limit = &model["limit"];
            let window = limit["input"]
                .as_u64()
                .or_else(|| limit["context"].as_u64())
                .filter(|window| *window > 0)?;
            Some((format!("{provider}/{id}"), window))
        })
        .collect()
}

fn step_usage(data: &Value, duration_ms: u64) -> Usage {
    let tokens = &data["tokens"];
    // OpenCode's `input` is the uncached part only; rein's input counts cached
    // input too, and its cache reads and writes are priced at their own rates.
    let cache_read = u64_field(&tokens["cache"], "read");
    let cache_write = u64_field(&tokens["cache"], "write");
    Usage {
        input_tokens: u64_field(tokens, "input")
            .saturating_add(cache_read)
            .saturating_add(cache_write),
        // Reasoning is reported apart from the reply but billed as output.
        output_tokens: u64_field(tokens, "output").saturating_add(u64_field(tokens, "reasoning")),
        cached_input_tokens: cache_read,
        cache_write_tokens: cache_write,
        cost_micros: cost_micros(&data["cost"]),
        duration_ms,
        ..Usage::default()
    }
}

fn session_usage(data: &Value, duration_ms: u64) -> Usage {
    let tokens = &data["tokens"];
    // OpenCode's `input` is the uncached part only; rein's input counts cached
    // input too, and its cache reads and writes are priced at their own rates.
    let cache_read = u64_field(&tokens["cache"], "read");
    let cache_write = u64_field(&tokens["cache"], "write");
    Usage {
        input_tokens: u64_field(tokens, "input")
            .saturating_add(cache_read)
            .saturating_add(cache_write),
        output_tokens: u64_field(tokens, "output").saturating_add(u64_field(tokens, "reasoning")),
        cached_input_tokens: cache_read,
        cache_write_tokens: cache_write,
        cost_micros: cost_micros(&data["cost"]),
        duration_ms,
        ..Usage::default()
    }
}

fn u64_field(value: &Value, key: &str) -> u64 {
    value[key]
        .as_u64()
        .or_else(|| value[key].as_f64().map(|value| value.max(0.0) as u64))
        .unwrap_or(0)
}

fn cost_micros(value: &Value) -> u64 {
    let usd = value
        .as_f64()
        .filter(|value| value.is_finite())
        .unwrap_or(0.0);
    if usd <= 0.0 {
        return 0;
    }
    (usd * 1_000_000.0).round() as u64
}

/// An event's `created` as epoch ms, or now when it has none.
fn event_ms(created: Option<f64>) -> i64 {
    created
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(|ms| ms as i64)
        .unwrap_or_else(|| Utc::now().timestamp_millis())
}

fn created_ms(value: &Value) -> Option<f64> {
    value["created"]
        .as_f64()
        .or_else(|| value["created"].as_i64().map(|value| value as f64))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// The event an OpenCode retry raises (ADR-201): shown on the turn, and it
/// restarts the turn's request window with the wait before the retry.
fn opencode_retry(
    detail: Option<&str>,
    attempt: Option<u32>,
    next: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> HarnessEvent {
    HarnessEvent::ProviderRetry {
        message: crate::progress::retry_message("OpenCode", detail),
        attempt,
        max_attempts: None,
        delay_ms: next
            .and_then(|next| (next - now).to_std().ok())
            .and_then(|delay| u64::try_from(delay.as_millis()).ok())
            .filter(|delay| *delay > 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event_type: &str, data: Value) -> Vec<HarnessEvent> {
        let mut parser = OpenCodeParser::new();
        parser.push_value(&serde_json::json!({
            "id": "evt_test",
            "created": 1_000,
            "type": event_type,
            "data": data,
        }))
    }

    #[test]
    fn only_the_last_cancellation_releases_the_original_reply_after_a_gap() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session("ses");
        parser.begin_post(100, Some("original".into()));
        parser.posted();
        parser.admission.begin("one".into(), "first".into());
        parser.admission.begin("two".into(), "second".into());
        let gap = parser.reconnected().unwrap();
        let cancel = |id: &str| json!({"type":"session.inbox.cancelled","data":{"inboxID":id}});
        let delta = |id: &str, text: &str| json!({"type":"session.text.delta","data":{"assistantMessageID":id,"delta":text}});
        parser.push_value(&delta("a", "held"));
        let complete = json!({
            "type":"session.text.ended","data":{"assistantMessageID":"a","text":"held"}
        });
        parser.push_value(&complete);
        assert!(matches!(
            parser.push_value(&cancel("one")).as_slice(),
            [HarnessEvent::SteerReceipt {
                accepted: false,
                ..
            }]
        ));
        let released = parser.push_value(&cancel("two"));
        assert!(matches!(released.as_slice(), [
            HarnessEvent::TextDelta { text },
            HarnessEvent::SteerReceipt { accepted: false, .. }
        ] if text == "held"));
        assert_eq!(parser.prompt_id.as_deref(), Some("original"));
        assert_eq!(parser.turn_probe(), Some(gap));
        assert!(parser.messages.contains("a"));
        assert!(parser.push_value(&complete).is_empty());
        let next = parser.push_value(&delta("b", "live"));
        assert!(matches!(next.as_slice(), [HarnessEvent::TextDelta { text }] if text == "live"));
    }

    /// A direct OpenCode session (no proxy) learns each model's window from
    /// OpenCode's own catalogue, and a step names the window of its model.
    #[test]
    fn a_step_names_the_window_of_the_model_that_ran_it() {
        let windows = model_windows(&serde_json::json!({
            "location": {"directory": "/workspace"},
            "data": [
                {"providerID": "opencode-go", "id": "glm-5.4", "limit": {"context": 1_000_000, "output": 131_072}},
                {"providerID": "cliproxy", "id": "small", "limit": {"context": 200_000, "input": 160_000}},
                {"providerID": "cliproxy", "id": "unknown", "limit": {}}
            ]
        }));
        assert_eq!(windows.get("opencode-go/glm-5.4"), Some(&1_000_000));
        // The input limit, when named, is what the prompt may fill.
        assert_eq!(windows.get("cliproxy/small"), Some(&160_000));
        assert!(!windows.contains_key("cliproxy/unknown"));

        let mut parser = OpenCodeParser::new();
        parser.set_model_windows(windows);
        let push = |parser: &mut OpenCodeParser, event_type: &str, data: Value| {
            parser.push_value(&serde_json::json!({
                "id": "evt", "created": 1_000, "type": event_type, "data": data,
            }))
        };
        push(
            &mut parser,
            "session.step.started",
            serde_json::json!({"model": {"id": "glm-5.4", "providerID": "opencode-go"}}),
        );
        let events = push(
            &mut parser,
            "session.step.ended",
            serde_json::json!({"tokens": {"input": 900, "output": 100, "reasoning": 0, "cache": {"read": 9_000, "write": 0}}}),
        );
        let context = events.iter().find_map(|event| match event {
            HarnessEvent::ContextUsage {
                used_tokens,
                window,
                ..
            } => Some((*used_tokens, *window)),
            _ => None,
        });
        assert_eq!(context, Some((10_000, Some(1_000_000))));
    }

    #[test]
    fn a_tool_without_a_rule_reads_as_words_not_json() {
        let input = serde_json::json!({ "url": "https://example.com/docs", "format": "markdown" });
        assert_eq!(tool_summary("webfetch", &input), "https://example.com/docs");
        let mcp = serde_json::json!({ "owner": "rein", "title": "Flaky auth test" });
        assert_eq!(
            tool_summary("mcp__github__create_issue", &mcp),
            "Flaky auth test"
        );
        assert_eq!(
            tool_summary("sleep", &serde_json::json!({ "seconds": 5 })),
            ""
        );
        let shell = serde_json::json!({ "command": "cd /w\n  && ls" });
        assert_eq!(tool_summary("bash", &shell), "cd /w && ls");
    }

    #[test]
    fn tool_names_map_to_states() {
        assert_eq!(state_for_tool("shell"), AgentState::RunningTool);
        assert_eq!(state_for_tool("read"), AgentState::Reading);
        assert_eq!(state_for_tool("grep"), AgentState::Searching);
        assert_eq!(state_for_tool("edit"), AgentState::Editing);
    }

    #[test]
    fn permission_actions_map_to_approval_kinds() {
        assert_eq!(permission_kind("shell"), ApprovalKind::Command);
        assert_eq!(permission_kind("edit"), ApprovalKind::FileChange);
        assert_eq!(permission_kind("webfetch"), ApprovalKind::Permission);
    }

    #[test]
    fn cost_is_converted_to_micros() {
        assert_eq!(cost_micros(&serde_json::json!(0.0123)), 12_300);
        assert_eq!(cost_micros(&serde_json::json!(0)), 0);
        assert_eq!(cost_micros(&serde_json::json!(null)), 0);
    }

    #[test]
    fn a_mutating_tool_reports_its_path() {
        let events = {
            let mut parser = OpenCodeParser::new();
            let mut events = parser.push_value(&serde_json::json!({
                "type": "session.tool.input.started",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1",
                          "id": "call_1", "name": "edit" }
            }));
            events.extend(parser.push_value(&serde_json::json!({
                "type": "session.tool.called",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1",
                          "id": "call_1", "input": { "filePath": "/workspace/a.rs" },
                          "executed": false }
            })));
            assert_eq!(parser.touched_paths(), ["/workspace/a.rs"]);
            events
        };
        assert!(matches!(
            events.last(),
            Some(HarnessEvent::ToolCall { tool_call })
                if tool_call.name == "edit"
                    && tool_call.summary == "/workspace/a.rs"
                    && tool_call.status == ToolCallStatus::Running
        ));
    }

    fn run(events: &[(&str, Value)]) -> Vec<HarnessEvent> {
        let mut parser = OpenCodeParser::new();
        events
            .iter()
            .flat_map(|(event_type, data)| {
                parser.push_value(&serde_json::json!({
                    "id": "evt", "created": 1_000, "type": event_type, "data": data,
                }))
            })
            .collect()
    }

    fn ends(events: &[HarnessEvent]) -> Vec<TurnStatus> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TurnCompleted { status, .. } => Some(*status),
                _ => None,
            })
            .collect()
    }

    /// A failed step that OpenCode retries is not the end of the turn; the
    /// execution's own end is (t3code v2 adapter: only `session.execution.*`).
    #[test]
    fn a_retried_failed_step_does_not_end_the_turn() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let failed = serde_json::json!({
            "sessionID": "ses_1",
            "error": { "message": "upstream 502", "status": 502 },
            "tokens": { "input": 10, "output": 0 },
        });
        let events = run(&[
            ("session.execution.started", s.clone()),
            ("session.step.started", s.clone()),
            ("session.step.failed", failed),
            (
                "session.retry.scheduled",
                serde_json::json!({ "sessionID": "ses_1", "error": { "message": "upstream 502" } }),
            ),
            ("session.step.started", s.clone()),
            (
                "session.step.ended",
                serde_json::json!({ "sessionID": "ses_1", "tokens": { "input": 20, "output": 5 } }),
            ),
            ("session.execution.succeeded", s),
        ]);
        assert_eq!(ends(&events), [TurnStatus::Completed]);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::Error { .. })),
            "a retried step raises no failure: {events:?}"
        );
        // The retry is shown on the turn and restarts its request window
        // (ADR-201).
        assert!(
            events.iter().any(|event| matches!(
                event,
                HarnessEvent::ProviderRetry { message, .. }
                    if message == "OpenCode is retrying a failed request: upstream 502"
            )),
            "{events:?}"
        );
        let Some(HarnessEvent::TurnCompleted { usage, .. }) = events.last() else {
            panic!("the turn ends last");
        };
        assert_eq!(usage.input_tokens, 30, "the failed step's usage counts");
    }

    /// A scheduled retry names its attempt (OpenCode counts the first request
    /// as 1) and when it fires; the legacy status form names both too
    /// (ADR-201).
    #[test]
    fn a_retry_carries_its_attempt_and_wait() {
        let mut parser = OpenCodeParser::new();
        let at = (Utc::now() + chrono::Duration::seconds(30)).timestamp_millis();
        let events = parser.push_value(&serde_json::json!({
            "id": "evt", "created": 1_000, "type": "session.retry.scheduled",
            "data": { "sessionID": "ses_1", "attempt": 3, "at": at, "error": { "message": "overloaded" } },
        }));
        let events = without_session(events);
        let [
            HarnessEvent::ProviderRetry {
                message,
                attempt,
                max_attempts,
                delay_ms,
            },
        ] = &events[..]
        else {
            panic!("one retry: {events:?}");
        };
        assert_eq!(message, "OpenCode is retrying a failed request: overloaded");
        assert_eq!((*attempt, *max_attempts), (Some(2), None));
        assert!(
            delay_ms.is_some_and(|delay| (20_000..=30_000).contains(&delay)),
            "{delay_ms:?}"
        );
        let events = run(&[(
            "session.status",
            serde_json::json!({ "sessionID": "ses_1", "status": { "type": "retry", "attempt": 2, "message": "upstream 503" } }),
        )]);
        let events = without_session(events);
        assert!(
            matches!(
                &events[..],
                [HarnessEvent::ProviderRetry {
                    attempt: Some(2),
                    delay_ms: None,
                    ..
                }]
            ),
            "{events:?}"
        );
    }

    fn refused(at_ms: i64, error: Value) -> Value {
        serde_json::json!({ "sessionID": "ses_1", "attempt": 2, "at": at_ms, "error": error })
    }

    fn limits(events: &[HarnessEvent]) -> Vec<(Option<DateTime<Utc>>, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::LimitHit {
                    reset_at,
                    auto_resume,
                } => Some((*reset_at, *auto_resume)),
                _ => None,
            })
            .collect()
    }

    fn retries(events: &[HarnessEvent]) -> usize {
        events
            .iter()
            .filter(|event| matches!(event, HarnessEvent::ProviderRetry { .. }))
            .count()
    }

    /// OpenCode retries a 429 by itself: one that works seconds later never
    /// was a limit, or the finished thread would be resumed for nothing.
    #[test]
    fn a_retried_429_that_works_is_no_limit() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let error = serde_json::json!({ "type": "provider.rate-limit", "message": "Too many requests", "status": 429 });
        let events = run(&[
            ("session.execution.started", s.clone()),
            (
                "session.retry.scheduled",
                refused(Utc::now().timestamp_millis() + 2_000, error),
            ),
            (
                "session.status",
                serde_json::json!({ "sessionID": "ses_1", "status": { "type": "retry", "attempt": 1, "message": "429 Too Many Requests" } }),
            ),
            ("session.execution.succeeded", s),
        ]);
        assert!(limits(&events).is_empty(), "{events:?}");
        assert_eq!(retries(&events), 2);
        assert_eq!(ends(&events), [TurnStatus::Completed]);
    }

    /// Retries that end in a failure are one limit, with the reset the
    /// provider named for a failure that names none.
    #[test]
    fn a_retried_429_that_fails_is_one_limit_with_its_reset() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let reset = Utc::now().timestamp() + 3_600;
        let error = serde_json::json!({ "type": "provider.rate-limit", "message": "slow down", "status": 429,
            "response": { "body": format!("{{\"resets_at\":{reset}}}") } });
        for end in [
            serde_json::json!({ "sessionID": "ses_1", "error": { "type": "provider.rate-limit", "message": "slow down", "status": 429 } }),
            s.clone(),
        ] {
            let events = run(&[
                ("session.execution.started", s.clone()),
                (
                    "session.retry.scheduled",
                    refused(Utc::now().timestamp_millis() + 2_000, error.clone()),
                ),
                ("session.execution.failed", end),
            ]);
            let limits = limits(&events);
            assert_eq!(limits.len(), 1, "{events:?}");
            assert_eq!(limits[0].0.map(|at| at.timestamp()), Some(reset));
            assert!(limits[0].1);
            assert_eq!(ends(&events), [TurnStatus::Failed]);
        }
    }

    /// An overloaded service is not the account's limit, and a failure of
    /// another kind after a refusal is reported as itself.
    #[test]
    fn an_overload_or_another_failure_is_no_limit() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let overloaded = serde_json::json!({ "type": "provider.rate-limit", "message": "overloaded", "status": 429,
            "response": { "body": "{\"error\":{\"type\":\"overloaded_error\"}}" } });
        let limited = serde_json::json!({ "type": "provider.rate-limit", "message": "slow down", "status": 429 });
        let upstream = serde_json::json!({ "type": "provider.internal", "message": "upstream 502", "status": 502 });
        for (retried, failed) in [(overloaded.clone(), overloaded), (limited, upstream)] {
            let events = run(&[
                ("session.execution.started", s.clone()),
                (
                    "session.retry.scheduled",
                    refused(Utc::now().timestamp_millis() + 2_000, retried),
                ),
                (
                    "session.execution.failed",
                    serde_json::json!({ "sessionID": "ses_1", "error": failed }),
                ),
            ]);
            assert!(limits(&events).is_empty(), "{events:?}");
            assert_eq!(retries(&events), 1);
            assert!(
                events.iter().any(|event| matches!(
                    event,
                    HarnessEvent::Error {
                        retryable: true,
                        ..
                    }
                )),
                "{events:?}"
            );
        }
    }

    /// The turn's end takes its own questions along; a subagent's stay.
    #[test]
    fn a_turns_end_drops_only_its_own_questions() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session("ses_own");
        for (id, session) in [
            ("frm_own", "ses_own"),
            ("frm_any", "global"),
            ("frm_child", "ses_child"),
        ] {
            let events = parser.push_value(&serde_json::json!({
                "type": "form.created",
                "data": { "form": { "id": id, "sessionID": session, "title": "Questions",
                    "fields": [{ "key": "q0", "type": "string", "title": "Name" }] } },
            }));
            assert!(
                matches!(&events[..], [HarnessEvent::ApprovalRequested { .. }]),
                "{events:?}"
            );
        }
        // No session's list names the one filed under none.
        let before = parser.open_approvals();
        let gone = parser.withdraw_missing(&before, &HashSet::new());
        assert!(
            matches!(&gone[..], [HarnessEvent::ApprovalWithdrawn { approval_id }] if approval_id == "frm_own"),
            "{gone:?}"
        );
        push_at(&mut parser, "session.execution.succeeded", 2_000.0);
        assert!(parser.open_approvals().is_empty());
        // Still to be refused: no execution's end cancels it.
        assert!(parser.form("frm_any").is_some());
        assert!(parser.form("frm_child").is_some());
    }

    /// A form being cancelled is pending until OpenCode says how it ended, and
    /// naming it again starts nothing new.
    #[test]
    fn a_declined_form_is_pending_until_it_ended() {
        let created = |id: &str, session: &str| {
            serde_json::json!({
                "type": "form.created",
                "data": { "form": { "id": id, "sessionID": session, "title": "Questions",
                    "fields": [{ "key": "q0", "type": "number", "title": "Port" }] } },
            })
        };
        let mut parser = OpenCodeParser::new();
        parser.adopt_session("ses_own");
        parser.begin_send(1_000);
        for (id, session) in [
            ("frm_own", "ses_own"),
            ("frm_any", "global"),
            ("frm_child", "ses_child"),
        ] {
            assert!(parser.push_value(&created(id, session)).is_empty());
            assert!(parser.push_value(&created(id, session)).is_empty());
        }
        assert_eq!(parser.take_declined_forms().len(), 3);
        assert_eq!(parser.declining().len(), 3);

        parser.push_value(&serde_json::json!({
            "type": "form.cancelled", "data": { "sessionID": "ses_child", "id": "frm_child" },
        }));
        assert_eq!(parser.declining_state("frm_child"), Declining::Closed);
        push_at(&mut parser, "session.execution.succeeded", 2_000.0);
        assert_eq!(parser.declining_state("frm_own"), Declining::Gone);
        // No execution's end cancels one that is filed under no session.
        assert_eq!(parser.declining_state("frm_any"), Declining::Open);
        parser.finish_declining("frm_any");
        assert!(parser.push_value(&created("frm_any", "global")).is_empty());
        assert!(parser.take_declined_forms().is_empty(), "it was settled");
    }

    /// Reasoning is not shown, but it keeps the turn's request window open
    /// with a throttled proof of life (ADR-201).
    #[test]
    fn reasoning_is_reported_as_progress_at_most_once_per_interval() {
        let delta = serde_json::json!({ "sessionID": "ses_1", "delta": "hmm" });
        let events = run(&[
            ("session.reasoning.delta", delta.clone()),
            ("session.reasoning.delta", delta),
        ]);
        assert_eq!(without_session(events), vec![HarnessEvent::Progress]);
    }

    /// `events` without the `SessionStarted` the first event of a session
    /// raises.
    fn without_session(events: Vec<HarnessEvent>) -> Vec<HarnessEvent> {
        events
            .into_iter()
            .filter(|event| !matches!(event, HarnessEvent::SessionStarted { .. }))
            .collect()
    }

    /// Recorded from OpenCode: a Stop fails the running step, then
    /// interrupts the execution. The turn is interrupted, not failed.
    #[test]
    fn a_step_failed_by_a_stop_ends_as_interrupted() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let events = run(&[
            ("session.execution.started", s.clone()),
            (
                "session.step.failed",
                serde_json::json!({ "sessionID": "ses_1", "error": { "message": "aborted" } }),
            ),
            ("session.execution.interrupted", s),
        ]);
        assert_eq!(ends(&events), [TurnStatus::Interrupted]);
    }

    /// VT-8: `POST /api/session/{id}/compact` runs as an execution of its
    /// own; its start, its summary and its end are reported (ADR-245).
    #[test]
    fn a_compaction_reports_its_summary_from_the_live_fixture() {
        let mut parser = OpenCodeParser::new();
        let events: Vec<HarnessEvent> =
            include_str!("../../tests/fixtures/opencode/compact_events.ndjson")
                .lines()
                .flat_map(|line| parser.push_line(line))
                .collect();
        let compactions: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Compaction {
                    trigger,
                    phase,
                    native_summary,
                    ..
                } => Some((*trigger, *phase, native_summary.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(compactions.len(), 2, "{compactions:?}");
        assert_eq!(compactions[0].0, rein_protocol::CompactionTrigger::Manual);
        assert_eq!(compactions[0].1, rein_protocol::CompactionStatus::Running);
        assert_eq!(compactions[1].1, rein_protocol::CompactionStatus::Completed);
        let summary = compactions[1].2.as_ref().expect("the summary");
        assert_eq!(
            summary.source,
            rein_protocol::NativeSummarySource::OpencodeDelta
        );
        assert!(summary.text.starts_with("## Objective"), "{}", summary.text);
        assert_eq!(ends(&events), [TurnStatus::Completed]);
    }

    /// Without the text on `ended`, the deltas are the summary.
    #[test]
    fn a_compaction_without_text_on_its_end_keeps_the_deltas() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let events = run(&[
            ("session.execution.started", s.clone()),
            (
                "session.compaction.started",
                serde_json::json!({ "sessionID": "ses_1", "reason": "auto" }),
            ),
            (
                "session.compaction.delta",
                serde_json::json!({ "sessionID": "ses_1", "text": "## Objective\n" }),
            ),
            (
                "session.compaction.delta",
                serde_json::json!({ "sessionID": "ses_1", "text": "- ship it" }),
            ),
            ("session.compaction.ended", s.clone()),
            ("session.execution.succeeded", s),
        ]);
        let summary = events.iter().find_map(|event| match event {
            HarnessEvent::Compaction {
                phase: rein_protocol::CompactionStatus::Completed,
                trigger,
                native_summary,
                ..
            } => Some((*trigger, native_summary.clone())),
            _ => None,
        });
        let (trigger, summary) = summary.expect("a completed compaction");
        assert_eq!(trigger, rein_protocol::CompactionTrigger::Auto);
        assert_eq!(summary.unwrap().text, "## Objective\n- ship it");
    }

    #[test]
    fn a_failed_compaction_is_reported_with_its_reason() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let events = run(&[
            ("session.execution.started", s.clone()),
            ("session.compaction.started", s.clone()),
            (
                "session.compaction.failed",
                serde_json::json!({ "sessionID": "ses_1", "error": { "message": "too long" } }),
            ),
        ]);
        assert!(
            events.iter().any(|event| matches!(
                event,
                HarnessEvent::Compaction {
                    phase: rein_protocol::CompactionStatus::Failed,
                    error: Some(error),
                    ..
                } if error == "too long"
            )),
            "{events:?}"
        );
    }

    #[test]
    fn a_failed_compaction_does_not_end_the_turn() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let events = run(&[
            ("session.execution.started", s.clone()),
            ("session.compaction.started", s.clone()),
            (
                "session.compaction.failed",
                serde_json::json!({ "sessionID": "ses_1", "reason": "auto", "error": { "message": "too long" } }),
            ),
            ("session.step.started", s.clone()),
            ("session.execution.succeeded", s),
        ]);
        assert_eq!(ends(&events), [TurnStatus::Completed]);
    }

    /// An execution that fails without naming why reports the failed step's
    /// error.
    #[test]
    fn an_execution_failure_without_an_error_names_the_failed_step() {
        let s = serde_json::json!({ "sessionID": "ses_1" });
        let events = run(&[
            ("session.execution.started", s.clone()),
            (
                "session.step.failed",
                serde_json::json!({ "sessionID": "ses_1", "error": { "message": "model refused the request", "status": 400 } }),
            ),
            ("session.execution.failed", s),
        ]);
        assert_eq!(ends(&events), [TurnStatus::Failed]);
        assert!(events.iter().any(|event| matches!(
            event,
            HarnessEvent::Error { message, retryable: false } if message.contains("model refused")
        )), "{events:?}");
    }

    #[test]
    fn touched_paths_are_capped() {
        let mut parser = OpenCodeParser::new();
        for index in 0..(TOUCHED_PATH_LIMIT + 10) {
            parser.push_value(&serde_json::json!({
                "type": "session.tool.input.started",
                "data": { "sessionID": "ses_1", "id": format!("edit_{index}"), "name": "edit" }
            }));
            parser.push_value(&serde_json::json!({
                "type": "session.tool.called",
                "data": { "sessionID": "ses_1", "id": format!("edit_{index}"),
                          "input": { "filePath": format!("/w/{index}.rs") } }
            }));
        }
        assert_eq!(parser.touched_paths().len(), TOUCHED_PATH_LIMIT);
    }

    #[test]
    fn unknown_events_are_ignored() {
        assert!(
            event("something.new", serde_json::json!({ "sessionID": "ses_1" }))
                .iter()
                .all(|event| matches!(event, HarnessEvent::SessionStarted { .. }))
        );
    }

    fn push_at(parser: &mut OpenCodeParser, event_type: &str, created: f64) -> Vec<HarnessEvent> {
        parser.push_value(&serde_json::json!({
            "type": event_type,
            "created": created,
            "data": { "sessionID": "ses_own" },
        }))
    }

    fn completed(events: &[HarnessEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
    }

    /// An end is lost in a gap and a reconcile reads the old end from
    /// history; before it applies, OpenCode starts another execution. The
    /// old end must not settle the new execution, and the new execution's
    /// own live end still settles it.
    #[test]
    fn an_old_end_read_before_a_new_execution_does_not_settle_it() {
        let old_end = HistoryEnd {
            idle_id: None,
            outcome: "succeeded".into(),
            error: Value::Null,
            created_ms: 1_500.0,
            parts: Vec::new(),
        };

        let mut parser = OpenCodeParser::new();
        parser.begin_send(1_000);
        push_at(&mut parser, "session.execution.started", 1_000.0);
        let probe = parser.turn_probe().expect("a turn is open");
        // The first execution's end is lost; a second one starts live.
        push_at(&mut parser, "session.execution.started", 2_000.0);
        assert_eq!(
            parser.turn_probe().map(|probe| probe.since_ms),
            Some(probe.since_ms),
            "the turn keeps its start time"
        );
        assert!(parser.settle_from_history(&probe, &old_end).is_empty());
        assert!(completed(&push_at(
            &mut parser,
            "session.execution.succeeded",
            3_000.0
        )));

        // Control: with no new start, the same probe does settle the turn.
        let mut parser = OpenCodeParser::new();
        parser.begin_send(1_000);
        push_at(&mut parser, "session.execution.started", 1_000.0);
        let probe = parser.turn_probe().expect("a turn is open");
        assert!(completed(&parser.settle_from_history(&probe, &old_end)));
    }

    /// The live stream and a reconcile can both report one ask: it raises
    /// one card.
    #[test]
    fn the_same_permission_ask_twice_raises_one_approval() {
        let mut parser = OpenCodeParser::new();
        let ask = serde_json::json!({
            "type": "permission.asked",
            "data": { "sessionID": "ses_own", "id": "per_1", "action": "shell",
                      "resources": ["ls"] },
        });
        let approvals = |events: Vec<HarnessEvent>| {
            events
                .into_iter()
                .filter(|event| matches!(event, HarnessEvent::ApprovalRequested { .. }))
                .count()
        };
        assert_eq!(approvals(parser.push_value(&ask)), 1);
        assert_eq!(approvals(parser.push_value(&ask)), 0);
    }
}
