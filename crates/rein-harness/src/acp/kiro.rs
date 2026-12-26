//! Kiro's CLI over ACP, V3 engine.
//!
//! Kiro puts what ACP has no field for under `_meta.kiro`. This module reads
//! those fields and nothing else: it holds no session and sends nothing.

use std::time::Duration;

use rein_protocol::{ApprovalKind, CompactionStatus, NativeSubagentStatus, ToolCallStatus};
use serde_json::{Value, json};

use super::native_subagents::SubagentReport;
use super::{AcpPermissionOption, AcpToolCall, AcpToolStatus, AcpUpdate, ToolCallContent};

/// The option that selects the model. Kiro takes it before it lists it.
pub(super) const MODEL_OPTION: &str = "model";
/// The model Kiro documents as its default.
pub(super) const AUTO_MODEL: &str = "auto";
/// Queues a message for the running turn's next step.
pub(super) const STEER_METHOD: &str = "_session/steer";
/// Compacts the conversation. A `/compact` prompt is answered as chat.
pub(super) const COMPACT_METHOD: &str = "_kiro/session/compact";
/// Kiro 2.27 can drop a cancel or a steer sent just after the prompt. It does
/// not promise to say that a prompt started, so the wait is bounded.
pub(super) const CANCEL_HOLD: Duration = Duration::from_secs(2);
/// A call Kiro makes for itself around the start of a session.
const CLOUD_CONFIG_TOOL: &str = "fetch_cloud_config";
const STEERING_NOTE: &str = "[STEERING steer-";
/// How many files a review card names.
const REVIEW_FILES: usize = 20;

/// Kiro runs the person's hooks only for a client that asks. `v2` has Kiro run
/// them itself; `enabled` alone would hand them to rein.
pub(super) fn client_meta() -> Value {
    json!({"kiro": {"hooks": {"enabled": true, "v2": true}}})
}

/// Whether these agent capabilities are the V3 engine's.
pub(super) fn is_v3(capabilities: &Value) -> bool {
    capabilities
        .pointer("/_meta/kiro")
        .is_some_and(Value::is_object)
}

/// Whether this Kiro has [`COMPACT_METHOD`].
pub(super) fn compacts(capabilities: &Value) -> bool {
    capabilities
        .pointer("/_meta/kiro/extensionMethods")
        .and_then(Value::as_array)
        .is_some_and(|methods| {
            methods
                .iter()
                .any(|method| method.as_str() == Some(COMPACT_METHOD))
        })
}

/// Whether the same prompt can work when it is sent again.
pub(super) fn retryable(data: Option<&Value>) -> bool {
    data.and_then(|data| data.get("retryErrorType"))
        .and_then(Value::as_str)
        != Some("CLIENT_ERROR")
}

/// The id Kiro gave a steer it queued.
pub(super) fn queued_steer(reply: &Value) -> Option<&str> {
    reply
        .get("queued")
        .and_then(Value::as_bool)
        .filter(|queued| *queued)?;
    reply.get("messageId")?.as_str()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

/// What a `session_info_update` says, of the kinds rein acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Info {
    TurnStarted,
    SteerRead(String),
    SteersCleared(Vec<String>),
    Compacted(CompactionStatus),
}

pub(super) fn info(kiro: &Value) -> Option<Info> {
    match text(kiro, "kind")? {
        "turn_start" => Some(Info::TurnStarted),
        "steering_injected" => text(kiro, "messageId").map(|id| Info::SteerRead(id.to_owned())),
        "steering_cleared" => Some(Info::SteersCleared(
            kiro.get("messageIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        )),
        "summarization_completed" => {
            let status = kiro
                .pointer("/summarization/status")
                .and_then(Value::as_str);
            Some(Info::Compacted(if status == Some("success") {
                CompactionStatus::Completed
            } else {
                CompactionStatus::Failed
            }))
        }
        _ => None,
    }
}

/// Whether this update can only come from a prompt that is running.
pub(super) fn shows_a_running_prompt(update: &AcpUpdate, kiro: &Value) -> bool {
    match update {
        AcpUpdate::AgentMessageChunk { .. }
        | AcpUpdate::AgentThoughtChunk { .. }
        | AcpUpdate::ToolCall { .. }
        | AcpUpdate::ToolCallUpdate { .. }
        | AcpUpdate::Plan { .. } => true,
        AcpUpdate::SessionInfo { .. } => info(kiro) == Some(Info::TurnStarted),
        _ => false,
    }
}

/// Whether this call is Kiro fetching its own configuration.
pub(super) fn is_cloud_config(kiro: &Value) -> bool {
    text(kiro, "toolId") == Some(CLOUD_CONFIG_TOOL)
}

/// The subagent this frame belongs to: `launch` is the call that runs it,
/// anything else is the subagent's own output, which Kiro sends in the
/// parent's session.
pub(super) fn subagent_of(kiro: &Value) -> Option<(&str, bool)> {
    let id = text(kiro, "agentSubtaskId")?;
    Some((id, text(kiro, "kind") == Some("agent-subtask")))
}

pub(super) fn subagent(call: &AcpToolCall, kiro: &Value, id: &str) -> SubagentReport {
    let input = call.raw_input.as_ref().unwrap_or(&Value::Null);
    let output = call.raw_output.as_ref().and_then(Value::as_str);
    let status = match &call.status {
        AcpToolStatus::Completed => NativeSubagentStatus::Completed,
        AcpToolStatus::Cancelled => NativeSubagentStatus::Stopped,
        AcpToolStatus::Failed
            if text(kiro, "failureReason") == Some("cancelled")
                || output == Some("Sub-agent execution was cancelled") =>
        {
            NativeSubagentStatus::Stopped
        }
        AcpToolStatus::Failed => NativeSubagentStatus::Failed,
        _ => NativeSubagentStatus::Running,
    };
    let title = text(input, "explanation")
        .or_else(|| text(input, "name"))
        .or(call.title.as_deref())
        .unwrap_or("Kiro sub-agent");
    SubagentReport {
        task_id: id.to_owned(),
        tool_call_id: call.tool_call_id.clone(),
        title: title.to_owned(),
        prompt: text(input, "prompt").map(str::to_owned),
        agent_type: text(input, "name").map(str::to_owned),
        model: None,
        status,
        summary: output.map(str::to_owned),
    }
}

/// The status of a call Kiro says was refused, which ACP calls failed.
pub(super) fn refined_status(kiro: &Value) -> Option<ToolCallStatus> {
    (text(kiro, "failureReason") == Some("denied")).then_some(ToolCallStatus::Denied)
}

/// Kiro names a diff's file as a `file://` address and the same file in
/// `locations` as a path.
pub(super) fn plain_diff_paths(call: &mut AcpToolCall) {
    for item in &mut call.content {
        if let ToolCallContent::Diff(diff) = item
            && let Some(path) = diff.path.as_mut()
        {
            *path = plain_path(path).to_owned();
        }
    }
}

fn plain_path(path: &str) -> &str {
    let Some(rest) = path.strip_prefix("file://") else {
        return path;
    };
    // `file:///C:/work`: the slash before a drive is the address's.
    match rest.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &rest[1..],
        _ => rest,
    }
}

/// The choices rein offers. Kiro's "always" saves a rule for the whole
/// workspace or wider, which would outlive the thread, so one is offered only
/// when Kiro has no one-time choice of the same kind.
pub(super) fn offered(options: Vec<AcpPermissionOption>) -> Vec<AcpPermissionOption> {
    let has = |kind: &str| options.iter().any(|option| option.kind == kind);
    let (allow, reject) = (has("allow_once"), has("reject_once"));
    options
        .into_iter()
        .filter(|option| match option.kind.as_str() {
            "allow_always" => !allow,
            "reject_always" => !reject,
            _ => true,
        })
        .collect()
}

/// The one-time approval among `options`, the only one rein gives by itself.
pub(super) fn allow_once(options: &[AcpPermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|option| option.kind == "allow_once" && !option.option_id.trim().is_empty())
        .map(|option| option.option_id.as_str())
}

/// What a permission request asks. Its tool call has only a title ("Write
/// File"); the file or command is in `_meta.kiro`.
pub(super) fn approval(request: &Value) -> Option<(ApprovalKind, String)> {
    let kiro = request.pointer("/_meta/kiro")?;
    if text(kiro, "type") == Some("turn_approval") {
        return Some((ApprovalKind::FileChange, review_prompt(kiro)));
    }
    let consent = kiro.get("consent")?;
    let resource = text(consent, "resource")?;
    let tool = text(kiro, "toolId")
        .or_else(|| {
            request
                .pointer("/toolCall/title")
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty())
        })
        .unwrap_or("tool");
    Some(match text(consent, "capability") {
        Some("shell") => {
            let command = text(kiro, "command").unwrap_or(resource);
            (
                ApprovalKind::Command,
                format!("Allow `{tool}` to run {command}?"),
            )
        }
        Some("fs_write") => (
            ApprovalKind::FileChange,
            format!("Allow `{tool}` to change {resource}?"),
        ),
        Some("fs_read") => (
            ApprovalKind::Permission,
            format!("Allow `{tool}` to read {resource}?"),
        ),
        _ => (
            ApprovalKind::Permission,
            format!("Allow `{tool}` to use {resource}?"),
        ),
    })
}

fn review_prompt(kiro: &Value) -> String {
    let mut files: Vec<&str> = Vec::new();
    for entry in kiro
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(path) = entry.as_str().or_else(|| text(entry, "path")) {
            let path = plain_path(path);
            if !path.is_empty() && !files.contains(&path) {
                files.push(path);
            }
        }
    }
    if files.is_empty() {
        return "Keep the changes Kiro made in this turn?".into();
    }
    let more = files.len().saturating_sub(REVIEW_FILES);
    files.truncate(REVIEW_FILES);
    let named = files.join(", ");
    if more > 0 {
        format!("Keep Kiro's changes to {named} and {more} more?")
    } else {
        format!("Keep Kiro's changes to {named}?")
    }
}

/// Takes `[STEERING steer-…: …]` out of a reply.
///
/// After it reads a steer, Kiro's model ends its text with that note for
/// Kiro's own screen. It arrives in pieces, so a piece that could be its start
/// is held until the next one says.
#[derive(Debug, Default)]
pub(super) struct SteeringNotes {
    armed: bool,
    in_note: bool,
    held: String,
}

impl SteeringNotes {
    /// Kiro read a steer: a note may follow.
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }

    /// The part of `text` that is the reply.
    pub(super) fn filter(&mut self, text: String) -> String {
        if !self.armed {
            return text;
        }
        let mut pending = std::mem::take(&mut self.held);
        pending.push_str(&text);
        let mut shown = String::new();
        loop {
            if self.in_note {
                let Some(end) = pending.find(']') else {
                    return shown;
                };
                pending.drain(..=end);
                self.in_note = false;
            }
            if let Some(start) = pending.find(STEERING_NOTE) {
                shown.push_str(pending[..start].trim_end());
                pending.drain(..start + STEERING_NOTE.len());
                self.in_note = true;
                continue;
            }
            let split = pending.len() - possible_note_start(&pending);
            shown.push_str(&pending[..split]);
            self.held = pending.split_off(split);
            return shown;
        }
    }

    /// The turn ended. Returns held text that turned out to be the reply's.
    pub(super) fn finish(&mut self) -> Option<String> {
        let state = std::mem::take(self);
        Some(state.held).filter(|held| !held.is_empty())
    }
}

/// The length of the longest end of `text` a note could start with.
fn possible_note_start(text: &str) -> usize {
    (1..STEERING_NOTE.len())
        .rev()
        .find(|length| text.ends_with(&STEERING_NOTE[..*length]))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(kinds: &[(&str, &str)]) -> Vec<AcpPermissionOption> {
        kinds
            .iter()
            .map(|(id, kind)| AcpPermissionOption {
                option_id: (*id).into(),
                name: (*id).into(),
                kind: (*kind).into(),
            })
            .collect()
    }

    fn ids(options: &[AcpPermissionOption]) -> Vec<&str> {
        options
            .iter()
            .map(|option| option.option_id.as_str())
            .collect()
    }

    #[test]
    fn a_rule_that_outlives_the_thread_is_offered_only_without_a_one_time_choice() {
        let all = options(&[
            ("always-accept", "allow_always"),
            ("accept", "allow_once"),
            ("reject", "reject_once"),
            ("always-reject", "reject_always"),
        ]);
        let kept = offered(all);
        assert_eq!(ids(&kept), ["accept", "reject"]);
        assert_eq!(allow_once(&kept), Some("accept"));

        let lasting = offered(options(&[
            ("always-accept", "allow_always"),
            ("reject", "reject_once"),
        ]));
        assert_eq!(ids(&lasting), ["always-accept", "reject"]);
        assert_eq!(allow_once(&lasting), None);
    }

    /// Requests recorded from Kiro 2.32.
    #[test]
    fn a_request_names_the_command_or_the_files() {
        let write = json!({
            "toolCall": {"toolCallId": "t", "status": "pending", "title": "Write File"},
            "_meta": {"kiro": {"toolId": "fs_write", "consent": {
                "capability": "fs_write", "resource": "probe.txt", "workspaceRoot": "/w"}}}
        });
        assert_eq!(
            approval(&write),
            Some((
                ApprovalKind::FileChange,
                "Allow `fs_write` to change probe.txt?".into()
            ))
        );
        let run = json!({"_meta": {"kiro": {"toolId": "run_command", "command": "ls -la",
            "consent": {"capability": "shell", "resource": "ls"}}}});
        assert_eq!(
            approval(&run),
            Some((
                ApprovalKind::Command,
                "Allow `run_command` to run ls -la?".into()
            ))
        );
        let review = json!({"_meta": {"kiro": {"type": "turn_approval", "files": [
            {"path": "/w/a.rs"}, {"path": "file:///w/a.rs"}, "/w/b.rs"]}}});
        assert_eq!(
            approval(&review),
            Some((
                ApprovalKind::FileChange,
                "Keep Kiro's changes to /w/a.rs, /w/b.rs?".into()
            ))
        );
        assert_eq!(
            approval(&json!({"toolCall": {"title": "Write File"}})),
            None
        );
    }

    #[test]
    fn a_steering_note_is_taken_out_however_it_is_cut() {
        // The pieces a recorded Kiro 2.32 sent.
        let mut notes = SteeringNotes::default();
        notes.arm();
        let shown: String = [
            "steering",
            " fixture observed\n\n[",
            "STEERING steer-f5f",
            "9d167: Updated",
            " response",
            ".]",
        ]
        .into_iter()
        .map(|piece| notes.filter(piece.into()))
        .collect();
        assert_eq!(shown.trim_end(), "steering fixture observed");
        assert_eq!(notes.finish(), None);
    }

    #[test]
    fn text_that_only_looks_like_a_note_is_kept() {
        let mut notes = SteeringNotes::default();
        assert_eq!(notes.filter("see [".into()), "see [");
        notes.arm();
        assert_eq!(notes.filter("see [".into()), "see ");
        assert_eq!(
            notes.filter("STEERING] wheel [".into()),
            "[STEERING] wheel "
        );
        assert_eq!(notes.finish().as_deref(), Some("["));
        // The next turn read no steer.
        assert_eq!(notes.filter("[".into()), "[");
    }

    #[test]
    fn a_file_address_becomes_the_path_it_names() {
        assert_eq!(plain_path("file:///w/a.rs"), "/w/a.rs");
        assert_eq!(plain_path("file:///C:/w/a.rs"), "C:/w/a.rs");
        assert_eq!(plain_path("/w/a.rs"), "/w/a.rs");
    }

    #[test]
    fn a_cancelled_sub_agent_was_stopped_not_failed() {
        let kiro = json!({"kind": "agent-subtask", "agentSubtaskId": "child"});
        let call = AcpToolCall::from_value(&json!({
            "toolCallId": "call", "status": "failed",
            "title": "Sub-agent: general-task-execution",
            "rawInput": {"name": "general-task-execution", "prompt": "Wait",
                         "explanation": "Wait a while"},
            "rawOutput": "Sub-agent execution was cancelled"
        }));
        assert_eq!(subagent_of(&kiro), Some(("child", true)));
        let report = subagent(&call, &kiro, "child");
        assert_eq!(report.status, NativeSubagentStatus::Stopped);
        assert_eq!(report.title, "Wait a while");
        assert_eq!(report.agent_type.as_deref(), Some("general-task-execution"));
    }

    #[test]
    fn capabilities_and_errors_are_read_from_kiros_own_fields() {
        let v3 = json!({"_meta": {"kiro": {"extensionMethods": [COMPACT_METHOD]}}});
        assert!(is_v3(&v3) && compacts(&v3));
        assert!(!is_v3(&json!({"loadSession": true})));
        assert!(!compacts(&json!({"_meta": {"kiro": {}}})));
        assert!(!retryable(Some(&json!({"retryErrorType": "CLIENT_ERROR"}))));
        assert!(retryable(None));
        assert_eq!(
            queued_steer(&json!({"queued": true, "messageId": "steer-1"})),
            Some("steer-1")
        );
        assert_eq!(
            queued_steer(&json!({"queued": false, "messageId": "x"})),
            None
        );
    }
}
