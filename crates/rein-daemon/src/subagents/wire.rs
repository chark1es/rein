//! The subagent conversation between two of the account's daemons (ADR-157).
//!
//! A subagent on another computer travels the same peer-only Noise route as
//! shared MCP servers, `/secure-mcp` (ADR-037): direct, tailnet or relayed,
//! authenticated by each daemon's pinned key. The parent's daemon opens one
//! session per computer and says which conversation it wants:
//!
//! ```text
//! parent -> child host   {"rein_subagents": "rein-subagents-1"}
//! parent -> child host   {"id": 1, "method": "spawn", "params": RemoteSpawn}
//! child host -> parent   {"id": 1, "result": RemoteState}
//! child host -> parent   {"method": "updated", "params": {"view": SubagentView, "nested": RemoteNested}}
//! child host -> parent   {"method": "approvals", "params": RemoteApprovals}
//! child host -> parent   {"id": 1, "method": "confirm_grant", "params": RemoteConfirm}
//! parent -> child host   {"id": 1, "result": {"allowed": true}}
//! ```
//!
//! Requests are `spawn`, `get`, `cancel`, `respond`, `watch`, `follow_up`,
//! `stop_nested`, `threads_list` and `machine_load`; each answer carries the request's `id`, and an error is
//! `{"id", "error": WireError}`. The child's computer pushes `updated` (with
//! the child's own nested subagents) and `approvals` (the nested ones' too)
//! for every subagent this session spawned or watches, so the parent never
//! polls. A computer without `follow_up` or `stop_nested` answers that it does
//! not know the request, which the parent reports as "update rein there".
//!
//! `threads_list` is about no subagent: it reads one page of the computer's
//! own top-level threads ([`RemoteThreadsQuery`], [`RemoteThreadsPage`]), and
//! only while both computers allow it (`subagents/listing.rs`).
//! `machine_load` takes nothing and answers how much memory and CPU the
//! computer has free ([`RemoteMachineLoad`]), under a switch of its own on
//! both (`subagents/machine_load.rs`).
//!
//! The one request the other way is `confirm_grant`: before the child's
//! computer admits work a grant vouches for, it asks the parent's computer,
//! over this session, whether that grant still stands. Its ids count on
//! their own; a frame with a `method` is always a request.

use chrono::{DateTime, Utc};
use rein_protocol::{
    ApprovalDecision, HarnessKind, NativeSubagent, RuntimeMode, SubagentBudget, SubagentContext,
    SubagentId, SubagentIsolation, SubagentLaunch, SubagentView, ThreadId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::SubagentError;
use crate::threads::RemoteApprovalCue;

/// The JSON key of the subagent handshake on `/secure-mcp`.
pub const HANDSHAKE_KEY: &str = "rein_subagents";
/// The version this daemon speaks.
pub const HANDSHAKE: &str = "rein-subagents-1";

/// The parent's request to start a child on this computer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteSpawn {
    /// The id both daemons use for the subagent. A repeated spawn with the
    /// same id from the same computer answers with the child it started.
    pub subagent_id: SubagentId,
    /// The parent thread, on the parent's computer.
    pub parent_thread_id: ThreadId,
    /// The task as the caller wrote it.
    pub task: String,
    /// The child's first prompt, composed on the parent's computer: a files
    /// context already carries the files' contents, never their paths.
    pub prompt: String,
    /// Harness to run.
    pub harness: HarnessKind,
    /// Model slug (`default` for the harness's own).
    pub model: String,
    /// Shared workspace or a worktree, here.
    pub isolation: SubagentIsolation,
    /// The context the caller handed over, for the record.
    pub context: SubagentContext,
    /// The caps the caller asked for; this computer fills the rest.
    pub budget: SubagentBudget,
    /// The mode the parent's turn runs in now: the parent thread's mode,
    /// held to that turn's grant ceiling. The child inherits it, held only
    /// to this computer's own limit when one is set.
    pub runtime_mode: RuntimeMode,
    /// The outside grant the parent's turn ran under, when one did. The
    /// parent checked it was live just before sending; this computer cannot
    /// check it again, so work under it runs only while this run lasts.
    #[serde(default)]
    pub grant: Option<RemoteGrant>,
    /// The parent's reasoning effort.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// The parent's fast tier.
    #[serde(default)]
    pub fast: bool,
    /// Which of model, effort and fast the parent's agent named; only those
    /// are checked against this computer's lists. Absent from an older
    /// computer, which then has nothing checked.
    #[serde(default)]
    pub chosen: super::capabilities::Chosen,
    /// The child's title, role, limit and configured agent. `runtime_mode`
    /// is already held to the limit and `prompt` already carries the role, so
    /// a computer on an older rein, which reads none of this, still keeps to
    /// both; an agent it does not know to look for it refuses.
    #[serde(default)]
    pub launch: SubagentLaunch,
    /// The parent's own nesting depth (0 for a top-level thread).
    pub parent_depth: u32,
    /// What decides the folder the child runs in here.
    pub workspace: RemoteWorkspace,
}

/// What the child's computer uses to pick its folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteWorkspace {
    /// A project path or name on this computer, when the caller chose one.
    #[serde(default)]
    pub requested: Option<String>,
    /// The parent workspace's repository (`host/owner/repo`), when it has one.
    #[serde(default)]
    pub repo: Option<String>,
    /// The parent workspace under its home folder (`code/notes`), when it is
    /// there, with `/` separators.
    #[serde(default)]
    pub home_relative: Option<String>,
}

/// A subagent's state and waiting hands, as one answer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteState {
    /// The child's record on its computer.
    pub view: SubagentView,
    /// Approvals and questions waiting on the child thread.
    #[serde(default)]
    pub approvals: Vec<RemoteApprovalCue>,
    /// The child's own subagents. Absent from an older computer, which then
    /// leaves the parent's copy as it was.
    #[serde(default)]
    pub nested: Option<RemoteNested>,
}

/// The subagents a child runs itself, on its computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNested {
    /// Its harness's own subagents, newest record of each.
    #[serde(default)]
    pub native_subagents: Vec<NativeSubagent>,
    /// The rein subagents it spawned, newest first.
    #[serde(default)]
    pub subagents: Vec<SubagentView>,
}

/// The outside grant a parent's turn ran under, by the client it names.
/// Its token family stays on the parent's computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGrant {
    /// The grant's public client id.
    pub client_id: String,
    /// An opaque name for the token family ([`grant_ref`]), so the child's
    /// computer can ask the parent's to confirm it (`confirm_grant`) without
    /// the family leaving the parent's computer. Absent from an older
    /// computer, whose grant then cannot be confirmed and is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_ref: Option<String>,
}

/// The opaque name a grant family travels under: a hash, so the other
/// computer can ask after the grant (`confirm_grant`) without learning the
/// family.
pub fn grant_ref(family: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("rein-peer-grant:{family}").as_bytes());
    hex::encode(&digest[..16])
}

/// `confirm_grant`, asked by the child's computer of the parent's: does the
/// grant this child's current run was sent under still stand? Asked over the
/// session the parent opened, right before work under the grant is admitted
/// there; answered `{"allowed": bool}` from the parent's own grant store
/// (ADR-157). No answer in time, or no live session, counts as no.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteConfirm {
    /// The child, as the parent's computer knows it.
    pub subagent_id: SubagentId,
    /// The grant, by [`grant_ref`].
    pub grant_ref: String,
}

/// A follow-up message for a finished child.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteFollowUp {
    /// The subagent.
    pub subagent_id: SubagentId,
    /// The message its thread receives.
    pub message: String,
    /// The mode the calling turn runs in now (see [`RemoteSpawn`]): the new
    /// run inherits it, never the mode an earlier run had.
    pub runtime_mode: RuntimeMode,
    /// The outside grant the calling turn ran under, when one did.
    #[serde(default)]
    pub grant: Option<RemoteGrant>,
}

/// A subagent nested in a child to stop.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteStopNested {
    /// The child the nested one runs in.
    pub subagent_id: SubagentId,
    /// A harness task id or a rein subagent id inside it.
    pub nested_id: String,
}

/// Every approval waiting on one subagent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteApprovals {
    /// The subagent.
    pub subagent_id: SubagentId,
    /// The full set; one missing from it was answered or withdrawn.
    pub approvals: Vec<RemoteApprovalCue>,
}

/// One subagent named in a request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubagentRef {
    /// The subagent.
    pub subagent_id: SubagentId,
}

/// The parent's answer to one of the child's hands.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteRespond {
    /// The subagent.
    pub subagent_id: SubagentId,
    /// The approval id on the child's computer.
    pub approval_id: String,
    /// Approve, deny or cancel.
    pub decision: ApprovalDecision,
    /// The chosen option, for a question.
    #[serde(default)]
    pub option_id: Option<String>,
}

/// The subagents the parent follows on this session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteWatch {
    /// Every subagent to follow.
    pub subagent_ids: Vec<SubagentId>,
}

/// The answer to `watch`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteWatched {
    /// Each followed subagent this computer has.
    pub subagents: Vec<RemoteState>,
    /// Followed ids this computer has no record of.
    #[serde(default)]
    pub missing: Vec<SubagentId>,
}

/// `threads_list`: which of a computer's top-level threads to list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadsQuery {
    /// A project registered there: its id, folder or name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Only threads in this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RemoteThreadStatus>,
    /// Leave settled threads out.
    #[serde(default)]
    pub exclude_settled: bool,
    /// Include archived threads only when asked for.
    #[serde(default)]
    pub include_archived: bool,
    /// Threads to return; the answering computer caps it.
    pub limit: usize,
    /// Matching threads to skip.
    #[serde(default)]
    pub offset: usize,
}

/// The states a thread list can be narrowed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteThreadStatus {
    /// A turn or its background work runs.
    Working,
    /// The thread waits for the person.
    NeedsAttention,
    /// Neither.
    Idle,
}

/// The answer to `threads_list`. Every text in it was redacted and then cut
/// on the computer that sent it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadsPage {
    /// The threads, most recently active first.
    pub threads: Vec<RemoteThread>,
    /// The first projects registered there.
    #[serde(default)]
    pub projects: Vec<RemoteProject>,
    /// More threads match after these.
    #[serde(default)]
    pub more: bool,
}

/// One thread in a [`RemoteThreadsPage`]. States and harnesses are plain
/// text, so one a newer computer added does not make the page unreadable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThread {
    /// Its id on its own computer.
    pub thread_id: ThreadId,
    /// Its title.
    pub title: String,
    /// What its agent does now (`running_tool`).
    pub state: String,
    /// Its section in the thread list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// When this thread was archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<DateTime<Utc>>,
    /// Whether it is working.
    pub working: bool,
    /// Whether it waits for the person.
    pub needs_attention: bool,
    /// Its harness (`claude_code`).
    pub harness: String,
    /// Its model.
    pub model: String,
    /// The folder it runs in, there.
    pub workspace_path: String,
    /// Its git branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Its linked pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<RemotePullRequest>,
    /// When it was last active.
    pub last_activity: DateTime<Utc>,
    /// Messages waiting for its next turn.
    #[serde(default)]
    pub queued_messages: u32,
}

/// The pull request linked to a [`RemoteThread`], as last read there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePullRequest {
    /// Its repository (`owner/name`).
    pub repo: String,
    /// Its number.
    pub number: u32,
    /// Open, draft, merged or closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Its aggregate check state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<String>,
}

/// A project registered on the answering computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProject {
    /// Its id there, which a query's `project` may name.
    pub project_id: String,
    /// Its name.
    pub name: String,
    /// Its folder there.
    pub path: String,
}

/// The answer to `machine_load`: what the computer is and how much room it
/// has. Totals only, with no process, agent, thread, folder or account.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteMachineLoad {
    /// Its system (`linux`).
    #[serde(default)]
    pub platform: String,
    /// Its processor architecture (`aarch64`).
    #[serde(default)]
    pub arch: String,
    /// Threads whose turn runs there now.
    #[serde(default)]
    pub running_threads: u32,
    /// Its last sample; absent when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<rein_protocol::MachineCapacity>,
}

/// A refusal, kept apart by kind so the parent can say why.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireError {
    /// `invalid`, `not_found`, `conflict`, `unsupported` or `internal`.
    pub kind: String,
    /// What went wrong.
    pub message: String,
}

impl From<&SubagentError> for WireError {
    fn from(error: &SubagentError) -> Self {
        let kind = match error {
            SubagentError::Invalid(_) => "invalid",
            SubagentError::NotFound(_) => "not_found",
            SubagentError::Conflict(_) | SubagentError::AtLimit { .. } => "conflict",
            SubagentError::Unsupported(_) => "unsupported",
            SubagentError::Internal(_) => "internal",
        };
        Self {
            kind: kind.into(),
            message: error.to_string(),
        }
    }
}

impl WireError {
    /// The refusal as this daemon's error, naming the computer that refused.
    pub fn into_error(self, computer: &str) -> SubagentError {
        let message = format!("{computer}: {}", self.message);
        match self.kind.as_str() {
            "invalid" => SubagentError::Invalid(message),
            "not_found" => SubagentError::NotFound(message),
            "conflict" => SubagentError::Conflict(message),
            "unsupported" => SubagentError::Unsupported(message),
            _ => SubagentError::Internal(message),
        }
    }
}

/// One incoming message.
#[derive(Debug)]
pub enum Incoming {
    /// A request the other side wants answered.
    Request {
        /// Its id.
        id: u64,
        /// Its method.
        method: String,
        /// Its parameters.
        params: Value,
    },
    /// An answer to one of this side's requests.
    Response {
        /// The request's id.
        id: u64,
        /// The result, or the refusal.
        outcome: Result<Value, WireError>,
    },
    /// A push the other side sent unasked.
    Notification {
        /// Its method.
        method: String,
        /// Its parameters.
        params: Value,
    },
}

/// Reads one frame; anything malformed is `None`.
pub fn parse(text: &str) -> Option<Incoming> {
    let value: Value = serde_json::from_str(text).ok()?;
    let method = value.get("method").and_then(Value::as_str);
    let id = value.get("id").and_then(Value::as_u64);
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(method)) => Some(Incoming::Request {
            id,
            method: method.to_owned(),
            params,
        }),
        (None, Some(method)) => Some(Incoming::Notification {
            method: method.to_owned(),
            params,
        }),
        (Some(id), None) => {
            let outcome = match value.get("error") {
                Some(error) => Err(serde_json::from_value(error.clone()).ok()?),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            Some(Incoming::Response { id, outcome })
        }
        (None, None) => None,
    }
}

/// A request frame.
pub fn request(id: u64, method: &str, params: Value) -> String {
    json!({ "id": id, "method": method, "params": params }).to_string()
}

/// A notification frame.
pub fn notification(method: &str, params: Value) -> String {
    json!({ "method": method, "params": params }).to_string()
}

/// An answer frame.
pub fn response(id: u64, outcome: Result<Value, WireError>) -> String {
    match outcome {
        Ok(result) => json!({ "id": id, "result": result }).to_string(),
        Err(error) => json!({ "id": id, "error": error }).to_string(),
    }
}

/// The handshake frame.
pub fn handshake() -> String {
    json!({ HANDSHAKE_KEY: HANDSHAKE }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_by_shape() {
        let Some(Incoming::Request { id, method, params }) =
            parse(&request(7, "get", json!({"subagent_id": "sa_1"})))
        else {
            panic!("a request");
        };
        assert_eq!((id, method.as_str()), (7, "get"));
        assert_eq!(params["subagent_id"], "sa_1");

        let Some(Incoming::Response { id, outcome }) = parse(&response(
            7,
            Err(WireError {
                kind: "not_found".into(),
                message: "gone".into(),
            }),
        )) else {
            panic!("a response");
        };
        assert_eq!(id, 7);
        let error = outcome.expect_err("a refusal");
        assert!(matches!(
            error.into_error("Studio"),
            SubagentError::NotFound(message) if message == "Studio: gone"
        ));

        let Some(Incoming::Notification { method, .. }) =
            parse(&notification("updated", json!({})))
        else {
            panic!("a notification");
        };
        assert_eq!(method, "updated");
        assert!(parse("not json").is_none());
        assert!(parse("{}").is_none());
    }
}
