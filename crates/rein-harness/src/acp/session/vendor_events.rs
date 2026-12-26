//! Where a named agent's frames differ from the shared mapping: Kiro's
//! subagents, steering notes and permission details, and fx's error results,
//! steers and retries. [`AcpVendor::Standard`] passes straight through.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use rein_protocol::{
    ApprovalKind, CompactionTrigger, HarnessCommand, HarnessCommandKind, ToolCallStatus,
    TurnStatus, Usage,
};
use serde_json::{Map, Value};
use tokio::sync::watch;

use super::{AcpSessionPolicy, AcpShared, lock, map_update, usage_from_acp};
use crate::HarnessEvent;
use crate::acp::native_subagents::NativeSubagents;
use crate::acp::vendor::{AcpVendor, SteerLedger};
use crate::acp::{
    AcpClient, AcpError, AcpMcpServer, AcpPermissionRequest, AcpPromptResult, AcpSessionInfo,
    AcpToolCall, AcpUpdate, PromptContent, fx, kiro, vendor,
};

/// How long closing and reopening an fx session after a Stop may take, each.
const REOPEN_BOUND: Duration = Duration::from_secs(10);
/// How many of Kiro's own calls a session remembers to hide.
const HIDDEN_LIMIT: usize = 64;

/// What the session keeps for a named agent.
#[derive(Debug)]
pub(super) struct VendorState {
    /// Whether the thread runs in Full access.
    pub(super) full_access: bool,
    pub(super) steers: SteerLedger,
    pub(super) subagents: NativeSubagents,
    /// The newest prompt generation the agent is known to have started.
    pub(super) started: watch::Sender<u64>,
    /// When the running prompt was sent.
    pub(super) prompt_sent_at: Option<tokio::time::Instant>,
    notes: kiro::SteeringNotes,
    hidden: VecDeque<String>,
}

impl VendorState {
    pub(super) fn new() -> Self {
        Self {
            full_access: false,
            steers: SteerLedger::default(),
            subagents: NativeSubagents::default(),
            started: watch::channel(0).0,
            prompt_sent_at: None,
            notes: kiro::SteeringNotes::default(),
            hidden: VecDeque::new(),
        }
    }

    fn mark_started(&self, generation: u64) {
        self.started.send_if_modified(|started| {
            let newer = *started < generation;
            *started = (*started).max(generation);
            newer
        });
    }
}

/// Maps one update of the running turn.
pub(super) fn map(
    client: &AcpClient,
    update: AcpUpdate,
    meta: &Value,
    generation: u64,
    shared: &Arc<Mutex<AcpShared>>,
) -> Vec<HarnessEvent> {
    match client.vendor() {
        AcpVendor::Standard => map_update(&update, shared),
        AcpVendor::Kiro => {
            let kiro = meta.get("kiro").unwrap_or(&Value::Null);
            map_kiro(client, update, kiro, generation, shared)
        }
        AcpVendor::Fx => map_fx(&update, meta.get("fx").unwrap_or(&Value::Null), shared),
    }
}

fn map_kiro(
    client: &AcpClient,
    mut update: AcpUpdate,
    kiro: &Value,
    generation: u64,
    shared: &Arc<Mutex<AcpShared>>,
) -> Vec<HarnessEvent> {
    if let Some(call) = tool_call(&mut update) {
        if hides(call, kiro, shared) {
            return Vec::new();
        }
        kiro::plain_diff_paths(call);
    }
    if kiro::shows_a_running_prompt(&update, kiro) {
        lock(shared).vendor.mark_started(generation);
    }
    if let Some((id, launch)) = kiro::subagent_of(kiro) {
        if !launch {
            return subagent_output(id, &update, shared);
        }
        let mut events = map_update(&update, shared);
        if let Some(call) = tool_call(&mut update) {
            let report = kiro::subagent(call, kiro, id);
            events.extend(lock(shared).vendor.subagents.apply(report, Utc::now()));
        }
        return events;
    }
    match &mut update {
        AcpUpdate::SessionInfo { .. } => return kiro_info(kiro, shared),
        AcpUpdate::AgentMessageChunk { content } => {
            let mut shared = lock(shared);
            for chunk in content {
                if let Some(text) = chunk.text.take() {
                    chunk.text = Some(shared.vendor.notes.filter(text));
                }
            }
        }
        _ => {}
    }
    let mut events = map_update(&update, shared);
    for event in &mut events {
        match event {
            HarnessEvent::ToolCall { tool_call } => {
                if let Some(status) = kiro::refined_status(kiro)
                    && tool_call.status == ToolCallStatus::Failed
                {
                    tool_call.status = status;
                }
            }
            HarnessEvent::CommandsAdvertised { commands } => {
                if kiro::compacts(&client.capabilities().raw)
                    && !commands.iter().any(|known| known.name == "compact")
                {
                    commands.push(compact_command());
                }
            }
            _ => {}
        }
    }
    events
}

fn kiro_info(kiro: &Value, shared: &Mutex<AcpShared>) -> Vec<HarnessEvent> {
    let mut shared = lock(shared);
    match kiro::info(kiro) {
        Some(kiro::Info::SteerRead(id)) => {
            shared.vendor.notes.arm();
            shared.vendor.steers.read(&id).into_iter().collect()
        }
        // Kiro also clears the steers it read; those are answered already.
        Some(kiro::Info::SteersCleared(ids)) => ids
            .iter()
            .filter_map(|id| shared.vendor.steers.dropped(id))
            .collect(),
        Some(kiro::Info::Compacted(phase)) => vec![HarnessEvent::Compaction {
            trigger: CompactionTrigger::Auto,
            phase,
            pre_tokens: None,
            post_tokens: None,
            native_summary: None,
            error: None,
        }],
        Some(kiro::Info::TurnStarted) | None => Vec::new(),
    }
}

/// Whether this is a call Kiro made for itself, which only its first frame
/// says.
fn hides(call: &AcpToolCall, kiro: &Value, shared: &Mutex<AcpShared>) -> bool {
    let mut shared = lock(shared);
    let hidden = &mut shared.vendor.hidden;
    if kiro::is_cloud_config(kiro) && !hidden.contains(&call.tool_call_id) {
        if hidden.len() >= HIDDEN_LIMIT {
            hidden.pop_front();
        }
        hidden.push_back(call.tool_call_id.clone());
    }
    hidden.contains(&call.tool_call_id)
}

/// A frame a subagent wrote. Its text is not the thread's reply, and its
/// calls count on its own row; the files it changed are still the thread's.
fn subagent_output(
    id: &str,
    update: &AcpUpdate,
    shared: &Arc<Mutex<AcpShared>>,
) -> Vec<HarnessEvent> {
    let mut events = Vec::new();
    match update {
        AcpUpdate::AgentMessageChunk { .. } => {
            if let Some(text) = update.text() {
                lock(shared).vendor.subagents.note_text(id, &text);
            }
        }
        AcpUpdate::ToolCall { tool_call } | AcpUpdate::ToolCallUpdate { tool_call } => {
            let _ = map_update(update, shared);
            events.extend(lock(shared).vendor.subagents.note_tool(
                id,
                &tool_call.tool_call_id,
                tool_call.title.as_deref().unwrap_or_default(),
            ));
        }
        _ => {}
    }
    events.extend(lock(shared).progress.tick());
    events
}

fn map_fx(update: &AcpUpdate, fx: &Value, shared: &Arc<Mutex<AcpShared>>) -> Vec<HarnessEvent> {
    match update {
        AcpUpdate::UserMessageChunk { .. } => fx::steer_read(fx)
            .and_then(|request| {
                let key = crate::acp::request_key(request);
                lock(shared).vendor.steers.read(&key)
            })
            .into_iter()
            .collect(),
        AcpUpdate::SessionInfo { .. } => fx::provider_retry(fx).into_iter().collect(),
        AcpUpdate::ToolCall { tool_call } | AcpUpdate::ToolCallUpdate { tool_call } => {
            let mut events = map_update(update, shared);
            if let Some((status, message)) = fx::failure(tool_call) {
                for event in &mut events {
                    if let HarnessEvent::ToolCall { tool_call } = event {
                        tool_call.status = status;
                        tool_call.output = Some(message.clone());
                    }
                }
            }
            let mut shared = lock(shared);
            let subagents = &mut shared.vendor.subagents;
            if fx::launches_subagent(tool_call) || subagents.launched_by(&tool_call.tool_call_id) {
                events.extend(subagents.apply(fx::subagent(tool_call), Utc::now()));
            }
            events
        }
        _ => map_update(update, shared),
    }
}

fn tool_call(update: &mut AcpUpdate) -> Option<&mut AcpToolCall> {
    match update {
        AcpUpdate::ToolCall { tool_call } | AcpUpdate::ToolCallUpdate { tool_call } => {
            Some(tool_call)
        }
        _ => None,
    }
}

fn compact_command() -> HarnessCommand {
    HarnessCommand {
        name: "compact".into(),
        kind: HarnessCommandKind::Command,
        invocation: "/compact".into(),
        description: Some("Compact the conversation".into()),
        argument_hint: None,
    }
}

/// Leaves out the choices rein does not offer for this agent.
pub(super) fn narrow(
    client: &AcpClient,
    mut request: AcpPermissionRequest,
) -> AcpPermissionRequest {
    if client.vendor() == AcpVendor::Kiro {
        request.options = kiro::offered(request.options);
    }
    request
}

/// The answer rein gives by itself, if any.
///
/// Kiro with autopilot on still asks before it changes a file or runs a
/// command. Full access is the person's answer to that, once for each
/// request: a request without a one-time choice is still theirs to answer.
pub(super) fn answer<'a>(
    client: &AcpClient,
    request: &'a AcpPermissionRequest,
    generation: u64,
    shared: &Mutex<AcpShared>,
) -> Option<&'a str> {
    let shared = lock(shared);
    let stopped = generation != 0 && generation <= shared.cancelled_through;
    if client.vendor() != AcpVendor::Kiro || !shared.vendor.full_access || stopped {
        return None;
    }
    kiro::allow_once(&request.options)
}

/// Puts what the agent says about a request on its card.
pub(super) fn describe_approval(
    client: &AcpClient,
    request: &AcpPermissionRequest,
    shared: &Mutex<AcpShared>,
    mut asked: HarnessEvent,
) -> HarnessEvent {
    if client.vendor() != AcpVendor::Kiro {
        return asked;
    }
    if let HarnessEvent::ApprovalRequested {
        kind,
        prompt,
        native_subagent,
        ..
    } = &mut asked
    {
        if *kind != ApprovalKind::Question
            && let Some((known_kind, known_prompt)) = kiro::approval(&request.raw)
        {
            *kind = known_kind;
            *prompt = known_prompt;
        }
        *native_subagent = request
            .tool_call
            .as_ref()
            .and_then(|call| lock(shared).vendor.subagents.owner_of(&call.tool_call_id));
    }
    asked
}

/// Closes what the turn left open, ahead of its last events.
pub(super) fn settle(
    client: &AcpClient,
    generation: u64,
    shared: &Mutex<AcpShared>,
    events: &mut Vec<HarnessEvent>,
) {
    if client.vendor() == AcpVendor::Standard {
        return;
    }
    let turn = events
        .iter()
        .find_map(|event| match event {
            HarnessEvent::TurnCompleted { status, .. } => Some(*status),
            _ => None,
        })
        .unwrap_or(TurnStatus::Failed);
    let mut shared = lock(shared);
    let vendor = &mut shared.vendor;
    vendor.mark_started(generation);
    vendor.prompt_sent_at = None;
    let mut closing: Vec<HarnessEvent> = vendor
        .notes
        .finish()
        .map(|text| HarnessEvent::TextDelta { text })
        .into_iter()
        .collect();
    closing.extend(vendor.subagents.settle(turn, Utc::now()));
    closing.extend(vendor.steers.settle(generation));
    closing.append(events);
    *events = closing;
}

/// Folds the answer to a prompt sent while another ran into the turn's.
///
/// Antigravity carries the turn on under the newer prompt, so its answer is
/// the turn's. fx answers a steer beside the turn: with an error or `dropped`
/// when nothing was read, which says nothing about the turn itself.
pub(super) fn follow(
    vendor: AcpVendor,
    turn: Result<AcpPromptResult, AcpError>,
    steer: Result<AcpPromptResult, AcpError>,
    request_key: &str,
    shared: &Mutex<AcpShared>,
    previous: &mut Usage,
    receipts: &mut Vec<HarnessEvent>,
) -> Result<AcpPromptResult, AcpError> {
    if vendor == AcpVendor::Fx {
        let unread = match &steer {
            Err(AcpError::Rpc { .. }) => true,
            Ok(reply) => fx::steer_dropped(&reply.raw),
            Err(_) => false,
        };
        let mut shared = lock(shared);
        if unread {
            receipts.extend(shared.vendor.steers.dropped(request_key));
            return turn;
        }
        if let Ok(reply) = &steer {
            receipts.extend(shared.vendor.steers.read(request_key));
            // An absorbed steer acknowledges delivery only. The original
            // prompt still owns the stop reason and usage for the turn.
            if turn.is_err() || fx::steer_absorbed(&reply.raw) {
                return turn;
            }
        }
    }
    if let Ok(prompt) = &turn {
        previous.merge(&usage_from_acp(&prompt.usage, 0));
    }
    steer
}

/// Waits, for an agent that can lose a cancel sent right after the prompt,
/// until it started the prompt or the bound passed. Returns whether the same
/// prompt still runs.
pub(super) async fn prompt_started(
    client: &AcpClient,
    shared: &Mutex<AcpShared>,
    prompt_running: &AtomicBool,
) -> bool {
    let Some(bound) = client.vendor().cancel_hold() else {
        return true;
    };
    let generation = client.prompt_generation();
    let (mut started, sent_at) = {
        let shared = lock(shared);
        (
            shared.vendor.started.subscribe(),
            shared.vendor.prompt_sent_at,
        )
    };
    let deadline = sent_at.unwrap_or_else(tokio::time::Instant::now) + bound;
    let _ = tokio::time::timeout_at(deadline, async {
        let _ = started.wait_for(|newest| *newest >= generation).await;
    })
    .await;
    client.prompt_generation() == generation && prompt_running.load(Ordering::SeqCst)
}

/// The one text a steer carries. Neither agent takes anything else.
pub(super) fn steer_text(content: &[PromptContent]) -> Option<String> {
    content
        .iter()
        .map(|block| match block {
            PromptContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .map(|texts| texts.join("\n\n"))
        .filter(|text| !text.trim().is_empty())
}

/// How to open an fx session again after a Stop.
#[derive(Debug)]
pub(super) struct Reopen {
    pub(super) workspace: PathBuf,
    pub(super) servers: Vec<AcpMcpServer>,
    pub(super) params: Map<String, Value>,
}

/// What the next prompt must still run with after an fx Stop.
#[derive(PartialEq, Eq)]
pub(super) struct FxSelection {
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
}

impl From<&AcpSessionInfo> for FxSelection {
    fn from(session: &AcpSessionInfo) -> Self {
        Self {
            provider: vendor::current_value(&session.config_options, fx::PROVIDER_OPTION),
            model: session.current_model_id.clone(),
            effort: session.current_effort.clone(),
            mode: session.current_mode_id.clone(),
        }
    }
}

/// Ends the subagents a stopped fx turn left working.
///
/// fx's cancel ends the turn's wait for them, not their work; closing the
/// session does. It is opened again at once, so the thread goes on in it. When
/// that fails, or the session comes back with different settings, the
/// process is ended and the next message continues the session in a new one.
pub(super) async fn stop_fx_subagents(
    client: &AcpClient,
    session_id: &str,
    reopen: Option<(Arc<Reopen>, FxSelection)>,
    policy: &AcpSessionPolicy,
) -> Option<HarnessEvent> {
    if client.is_closed() {
        return None;
    }
    let reopened = async {
        let (reopen, expected) = reopen?;
        tokio::time::timeout(REOPEN_BOUND, client.close_session(session_id))
            .await
            .ok()?
            .ok()?;
        let mut session = tokio::time::timeout(
            REOPEN_BOUND,
            client.resume_session_with(
                session_id,
                &reopen.workspace,
                &reopen.servers,
                &reopen.params,
            ),
        )
        .await
        .ok()?
        .ok()?
        .prefer_config_options()
        .with_permissions(policy.permissions);
        super::fold_config(client, &mut session, None);
        (session.config_seq != 0
            && session.session_id == session_id
            && session.current_model_id.is_some()
            && session.current_mode_id.is_some()
            && FxSelection::from(&session) == expected)
            .then_some(())
    }
    .await;
    if reopened.is_some() {
        return None;
    }
    client.kill();
    Some(HarnessEvent::Notice {
        message: format!(
            "{} was ended to stop its subagents. The next message continues the session.",
            policy.failure_label
        ),
    })
}
