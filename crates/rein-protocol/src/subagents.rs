//! Cross-harness subagents (ADR-038, ADR-039).
//!
//! A subagent is an ordinary rein thread whose `parent_thread_id` points at the
//! thread that delegated the work. That is the whole trick: the child gets the
//! same lifecycle, journal, approval and usage machinery as a top-level thread,
//! and the UI can open it like any other conversation. These types add the
//! delegation view on top: who spawned it, what context it received, its
//! budget, and the handoff result.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{AgentState, HarnessKind, RuntimeMode, Usage};
use crate::ids::{HostId, SubagentId, ThreadId};

/// Lifecycle state of one subagent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SubagentState {
    /// The child thread row exists but its harness session has not started.
    Starting,
    /// The child is working on its task.
    Running,
    /// The child is blocked on an approval the parent inbox is showing.
    AwaitingApproval,
    /// The child hit a usage limit and is waiting for its auto-resume.
    ///
    /// The child thread keeps the daemon's normal auto-resume schedule, so the
    /// parent card shows a countdown instead of a stalled child.
    Scheduled,
    /// The child finished and its result is available.
    Completed,
    /// The child failed before producing a result.
    Failed,
    /// The user or the parent cancelled the child.
    Cancelled,
    /// A turn, wall-time or token budget was exhausted.
    BudgetExceeded,
}

impl SubagentState {
    /// Whether no further work will happen for this subagent.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::BudgetExceeded
        )
    }
}

/// Whether a child shares the parent's workspace or gets its own worktree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SubagentIsolation {
    /// Run in the parent's workspace. Edits are visible to both immediately.
    #[default]
    Shared,
    /// Run in a detached git worktree under the daemon data directory.
    Worktree,
}

/// How the parent handed context to the child.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SubagentContextKind {
    /// Only the task text.
    None,
    /// The task plus a caller-authored summary of the parent conversation.
    Summary,
    /// The task plus the contents of selected workspace files.
    Files,
}

/// The context block delivered with a subagent's first prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SubagentContext {
    /// Only the task text is delivered.
    #[default]
    None,
    /// A summary written by the caller is delivered with the task.
    Summary {
        /// Caller-authored summary of the parent conversation.
        summary: String,
    },
    /// Selected workspace-relative files are delivered with the task.
    Files {
        /// Workspace-relative paths whose contents are included.
        paths: Vec<String>,
        /// Optional summary appended after the files.
        #[serde(default)]
        summary: Option<String>,
    },
}

impl SubagentContext {
    /// The discriminant, for compact views and UI labels.
    pub fn kind(&self) -> SubagentContextKind {
        match self {
            Self::None => SubagentContextKind::None,
            Self::Summary { .. } => SubagentContextKind::Summary,
            Self::Files { .. } => SubagentContextKind::Files,
        }
    }

    /// Paths the child received, empty for `None` and `Summary`.
    pub fn paths(&self) -> &[String] {
        match self {
            Self::Files { paths, .. } => paths,
            _ => &[],
        }
    }
}

/// Limits the daemon enforces on one subagent.
///
/// `None` means "use the daemon default", not "unlimited": an unbounded child
/// is exactly how a delegation loop burns a month of tokens overnight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentBudget {
    /// Maximum harness turns the child may start.
    #[ts(type = "number | null")]
    pub max_turns: Option<u32>,
    /// Maximum wall-clock time in seconds.
    #[ts(type = "number | null")]
    pub max_wall_time_secs: Option<u64>,
    /// Maximum cumulative tokens (input plus output).
    #[ts(type = "number | null")]
    pub max_tokens: Option<u64>,
}

/// How the caller shaped a child beyond its task and target: what it is
/// called, how much it may do, and which configured agent runs it.
///
/// Everything is optional, and an empty value is what a caller that knows
/// none of it sends: the child then takes its parent's mode, as before.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentLaunch {
    /// The child thread's title, one line. Absent: the task's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    /// What the child is for ("security reviewer"), one line. The child is
    /// told it with its first prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub role: Option<String>,
    /// The most the child may do, never more than its parent's turn: a wider
    /// mode is refused. It holds for follow-ups too. Absent: the parent's
    /// mode. Never `plan`, which `plan` asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub mode: Option<RuntimeMode>,
    /// Run the child in its harness's plan mode: it reads and plans, and
    /// changes nothing. Refused where the harness has none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub plan: bool,
    /// The configured ACP agent that runs the child, by its instance id on
    /// the child's computer. Only for [`HarnessKind::Acp`], which it implies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_id: Option<String>,
    /// The caller's own id for this request. The same id again from the same
    /// parent answers with the child it already started; with other fields
    /// it is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_id: Option<String>,
}

impl SubagentLaunch {
    /// Whether the caller asked for nothing here.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Live counters rendered beside the child's budget bar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentProgress {
    /// Harness turns started.
    #[ts(type = "number")]
    pub turns_started: u32,
    /// Harness turns completed.
    #[ts(type = "number")]
    pub turns_completed: u32,
    /// Cumulative tokens reported by the harness.
    #[ts(type = "number")]
    pub tokens: u64,
    /// Wall-clock milliseconds since the child row was created.
    #[ts(type = "number")]
    pub elapsed_ms: u64,
    /// One-line description of what the child is doing, when known.
    pub current: Option<String>,
}

/// One file the child changed, summarised from the worktree status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentFileChange {
    /// Workspace-relative path.
    pub path: String,
    /// Porcelain status (`M`, `A`, `D`, `??`, ...).
    pub status: String,
}

/// What a finished child hands back to its parent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentResult {
    /// Final assistant text from the child's last turn.
    pub text: String,
    /// Usage the child consumed.
    pub usage: Usage,
    /// Files the child changed, when its workspace was a worktree.
    pub files_changed: Vec<SubagentFileChange>,
    /// Redacted failure message, when the child failed or exceeded a budget.
    pub error: Option<String>,
    /// Where its work was when its thread moved to this computer (ADR-279).
    /// Only a record that came with a moved thread has one: that child ran
    /// before the move and can only be read here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub landing: Option<SubagentLanding>,
}

/// Where a child's work was when its thread moved to another computer
/// (ADR-279). The branch itself is the view's `branch`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentLanding {
    /// Where the work is.
    pub state: SubagentLandingState,
    /// The branch's last commit, when it was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub commit: Option<String>,
    /// The remote branch that holds the commit (`origin/feature`), for
    /// [`SubagentLandingState::Pushed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remote_ref: Option<String>,
    /// The name of the computer the child worked on.
    #[serde(default)]
    pub computer: String,
}

/// Where the work of a child that came with a moved thread is (ADR-279).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SubagentLandingState {
    /// In the thread's own checkout, so it moved with the thread.
    InThread,
    /// Not in the thread's branch, but on a remote branch.
    Pushed,
    /// Only on its branch on the computer it ran on. It did not move.
    LeftBehind,
    /// Its branch no longer existed.
    Missing,
    /// Not known: git could not say, the child ran on a third computer, or
    /// a newer rein gave a state this one does not know.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Which credential a child used, for the detail panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentCredential {
    /// Human label ("Claude subscription", "CLIProxyAPI: work").
    pub label: String,
    /// Whether the child shares the parent session's credential.
    pub shared_with_parent: bool,
}

/// One subagent as the UI and the parent agent see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentView {
    /// Stable subagent id (`sa_...`).
    pub subagent_id: SubagentId,
    /// Thread that delegated the work.
    pub parent_thread_id: ThreadId,
    /// The child thread, once its row exists.
    pub child_thread_id: Option<ThreadId>,
    /// The task text the caller supplied.
    pub task: String,
    /// Harness driving the child.
    pub harness: HarnessKind,
    /// Host running the child.
    pub host: HostId,
    /// Model slug.
    pub model: String,
    /// Shared workspace or isolated worktree.
    pub isolation: SubagentIsolation,
    /// Absolute path the child runs in.
    pub workspace_path: String,
    /// Worktree branch, when isolated.
    pub branch: Option<String>,
    /// Nesting depth, 1 for a child of a top-level thread.
    #[ts(type = "number")]
    pub depth: u32,
    /// Current state.
    pub state: SubagentState,
    /// Orb/glyph state mirrored from the child thread.
    pub agent_state: AgentState,
    /// Live counters.
    pub progress: SubagentProgress,
    /// Limits in force.
    pub budget: SubagentBudget,
    /// Context the caller handed over.
    pub context: SubagentContext,
    /// Credential provenance.
    pub credential: SubagentCredential,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// When the child harness session started, if it did.
    pub started_at: Option<DateTime<Utc>>,
    /// When the child reached a terminal state.
    pub finished_at: Option<DateTime<Utc>>,
    /// Result, once the child finished.
    pub result: Option<SubagentResult>,
    /// The other computer the child runs on, when it is not this daemon's
    /// (ADR-157). Absent for a child on the parent's own computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remote: Option<SubagentRemote>,
    /// What a child on this computer runs itself (ADR-157): its harness's
    /// own subagents and the rein subagents it started, so the parent's tab
    /// nests them under it. Absent when it runs none, and on a view that
    /// only carries the child's own change (a client keeps what it had). A
    /// child on another computer reports these in `remote`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub nested: Option<SubagentNested>,
    /// What the caller chose for the child: title, role, limits and agent.
    /// Absent on a record from before rein took any of it.
    #[serde(default, skip_serializing_if = "SubagentLaunch::is_empty")]
    #[ts(optional, as = "Option<SubagentLaunch>")]
    pub launch: SubagentLaunch,
}

/// The subagents a child on this computer runs itself (ADR-157).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentNested {
    /// Its harness's own subagents, the newest record of each.
    #[serde(default)]
    pub native_subagents: Vec<NativeSubagent>,
    /// The rein subagents it started, newest first.
    #[serde(default)]
    pub subagents: Vec<SubagentView>,
}

/// The computer a subagent runs on when it is not its parent's (ADR-157).
///
/// The parent's daemon keeps the record and follows the child over the
/// peer link; the child thread itself lives on that computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentRemote {
    /// The rein-connect machine id of that computer, when it has one.
    #[serde(default)]
    pub machine_id: Option<String>,
    /// That computer's name.
    pub machine_name: String,
    /// Whether the parent's daemon can reach it now. While it cannot, the
    /// view keeps the last state that computer reported.
    pub reachable: bool,
    /// When the parent's daemon last heard from it about this subagent.
    #[serde(default)]
    pub last_seen: Option<DateTime<Utc>>,
    /// The child's own harness subagents on that computer, as it last
    /// reported them, so the parent's tab nests them under the child.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<NativeSubagent>>")]
    pub native_subagents: Vec<NativeSubagent>,
    /// The rein subagents the child started itself, as that computer last
    /// reported them. Stopping one, or answering its approvals, goes through
    /// the child's record (`StopNestedSubagent`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<SubagentView>>")]
    pub subagents: Vec<SubagentView>,
}

impl SubagentView {
    /// Whether no further work will happen for this subagent.
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }
}

/// Where a harness's own subagent is in its life (ADR-155).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NativeSubagentStatus {
    /// The subagent is working.
    Running,
    /// The subagent is blocked on a permission the parent thread's approval
    /// card is showing.
    AwaitingApproval,
    /// The subagent finished and reported back.
    Completed,
    /// The subagent ended with an error.
    Failed,
    /// The subagent was stopped before it finished.
    Stopped,
}

impl NativeSubagentStatus {
    /// Whether no further work will happen for this subagent.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }
}

/// A subagent the harness ran by itself (Claude Code's `Agent` tool), as the
/// harness's own stream reported it (ADR-155).
///
/// rein does not start or own these: they live inside the parent thread's
/// harness session. Each change is journaled on the parent thread, so the
/// Subagents tab lists past ones after a reload or a daemon restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct NativeSubagent {
    /// The harness's id for the subagent (Claude's agent/task id).
    pub task_id: String,
    /// The tool call that launched it, when the harness named one.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// The harness's short description of the task.
    pub title: String,
    /// The task prompt the subagent received, shortened.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The harness's agent type (`general-purpose`, `Explore`, ...).
    #[serde(default)]
    pub agent_type: Option<String>,
    /// The model it runs on, once known.
    #[serde(default)]
    pub model: Option<String>,
    /// Current status.
    pub status: NativeSubagentStatus,
    /// Whether it runs in the background (the parent's turn does not wait).
    #[serde(default)]
    pub background: bool,
    /// Nesting depth: 1 for a subagent of the thread's own agent.
    pub depth: u32,
    /// The subagent that launched this one, when it is nested.
    #[serde(default)]
    pub parent_task_id: Option<String>,
    /// When it started.
    pub started_at: DateTime<Utc>,
    /// When it reached a terminal status.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    /// What it is doing now, as the harness last said.
    #[serde(default)]
    pub activity: Option<String>,
    /// Tool calls it made so far.
    #[serde(default)]
    pub tool_uses: u32,
    /// Tokens it used so far.
    #[serde(default)]
    #[ts(type = "number")]
    pub tokens: u64,
    /// Its final report, shortened, once it finished.
    #[serde(default)]
    pub summary: Option<String>,
    /// The harness that runs it (ADR-156). A thread can change harness, so
    /// each subagent names its own; older records leave it out.
    #[serde(default)]
    #[ts(optional, as = "Option<HarnessKind>")]
    pub harness: Option<HarnessKind>,
    /// The harness session it ran in, which is where its transcript lives
    /// (ADR-156): Claude's session id, or the parent's Codex thread id.
    #[serde(default)]
    #[ts(optional, as = "Option<String>")]
    pub session_id: Option<String>,
}

/// One entry of a harness's own subagent's transcript (ADR-156): a message
/// or a tool call, as a thread shows them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct NativeTranscriptEntry {
    /// The message or tool call.
    pub item: crate::Item,
    /// When the harness wrote it, when it said.
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
    /// Left out because it may hold a secret this computer no longer masks
    /// (ADR-157). `item` is then an empty message under the entry's id: a
    /// client shows that the entry is hidden and why.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub withheld: bool,
}

/// What a harness's own subagent did, read from the harness's own record of
/// it (ADR-156).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct NativeSubagentTranscript {
    /// The subagent.
    pub task_id: String,
    /// Its messages and tool calls, oldest first.
    pub entries: Vec<NativeTranscriptEntry>,
    /// Whether the harness's record of it was found. `false` means it was
    /// never written (yet) or has been cleaned up by the harness.
    pub found: bool,
    /// Whether older entries were left out to keep the answer small.
    #[serde(default)]
    pub truncated: bool,
    /// Where this read stopped. Passed back as `after`, the next read
    /// carries only what changed since.
    #[serde(default)]
    #[ts(type = "number")]
    pub cursor: u64,
    /// Whether `entries` are only those changed after the request's `after`
    /// (merge them by item id into what was read before) rather than all.
    #[serde(default)]
    pub partial: bool,
}

/// A request to spawn a child thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SpawnSubagentRequest {
    /// Thread that delegates the work and receives the approvals.
    pub parent_thread: ThreadId,
    /// Task the child must perform.
    pub task: String,
    /// Harness to run; defaults to the parent's harness.
    #[serde(default)]
    pub harness: Option<HarnessKind>,
    /// Computer to run on: this daemon's host (the default), or another
    /// computer on the same account by its host id, machine id or name
    /// (ADR-157).
    #[serde(default)]
    pub host: Option<HostId>,
    /// On another computer, the folder the child runs in there: a project's
    /// path, name or id on that computer, or [`NEW_FOLDER_WORKSPACE`] for a
    /// new folder there. Without it the child runs in that computer's
    /// checkout of the parent's repository, else in a new folder there.
    /// Refused for a child on the parent's own computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workspace: Option<String>,
    /// Model slug. Absent or blank uses the parent's model on the parent's
    /// harness, and the harness's own default on another harness; `default` is
    /// the harness's own default, as for a thread.
    ///
    /// On another computer (`host`), absent, blank and `default` all mean
    /// that computer's own default model for the harness, never the
    /// parent's, even on the parent's harness: the two computers' model
    /// lists need not match. The effort and fast tier are then not inherited
    /// either (see below).
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort, one of the model's levels. Absent: the parent's on
    /// the parent's harness, else the harness's own default. On another
    /// computer with no model named (absent, blank or `default`), absent
    /// means that computer's default for the harness, not the parent's. A
    /// level given here is always used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
    /// The harness's fast tier. Absent: the parent's on the parent's harness,
    /// else off. On another computer with no model named (absent, blank or
    /// `default`), absent means off, not the parent's. A value given here is
    /// always used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fast: Option<bool>,
    /// Shared workspace or isolated worktree.
    #[serde(default)]
    pub isolation: SubagentIsolation,
    /// Context handed to the child.
    #[serde(default)]
    pub context: SubagentContext,
    /// Per-subagent limits; omitted fields use daemon defaults.
    #[serde(default)]
    pub budget: SubagentBudget,
    /// Title, role, permission limit, plan mode, configured agent and
    /// request id.
    #[serde(default, skip_serializing_if = "SubagentLaunch::is_empty")]
    #[ts(optional, as = "Option<SubagentLaunch>")]
    pub launch: SubagentLaunch,
}

/// One subagent operation (ADR-038).
///
/// Every operation rides this envelope so the delegation surface can grow
/// without adding a top-level [`crate::ClientRequest`] discriminant each time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubagentRequest {
    /// List the children of one parent thread.
    ListSubagents {
        /// Parent to list; `None` lists the whole daemon.
        #[serde(default)]
        parent_thread: Option<ThreadId>,
        /// Include children that already reached a terminal state.
        #[serde(default)]
        include_finished: bool,
    },
    /// Fetch one subagent.
    GetSubagent {
        /// Subagent to fetch.
        subagent_id: SubagentId,
    },
    /// Cancel one subagent and clean up its worktree.
    CancelSubagent {
        /// Subagent to cancel.
        subagent_id: SubagentId,
    },
    /// Spawn a child thread (the UI Delegate button and the MCP tool).
    SpawnSubagent {
        /// Fields of the new child.
        request: Box<SpawnSubagentRequest>,
    },
    /// Stop a subagent the thread's harness runs by itself (ADR-155).
    StopNativeSubagent {
        /// Thread whose harness session runs it.
        thread_id: ThreadId,
        /// The harness's id for the subagent.
        task_id: String,
    },
    /// Stop a subagent nested in one of the parent's subagents: the child's
    /// own harness subagent (by its task id) or a rein subagent the child
    /// started (by its subagent id). For a child on another computer the
    /// request travels there, and that computer decides (ADR-157).
    StopNestedSubagent {
        /// The parent's subagent the nested one runs in.
        subagent_id: SubagentId,
        /// The nested subagent: a harness task id or a rein subagent id.
        nested_id: String,
    },
    /// Hand a finished subagent a follow-up message (T3 Code's follow-up):
    /// its thread continues with a new turn and the record follows it again,
    /// with a fresh budget, here or on the child's computer.
    FollowUpSubagent {
        /// The finished subagent.
        subagent_id: SubagentId,
        /// The message the child receives.
        message: String,
    },
    /// Read what one of the harness's own subagents did (ADR-156), from the
    /// harness's own record of it on the thread's computer.
    ///
    /// Only a subagent the thread's journal records is read, and where to
    /// look (harness, session, start) comes from that record.
    GetNativeSubagentTranscript {
        /// Thread whose harness ran it.
        thread_id: ThreadId,
        /// The harness's id for the subagent.
        task_id: String,
        /// The `cursor` of the last answer: only what changed since is sent.
        #[serde(default)]
        #[ts(optional, as = "Option<u32>")]
        after: Option<u64>,
    },
}

/// The `workspace` that asks another computer for a new folder in its chats
/// folder rather than one of its projects (ADR-157). A project's name or
/// path never starts with `:`.
pub const NEW_FOLDER_WORKSPACE: &str = ":new";

/// Default turn cap when the caller does not set one.
pub const DEFAULT_MAX_TURNS: u32 = 20;
/// Default wall-clock cap (15 minutes).
pub const DEFAULT_MAX_WALL_TIME_SECS: u64 = 900;
/// Default token cap (50k tokens).
pub const DEFAULT_MAX_TOKENS: u64 = 50_000;
/// Default nesting depth (a top-level thread may spawn children and
/// grandchildren, but not great-grandchildren).
pub const DEFAULT_MAX_DEPTH: u32 = 2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_kinds_round_trip_with_a_stable_tag() {
        let context = SubagentContext::Files {
            paths: vec!["src/lib.rs".into()],
            summary: Some("look here".into()),
        };
        let value = serde_json::to_value(&context).unwrap();
        assert_eq!(value["kind"], "files");
        assert_eq!(value["paths"][0], "src/lib.rs");
        assert_eq!(context.kind(), SubagentContextKind::Files);
        assert_eq!(context.paths(), ["src/lib.rs".to_owned()]);
    }

    #[test]
    fn a_request_without_launch_fields_reads_and_writes_as_before() {
        let old = serde_json::json!({"parent_thread": "th_1", "task": "x"});
        let request: SpawnSubagentRequest = serde_json::from_value(old).unwrap();
        assert!(request.launch.is_empty());
        let written = serde_json::to_value(&request).unwrap();
        assert!(written.get("launch").is_none(), "{written}");

        let request: SpawnSubagentRequest = serde_json::from_value(serde_json::json!({
            "parent_thread": "th_1",
            "task": "x",
            "launch": {"mode": "approval_required", "plan": true, "agent_id": "deepseek"}
        }))
        .unwrap();
        assert_eq!(request.launch.mode, Some(RuntimeMode::ApprovalRequired));
        assert!(request.launch.plan);
        let written = serde_json::to_value(&request).unwrap();
        assert_eq!(
            written["launch"],
            serde_json::json!({
                "mode": "approval_required", "plan": true, "agent_id": "deepseek"
            })
        );
    }

    #[test]
    fn terminal_states_are_explicit() {
        assert!(SubagentState::Completed.is_terminal());
        assert!(SubagentState::BudgetExceeded.is_terminal());
        assert!(!SubagentState::Running.is_terminal());
        assert!(!SubagentState::AwaitingApproval.is_terminal());
        assert!(!SubagentState::Scheduled.is_terminal());
    }
}
