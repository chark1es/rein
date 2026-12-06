//! Cross-harness memory (ADR-084 to ADR-087).
//!
//! rein remembers, not the agent: the daemon keeps short notes about the
//! person, their projects and what worked, and hands the relevant ones to
//! whichever harness runs the next turn. These types are the wire view of
//! that store. The daemon decides every scope; a client or an agent never
//! names another thread's or project's scope id to read it.
//!
//! Memory ships behind Settings → Labs → Memory, off by default. While it is
//! off every request except the settings, stats, export and delete-all
//! requests is refused with [`crate::ProtoErrorCode::Unsupported`].

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::common::HarnessKind;
use crate::ids::{ThreadId, TurnId};

/// Longest title a memory may have, in characters.
pub const MEMORY_TITLE_MAX_CHARS: usize = 120;
/// Longest body a memory may have, in bytes.
pub const MEMORY_BODY_MAX_BYTES: usize = 4096;
/// Most tags one memory may carry.
pub const MEMORY_MAX_TAGS: usize = 12;
/// Longest tag, in characters.
pub const MEMORY_TAG_MAX_CHARS: usize = 40;
/// Most memories one list or search page returns.
pub const MEMORY_PAGE_MAX: u32 = 100;

/// A memory id (`mem_<uuid7>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct MemoryId(pub String);

impl MemoryId {
    /// Wraps an existing id.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// A new time-sortable id.
    pub fn generate() -> Self {
        Self(format!("mem_{}", uuid::Uuid::now_v7()))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MemoryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What kind of knowledge a memory holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCategory {
    /// About the person: preferences, habits, how they like to work. Personal
    /// (global) or machine scope only.
    Personal,
    /// About one project: conventions, architecture, commands. Project scope.
    Project,
    /// What was tried and how it went. Project, personal or machine scope.
    Experiential,
    /// Scratch notes for one thread. Thread scope only; expires after the
    /// thread settles.
    Working,
}

impl MemoryCategory {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Project => "project",
            Self::Experiential => "experiential",
            Self::Working => "working",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "personal" => Self::Personal,
            "project" => Self::Project,
            "experiential" => Self::Experiential,
            "working" => Self::Working,
            _ => return None,
        })
    }

    /// Whether this category may live in `scope`.
    pub fn allows(self, scope: MemoryScopeKind) -> bool {
        use MemoryScopeKind::{Global, Machine, Project, Thread};
        match self {
            Self::Personal => matches!(scope, Global | Machine),
            Self::Project => matches!(scope, Project),
            Self::Experiential => matches!(scope, Project | Global | Machine),
            Self::Working => matches!(scope, Thread),
        }
    }
}

/// Where a memory is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScopeKind {
    /// Every thread on this daemon (the person's own notes).
    Global,
    /// Threads in one repository, on every worktree and clone of it.
    Project,
    /// One thread (and its subagents, read-only).
    Thread,
    /// Threads on one machine.
    Machine,
}

impl MemoryScopeKind {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Thread => "thread",
            Self::Machine => "machine",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "global" => Self::Global,
            "project" => Self::Project,
            "thread" => Self::Thread,
            "machine" => Self::Machine,
            _ => return None,
        })
    }
}

/// A scope as the daemon resolved it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct MemoryScope {
    /// The kind of scope.
    pub kind: MemoryScopeKind,
    /// `global`, a project key (`git:<sha>` or `path:<hash>`), a thread id or
    /// a host id.
    pub id: String,
    /// A name for the scope the UI can show: the project folder, the thread
    /// title or the machine name. Empty when the daemon knows none.
    #[serde(default)]
    #[ts(optional, as = "Option<String>")]
    pub label: String,
}

/// Who wrote a memory, which decides who may change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOrigin {
    /// Written by the person in rein.
    UserAuthored,
    /// The person asked an agent to remember it.
    UserRequested,
    /// Inferred from a conversation.
    Inferred,
    /// Proposed by an agent through a memory tool.
    AgentProposed,
    /// Merged from several memories.
    Consolidated,
}

impl MemoryOrigin {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserAuthored => "user_authored",
            Self::UserRequested => "user_requested",
            Self::Inferred => "inferred",
            Self::AgentProposed => "agent_proposed",
            Self::Consolidated => "consolidated",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user_authored" => Self::UserAuthored,
            "user_requested" => Self::UserRequested,
            "inferred" => Self::Inferred,
            "agent_proposed" => Self::AgentProposed,
            "consolidated" => Self::Consolidated,
            _ => return None,
        })
    }

    /// Whether the person stands behind this memory, so an agent may not
    /// change or remove it.
    pub fn is_from_person(self) -> bool {
        matches!(self, Self::UserAuthored | Self::UserRequested)
    }
}

/// Where a memory is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    /// Used for retrieval.
    Active,
    /// Waiting for the person to accept or reject it; never retrieved.
    Suggested,
    /// Kept but not retrieved.
    Archived,
    /// Replaced by a newer memory.
    Superseded,
}

impl MemoryStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suggested => "suggested",
            Self::Archived => "archived",
            Self::Superseded => "superseded",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "active" => Self::Active,
            "suggested" => Self::Suggested,
            "archived" => Self::Archived,
            "superseded" => Self::Superseded,
            _ => return None,
        })
    }
}

/// How far a memory can be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryVerification {
    /// The person said it.
    UserStated,
    /// Checked against the workspace or confirmed.
    Verified,
    /// Not checked.
    Unverified,
    /// Something contradicted it; it needs the person's review.
    Disputed,
}

impl MemoryVerification {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserStated => "user_stated",
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::Disputed => "disputed",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user_stated" => Self::UserStated,
            "verified" => Self::Verified,
            "unverified" => Self::Unverified,
            "disputed" => Self::Disputed,
            _ => return None,
        })
    }
}

/// What a suggestion asks the person to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryProposal {
    /// Save this memory (an agent wrote it to personal scope, or an outside
    /// agent wrote it).
    Create,
    /// Change `target`'s fields named here. An agent may not edit a memory
    /// the person wrote or pinned, so it proposes instead. The suggestion's
    /// own title and body show the result; accepting applies only the
    /// fields set here, and only while `target` is still at
    /// `target_revision` (otherwise the person is told it changed).
    Update {
        /// The memory the change is for.
        target: MemoryId,
        /// Why the agent wants the change.
        reason: String,
        /// The revision of `target` the agent read.
        #[serde(default)]
        target_revision: u32,
        /// The new title, when the agent changed it.
        #[serde(default)]
        #[ts(optional = nullable)]
        title: Option<String>,
        /// The new body, when the agent changed it.
        #[serde(default)]
        #[ts(optional = nullable)]
        body: Option<String>,
    },
    /// Delete `target`, only while it is still at `target_revision`
    /// (otherwise the person is told it changed).
    Forget {
        /// The memory the agent wants removed.
        target: MemoryId,
        /// Why.
        reason: String,
        /// The revision of `target` the agent read.
        #[serde(default)]
        target_revision: u32,
    },
}

/// One memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct Memory {
    /// Stable id.
    pub id: MemoryId,
    /// What kind of knowledge it is.
    pub category: MemoryCategory,
    /// Where it is visible.
    pub scope: MemoryScope,
    /// One-line title, at most 120 characters.
    pub title: String,
    /// Markdown body, at most 4 KiB.
    pub body: String,
    /// Category-specific structure, such as an experiential note's
    /// `{problem, outcome, approach, why}`.
    #[ts(type = "Record<string, unknown> | null")]
    pub details: Option<serde_json::Value>,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Who wrote it.
    pub origin: MemoryOrigin,
    /// Where it is in its life.
    pub status: MemoryStatus,
    /// How far it can be trusted.
    pub verification: MemoryVerification,
    /// 1 to 5; 3 is ordinary.
    pub importance: u8,
    /// The person's boost, 0 to 10.
    pub priority: u8,
    /// Always offered to every turn that can see it.
    pub pinned: bool,
    /// Never leaves this machine (sync, Phase 5).
    pub local_only: bool,
    /// When it stops being used, if ever.
    pub expires_at: Option<DateTime<Utc>>,
    /// The memory that replaced this one.
    pub superseded_by: Option<MemoryId>,
    /// For a suggestion: what accepting it does.
    pub proposal: Option<MemoryProposal>,
    /// The harness whose agent wrote it, when an agent did.
    pub source_harness: Option<HarnessKind>,
    /// The thread it came from.
    pub source_thread_id: Option<ThreadId>,
    /// The title of that thread, when the daemon still has it.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub source_thread_title: Option<String>,
    /// The turn it came from.
    pub source_turn_id: Option<TurnId>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// When a turn or a tool last read it.
    pub last_accessed_at: Option<DateTime<Utc>>,
    /// How many times it was handed to a turn. Never raises its rank.
    pub injected_count: u32,
    /// Agents found it useful.
    pub useful_count: u32,
    /// Agents found it not useful, wrong or outdated.
    pub not_useful_count: u32,
    /// Counts every change, from 1.
    pub revision: u32,
}

/// Which memories a list or search returns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryFilter {
    /// Only these scope kinds; all when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryScopeKind>>")]
    pub scopes: Vec<MemoryScopeKind>,
    /// Only this project key.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub project_key: Option<String>,
    /// Only these categories; all when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryCategory>>")]
    pub categories: Vec<MemoryCategory>,
    /// Only these statuses; active when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryStatus>>")]
    pub statuses: Vec<MemoryStatus>,
    /// Only memories that need the person's review (disputed).
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub needs_review: bool,
    /// Only memories written by this thread.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub source_thread_id: Option<ThreadId>,
}

/// One page of memories.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryPage {
    /// Pinned first, then by rank (search) or by last change (list).
    pub memories: Vec<Memory>,
    /// Pass back to read the next page; absent on the last one.
    pub next_cursor: Option<String>,
    /// Suggestions waiting for the person, across every scope.
    pub suggested_count: u32,
    /// Memories that need review, across every scope.
    pub needs_review_count: u32,
}

/// A new memory the person writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryDraft {
    /// One-line title.
    pub title: String,
    /// Markdown body.
    pub body: String,
    /// What kind of knowledge it is.
    pub category: MemoryCategory,
    /// Where it is visible. `id` is ignored for `global`; for `project` it is
    /// a project key from `MemorySettingsView::projects`; for `machine` it
    /// must be this daemon's host. A thread scope names the thread.
    pub scope: MemoryScopeInput,
    /// Free-form tags.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub tags: Vec<String>,
    /// Always offered to every turn that can see it.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub pinned: bool,
    /// 1 to 5; 3 when absent.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub importance: Option<u8>,
}

/// A scope a client names when writing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryScopeInput {
    /// The person's own notes, seen by every thread.
    Global,
    /// One repository, by its project key.
    Project {
        /// `git:<sha>` or `path:<hash>`.
        key: String,
    },
    /// One project registered in the sidebar, resolved by the daemon.
    RegisteredProject {
        /// `prj_…` from `ListProjects`.
        project_id: String,
    },
    /// One thread.
    Thread {
        /// The thread.
        thread_id: ThreadId,
    },
    /// This daemon's machine.
    Machine,
}

/// A change to one memory. Absent fields are kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryPatch {
    /// New title.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub title: Option<String>,
    /// New body.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub body: Option<String>,
    /// New category; must suit the memory's scope.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub category: Option<MemoryCategory>,
    /// New tags.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub tags: Option<Vec<String>>,
    /// New importance, 1 to 5.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub importance: Option<u8>,
    /// New priority, 0 to 10.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub priority: Option<u8>,
    /// Mark it verified (or back to unverified).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub verification: Option<MemoryVerification>,
}

/// The person's answer to a suggestion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum MemoryReviewDecision {
    /// Do what the suggestion proposes.
    Accept,
    /// Drop it. The same text is not proposed again in that scope.
    Reject,
    /// Change it, then accept it.
    Edit {
        /// The changes to make first.
        patch: MemoryPatch,
    },
}

/// One stored version of a memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryRevision {
    /// The revision number.
    pub revision: u32,
    /// The memory as it was after this change.
    pub snapshot: Memory,
    /// Who changed it: `you`, an agent (`Claude Code`), an outside agent or
    /// rein itself.
    pub actor: String,
    /// The thread whose agent made the change, when one did.
    pub actor_thread_id: Option<ThreadId>,
    /// Why, as the actor said.
    pub reason: String,
    /// When.
    pub at: DateTime<Utc>,
}

/// Why a memory reached a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    /// Pinned or written by the person; offered to every fresh session.
    Core,
    /// Matched the prompt.
    Relevant,
}

impl MemoryTier {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Relevant => "relevant",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "core" => Self::Core,
            "relevant" => Self::Relevant,
            _ => return None,
        })
    }
}

/// How a memory block reached the harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDelivery {
    /// The harness's own session instructions (Claude Code's appended
    /// system prompt).
    Session,
    /// A delimited block before the prompt; the transcript keeps the prompt as
    /// the person wrote it.
    Prompt,
}

impl MemoryDelivery {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Prompt => "prompt",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "session" => Self::Session,
            "prompt" => Self::Prompt,
            _ => return None,
        })
    }
}

/// One memory one turn received.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryInjection {
    /// The memory.
    pub memory_id: MemoryId,
    /// Its title now, or `None` when it has been deleted since.
    pub title: Option<String>,
    /// The revision that was sent.
    pub revision: u32,
    /// Core or relevant.
    pub tier: MemoryTier,
    /// How it was delivered.
    pub delivery: MemoryDelivery,
    /// Estimated tokens it cost.
    pub tokens: u32,
    /// Why it was picked: `pinned`, `written by you`, `keyword: auth, retry`,
    /// `scope: project`.
    pub reasons: Vec<String>,
    /// The turn it was sent with, when it went with a prompt.
    pub turn_id: Option<TurnId>,
    /// When.
    pub at: DateTime<Utc>,
}

/// What memory did in one thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryThreadView {
    /// The thread.
    pub thread_id: ThreadId,
    /// Memory is turned off for this thread.
    pub disabled: bool,
    /// The thread's project, when it has one.
    pub project: Option<MemoryProject>,
    /// What the current harness session received, newest first.
    pub injections: Vec<MemoryInjection>,
    /// Earlier sessions' injections are counted here, not listed.
    pub earlier_injections: u32,
    /// Memories this thread's agent wrote.
    pub created: Vec<Memory>,
    /// Memories this thread's agent changed.
    pub updated: Vec<Memory>,
}

/// One project memory knows about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryProject {
    /// `git:<root commit>` for a repository; `path:<hash>` for a plain folder
    /// (that key never leaves this machine).
    pub key: String,
    /// The folder name.
    pub display_name: String,
    /// The last workspace path that resolved to it.
    pub last_path: String,
    /// Memory is off for every thread in this project.
    pub excluded: bool,
    /// How many memories it holds.
    pub memory_count: u32,
}

/// This machine's memory settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemorySettings {
    /// Settings → Labs → Memory. Off by default; while off nothing is
    /// injected, no tool is listed and the store is only reachable for
    /// export, stats and delete-all.
    pub enabled: bool,
    /// Hand relevant memories to turns automatically. Off leaves the memory
    /// tools as the only way in.
    pub automatic_retrieval: bool,
    /// Token budget of the core tier.
    pub core_budget_tokens: u32,
    /// Token budget of the relevant tier.
    pub relevant_budget_tokens: u32,
    /// Working memory of a settled thread is removed after this many days.
    pub working_retention_days: u32,
    /// Agent-written memories nobody marked useful are archived after this
    /// many days without a change; `None` keeps them.
    pub archive_unused_after_days: Option<u32>,
    /// Agent-proposed project memories wait for review instead of becoming
    /// active.
    pub review_agent_project_memories: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            automatic_retrieval: true,
            core_budget_tokens: 800,
            relevant_budget_tokens: 1500,
            working_retention_days: 7,
            archive_unused_after_days: None,
            review_agent_project_memories: false,
        }
    }
}

/// Bounds the daemon holds settings to.
pub mod memory_limits {
    /// Smallest tier budget.
    pub const MIN_BUDGET_TOKENS: u32 = 100;
    /// Largest core budget.
    pub const MAX_CORE_BUDGET_TOKENS: u32 = 4000;
    /// Largest relevant budget.
    pub const MAX_RELEVANT_BUDGET_TOKENS: u32 = 6000;
    /// Shortest working-memory retention.
    pub const MIN_RETENTION_DAYS: u32 = 1;
    /// Longest working-memory retention.
    pub const MAX_RETENTION_DAYS: u32 = 365;
}

/// Settings and the projects they apply to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemorySettingsView {
    /// The settings.
    pub settings: MemorySettings,
    /// Projects memory has seen, with their exclusion switch.
    pub projects: Vec<MemoryProject>,
    /// Whether this connection may change settings, export memory and
    /// delete all of it (it holds `admin`).
    pub editable: bool,
    /// Whether this connection may write, edit, pin, archive, delete and
    /// review memories (it holds `approve`). Older daemons did not send it.
    #[serde(default)]
    pub can_write: bool,
}

/// Counts and storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryStats {
    /// Memories by status.
    pub active: u32,
    /// Suggestions waiting.
    pub suggested: u32,
    /// Archived memories.
    pub archived: u32,
    /// Superseded memories.
    pub superseded: u32,
    /// Disputed memories that need review.
    pub needs_review: u32,
    /// Bytes `memory.db` and its write-ahead log take on disk.
    #[ts(type = "number")]
    pub storage_bytes: u64,
    /// Memories handed to turns since the daemon started.
    #[ts(type = "number")]
    pub injected_since_start: u64,
    /// Injections skipped because retrieval missed its deadline, since start.
    #[ts(type = "number")]
    pub injection_timeouts: u64,
    /// Blocks held back because the pre-send check (git asked again right
    /// before the write) missed its own deadline, since start. Counted apart
    /// from `injection_timeouts`: the block was read in time.
    #[serde(default)]
    #[ts(type = "number")]
    pub check_timeouts: u64,
    /// Injections skipped because retrieval failed, since start.
    #[ts(type = "number")]
    pub injection_failures: u64,
    /// The last background or retrieval error, redacted.
    pub last_error: Option<String>,
    /// When it happened.
    pub last_error_at: Option<DateTime<Utc>>,
}

/// Everything in the store, for a download.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryExport {
    /// Export format version.
    pub version: u32,
    /// When it was made.
    pub exported_at: DateTime<Utc>,
    /// Every memory, every status.
    pub memories: Vec<Memory>,
    /// Every stored revision.
    pub revisions: Vec<MemoryExportRevision>,
}

/// One revision in an export.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryExportRevision {
    /// The memory.
    pub memory_id: MemoryId,
    /// The revision.
    pub revision: MemoryRevision,
}

/// Which memories a delete-all removes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryDeleteScope {
    /// Every memory, every scope.
    All,
    /// The person's global notes.
    Global,
    /// One project.
    Project {
        /// Its key.
        key: String,
    },
    /// One thread's working memory.
    Thread {
        /// The thread.
        thread_id: ThreadId,
    },
}

/// A settings change. Absent fields are kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemorySettingsUpdate {
    /// Labs switch.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub enabled: Option<bool>,
    /// Automatic retrieval.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub automatic_retrieval: Option<bool>,
    /// Core budget.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub core_budget_tokens: Option<u32>,
    /// Relevant budget.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub relevant_budget_tokens: Option<u32>,
    /// Working-memory retention.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub working_retention_days: Option<u32>,
    /// Archive policy: `Some(None)` turns it off.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(type = "number | null", optional)]
    pub archive_unused_after_days: Option<Option<u32>>,
    /// Review agent project memories.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub review_agent_project_memories: Option<bool>,
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Option<u32>>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            None => s.serialize_none(),
            Some(inner) => inner.serialize(s),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
        Option::<u32>::deserialize(d).map(Some)
    }
}

/// Why memories changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChangeReason {
    /// Written.
    Created,
    /// Edited, pinned, verified or given feedback.
    Updated,
    /// Archived.
    Archived,
    /// Restored from the archive.
    Restored,
    /// Deleted.
    Deleted,
    /// A suggestion was accepted or rejected.
    Reviewed,
    /// Handed to a turn.
    Injected,
    /// Settings or a project exclusion changed.
    Settings,
    /// Retention removed or archived old memories.
    Expired,
}

/// One memory operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MemoryRequest {
    /// List memories, pinned first, newest change first.
    List {
        /// Which memories.
        #[serde(default)]
        #[ts(optional, as = "Option<MemoryFilter>")]
        filter: MemoryFilter,
        /// From a previous page.
        #[serde(default)]
        #[ts(optional = nullable)]
        cursor: Option<String>,
        /// Page size, at most 100.
        #[serde(default)]
        #[ts(optional = nullable)]
        limit: Option<u32>,
    },
    /// Keyword search, ranked.
    Search {
        /// The person's words; never read as search syntax.
        query: String,
        /// Which memories.
        #[serde(default)]
        #[ts(optional, as = "Option<MemoryFilter>")]
        filter: MemoryFilter,
        /// At most 100.
        #[serde(default)]
        #[ts(optional = nullable)]
        limit: Option<u32>,
    },
    /// One memory.
    Get {
        /// The memory.
        id: MemoryId,
    },
    /// Write a memory as the person.
    Create {
        /// What to save.
        draft: MemoryDraft,
    },
    /// Edit a memory as the person.
    Update {
        /// The memory.
        id: MemoryId,
        /// What to change.
        patch: MemoryPatch,
        /// The revision the edit was made on; a newer stored one is a
        /// conflict.
        #[serde(default)]
        #[ts(optional = nullable)]
        expected_revision: Option<u32>,
    },
    /// Pin or unpin.
    SetPinned {
        /// The memory.
        id: MemoryId,
        /// Pinned.
        pinned: bool,
    },
    /// Stop using a memory without deleting it.
    Archive {
        /// The memory.
        id: MemoryId,
    },
    /// Use an archived memory again.
    Restore {
        /// The memory.
        id: MemoryId,
    },
    /// Delete a memory. Thread history is not touched.
    Delete {
        /// The memory.
        id: MemoryId,
    },
    /// Every stored version of a memory, newest first.
    Revisions {
        /// The memory.
        id: MemoryId,
    },
    /// Accept, reject or edit a suggestion.
    Review {
        /// The suggestion.
        id: MemoryId,
        /// The answer.
        decision: MemoryReviewDecision,
    },
    /// What memory did in one thread.
    Thread {
        /// The thread.
        thread_id: ThreadId,
    },
    /// Turn memory off (or back on) for one thread.
    SetThreadDisabled {
        /// The thread.
        thread_id: ThreadId,
        /// Off.
        disabled: bool,
    },
    /// Settings and known projects.
    GetSettings,
    /// Change settings.
    SetSettings {
        /// The change.
        update: MemorySettingsUpdate,
    },
    /// Turn memory off (or on) for one project.
    SetProjectExcluded {
        /// The project key.
        key: String,
        /// Off for that project.
        excluded: bool,
    },
    /// Counts and storage.
    Stats,
    /// Everything, for a download.
    Export,
    /// Delete every memory in a scope.
    DeleteAll {
        /// Which.
        scope: MemoryDeleteScope,
    },
}

impl MemoryRequest {
    /// Whether the request is answered while Labs → Memory is off.
    pub fn allowed_while_off(&self) -> bool {
        matches!(
            self,
            Self::GetSettings
                | Self::SetSettings { .. }
                | Self::SetProjectExcluded { .. }
                | Self::Stats
                | Self::Export
                | Self::DeleteAll { .. }
        )
    }

    /// The scope a paired device needs.
    ///
    /// Reads are `view`. The person's edits to a memory are `approve`, the
    /// scope of the comparable thread-content edits (renaming a thread,
    /// rewinding a conversation). Settings, export (a bulk read of everything)
    /// and delete-all are `admin`.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Approve, View};
        match self {
            Self::List { .. }
            | Self::Search { .. }
            | Self::Get { .. }
            | Self::Revisions { .. }
            | Self::Thread { .. }
            | Self::GetSettings
            | Self::Stats => View,
            Self::Create { .. }
            | Self::Update { .. }
            | Self::SetPinned { .. }
            | Self::Archive { .. }
            | Self::Restore { .. }
            | Self::Delete { .. }
            | Self::Review { .. }
            | Self::SetThreadDisabled { .. } => Approve,
            Self::SetSettings { .. }
            | Self::SetProjectExcluded { .. }
            | Self::Export
            | Self::DeleteAll { .. } => Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_fit_only_their_scopes() {
        assert!(MemoryCategory::Personal.allows(MemoryScopeKind::Global));
        assert!(!MemoryCategory::Personal.allows(MemoryScopeKind::Project));
        assert!(MemoryCategory::Working.allows(MemoryScopeKind::Thread));
        assert!(!MemoryCategory::Working.allows(MemoryScopeKind::Global));
        assert!(MemoryCategory::Project.allows(MemoryScopeKind::Project));
        assert!(!MemoryCategory::Project.allows(MemoryScopeKind::Thread));
        assert!(MemoryCategory::Experiential.allows(MemoryScopeKind::Global));
    }

    #[test]
    fn requests_round_trip_with_a_type_tag() {
        let request = MemoryRequest::SetPinned {
            id: MemoryId::new("mem_1"),
            pinned: true,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["type"], "set_pinned");
        assert_eq!(
            serde_json::from_value::<MemoryRequest>(value).unwrap(),
            request
        );
    }

    #[test]
    fn a_settings_update_can_clear_the_archive_policy() {
        let update: MemorySettingsUpdate =
            serde_json::from_value(serde_json::json!({"archive_unused_after_days": null})).unwrap();
        assert_eq!(update.archive_unused_after_days, Some(None));
        let update: MemorySettingsUpdate = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(update.archive_unused_after_days, None);
        let update: MemorySettingsUpdate =
            serde_json::from_value(serde_json::json!({"archive_unused_after_days": 30})).unwrap();
        assert_eq!(update.archive_unused_after_days, Some(Some(30)));
    }

    #[test]
    fn only_settings_export_stats_and_delete_all_work_while_off() {
        assert!(MemoryRequest::Stats.allowed_while_off());
        assert!(MemoryRequest::Export.allowed_while_off());
        assert!(
            MemoryRequest::DeleteAll {
                scope: MemoryDeleteScope::All
            }
            .allowed_while_off()
        );
        assert!(
            !MemoryRequest::List {
                filter: MemoryFilter::default(),
                cursor: None,
                limit: None
            }
            .allowed_while_off()
        );
    }
}
