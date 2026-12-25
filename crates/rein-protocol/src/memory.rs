//! Cross-harness memory (ADR-085 to ADR-088; model v2: ADR-240).
//!
//! rein remembers, not the agent: the daemon keeps short notes about the
//! person, their projects and what worked, and hands the relevant ones to
//! whichever harness runs the next turn. These types are the wire view of
//! that store. The daemon decides every scope; a client or an agent never
//! names another thread's or project's scope id to read it.
//!
//! Model v2 (ADR-240): two scopes a write can name, global ("About you") and
//! project; four [`MemoryKind`]s; `local_only` instead of a machine scope;
//! `accepted` when the person stood behind an agent's note; conflict pairs
//! (`conflicts_with`) when two thread lineages disagree within a week. Thread
//! and machine scopes remain readable only for rows written before it.
//!
//! Memory ships behind Settings → Labs → Memory, off by default. While it is
//! off every request except the settings, stats, export and delete-all
//! requests is refused with [`crate::ProtoErrorCode::Unsupported`].

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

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

/// The phase-1 category, kept in storage only (ADR-240): it is written from
/// [`MemoryKind`] so phase-1 code paths keep working, and it is no longer on
/// the wire.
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

/// What kind of knowledge a memory holds (ADR-240). It drives grouping and
/// filters only, never rank or permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// How the person works.
    Preference,
    /// A project rule, including a command that works.
    Convention,
    /// Where things are, how they work, a decision and why.
    Fact,
    /// A failure's cause, a gotcha and its fix.
    Lesson,
}

impl MemoryKind {
    /// Every kind, in display order.
    pub const ALL: [Self; 4] = [Self::Preference, Self::Convention, Self::Fact, Self::Lesson];

    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Convention => "convention",
            Self::Fact => "fact",
            Self::Lesson => "lesson",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "preference" => Self::Preference,
            "convention" => Self::Convention,
            "fact" => Self::Fact,
            "lesson" => Self::Lesson,
            _ => return None,
        })
    }

    /// The phase-1 category written beside it: preference → personal,
    /// convention and fact → project, lesson → experiential.
    pub fn category(self) -> MemoryCategory {
        match self {
            Self::Preference => MemoryCategory::Personal,
            Self::Convention | Self::Fact => MemoryCategory::Project,
            Self::Lesson => MemoryCategory::Experiential,
        }
    }

    /// The kind a phase-1 category became in the migration; `None` for
    /// working memory (legacy thread rows).
    pub fn from_category(category: MemoryCategory) -> Option<Self> {
        match category {
            MemoryCategory::Personal => Some(Self::Preference),
            MemoryCategory::Project => Some(Self::Fact),
            MemoryCategory::Experiential => Some(Self::Lesson),
            MemoryCategory::Working => None,
        }
    }
}

/// Who stands behind a memory, as the synced record names it (ADR-240):
/// derived from the stored origin and where the write came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAuthor {
    /// The person wrote or asked for it.
    Person,
    /// An agent rein runs wrote it.
    Agent,
    /// An outside agent proposed it over OAuth.
    Outside,
}

/// Where a memory is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScopeKind {
    /// Every session (the person's own notes, "About you").
    Global,
    /// Threads in one repository, on every worktree and clone of it.
    Project,
    /// Legacy (ADR-240): one thread's working memory, written before model
    /// v2. Readable until it expires; nothing new is written here.
    Thread,
    /// Legacy (ADR-240): migrated to global + `local_only`. Kept so old
    /// revision snapshots still parse.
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
        /// The new kind, when the agent changed it (ADR-240). Not `kind`,
        /// which names the variant.
        #[serde(default)]
        #[ts(optional = nullable)]
        new_kind: Option<MemoryKind>,
        /// The new tags, when the agent changed them (ADR-240).
        #[serde(default)]
        #[ts(optional = nullable)]
        tags: Option<Vec<String>>,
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
    /// The short handle derived from the id (`m` + 6 base32 characters),
    /// never stored. Tools may lengthen it where two notes collide.
    #[serde(default)]
    pub handle: String,
    /// What kind of knowledge it is; `None` only for a legacy thread note.
    #[serde(default)]
    pub kind: Option<MemoryKind>,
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
    /// Who stands behind it: the person, an agent or an outside agent.
    #[serde(default = "default_author")]
    pub author: MemoryAuthor,
    /// Where it is in its life.
    pub status: MemoryStatus,
    /// Frozen at its default (ADR-240): not ranked, synced or shown.
    pub verification: MemoryVerification,
    /// Frozen at 3 (ADR-240).
    pub importance: u8,
    /// Frozen at 0 (ADR-240).
    pub priority: u8,
    /// Always offered to every turn that can see it.
    pub pinned: bool,
    /// The person accepted or edited this agent's note, so it may be core
    /// memory and an agent may no longer change it on its own.
    #[serde(default)]
    pub accepted: bool,
    /// Never leaves this computer (replaces the machine scope).
    pub local_only: bool,
    /// The other side of an open conflict pair: two thread lineages wrote
    /// different versions within a week (ADR-240).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub conflicts_with: Option<MemoryId>,
    /// When it stopped being true (superseded or forgotten).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub valid_to: Option<DateTime<Utc>>,
    /// The day an agent last relied on it (cited a searched handle, read it,
    /// or tried to save it again).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub last_used_at: Option<DateTime<Utc>>,
    /// Written in a turn that read the web, a browser or another MCP server.
    #[serde(default)]
    pub external_ctx: bool,
    /// When a path it names was last found missing (WP02 fills it).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub files_missing_at: Option<DateTime<Utc>>,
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

fn default_author() -> MemoryAuthor {
    MemoryAuthor::Agent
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
    /// Only these kinds; all when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryKind>>")]
    pub kinds: Vec<MemoryKind>,
    /// Only memories these authors stand behind; all when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryAuthor>>")]
    pub authors: Vec<MemoryAuthor>,
    /// Only memories that name a path found missing ("May be out of date").
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub out_of_date: bool,
    /// Only these statuses; active when empty.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<MemoryStatus>>")]
    pub statuses: Vec<MemoryStatus>,
    /// Only what needs the person's review: proposed changes and deletes,
    /// and both sides of every open conflict pair.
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
    pub kind: MemoryKind,
    /// Where it is visible: global or one project.
    pub scope: MemoryScopeInput,
    /// Keep it on this computer only (never synced).
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub local_only: bool,
    /// Free-form tags.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub tags: Vec<String>,
    /// Always offered to every turn that can see it.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub pinned: bool,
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
    /// New kind.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub kind: Option<MemoryKind>,
    /// New tags.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub tags: Option<Vec<String>>,
    /// Keep it on this computer only, or let it sync.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub local_only: Option<bool>,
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
    /// Listed by title in a session's title index (ADR-243): the agent
    /// learns what exists and can fetch it.
    Index,
    /// Withdrawn or replaced in a `<rein_memory_update>` line (ADR-243): the
    /// note changed after the conversation was shown it.
    Update,
}

impl MemoryTier {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Relevant => "relevant",
            Self::Index => "index",
            Self::Update => "update",
        }
    }

    /// Parses a stored name.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "core" => Self::Core,
            "relevant" => Self::Relevant,
            "index" => Self::Index,
            "update" => Self::Update,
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
    /// Its short handle, as the agent saw it (`m7k2q9`).
    #[serde(default)]
    pub handle: String,
    /// Its title now, or `None` when it has been deleted since.
    pub title: Option<String>,
    /// The revision that was sent.
    pub revision: u32,
    /// Core, relevant, the title index, or a withdrawal line.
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
    /// Its identity (ADR-247): remotes, aliases, a fork kept apart. Older
    /// daemons did not send it.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub identity: Option<crate::memory_identity::MemoryProjectIdentity>,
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
    /// Use rein memory instead of Claude Code's own auto-memory in the
    /// threads rein runs on this computer (DESIGN DL-20): rein-launched
    /// Claude sessions get `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` while memory
    /// is on. `None` until the person answered the question the desktop app
    /// asks once; dismissing it keeps both (`false`).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub replace_claude_auto_memory: Option<bool>,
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
            replace_claude_auto_memory: None,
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
    /// What the Memory page suggests about project identity (ADR-247).
    /// Older daemons did not send it.
    #[serde(default)]
    #[ts(
        optional,
        as = "Option<Vec<crate::memory_identity::MemoryProjectHint>>"
    )]
    pub hints: Vec<crate::memory_identity::MemoryProjectHint>,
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
    /// Proposals and open conflict pairs that need review.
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
    /// Answers the Claude auto-memory question (DL-20): `true` uses rein
    /// memory instead in rein's Claude threads, `false` keeps both.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub replace_claude_auto_memory: Option<bool>,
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
    /// Stand behind an agent's active note: it may be core memory, and an
    /// agent may no longer change it on its own.
    Accept {
        /// The memory.
        id: MemoryId,
    },
    /// "Keep this one" on an open conflict pair: `keep` stays (accepted),
    /// the other side is superseded by it.
    ResolveConflict {
        /// The side to keep.
        keep: MemoryId,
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
    // ----- delivery (ADR-243) -----
    /// The live threads whose current conversation was shown a memory.
    Deliveries {
        /// The memory.
        id: MemoryId,
    },
    /// Start these threads' next turn in a fresh session with the
    /// conversation handed over (ADR-177), so text a note put in their
    /// history leaves it.
    StartFresh {
        /// The threads.
        thread_ids: Vec<ThreadId>,
    },
    /// The person says a note a thread received did not fit it (local
    /// feedback, never synced).
    NotRelevant {
        /// The memory.
        id: MemoryId,
        /// The thread it was shown in.
        thread_id: ThreadId,
    },
    /// A project identity action: link, merge, split a fork, move notes
    /// (ADR-247).
    Project {
        /// The action.
        action: crate::memory_identity::MemoryProjectAction,
    },
    /// Memory as text: Edit as Markdown, export and import, and Try a
    /// prompt (ADR-240, text form).
    Text {
        /// The action.
        action: crate::memory_text::MemoryTextAction,
    },
}

/// One live thread that holds a memory in its conversation (ADR-243).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryDeliveryThread {
    /// The thread.
    pub thread_id: ThreadId,
    /// Its title.
    pub title: String,
    /// When the note was last shown to it.
    pub at: DateTime<Utc>,
    /// It is working now, so Start them fresh waits until it is idle.
    pub working: bool,
}

/// Who a memory reached, for its detail page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryDeliveries {
    /// The memory.
    pub id: MemoryId,
    /// The live threads that hold it, newest delivery first.
    pub threads: Vec<MemoryDeliveryThread>,
}

/// What Start them fresh did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryStartedFresh {
    /// Threads whose next turn starts a fresh session.
    pub started: Vec<ThreadId>,
    /// Threads left as they were: working, closed or unknown.
    pub skipped: Vec<ThreadId>,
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
                // Neither reads a note's words, and turning memory off stops
                // withdrawals, so Start them fresh is the one way left to
                // take notes out of live threads (ADR-243).
                | Self::Deliveries { .. }
                | Self::StartFresh { .. }
        ) || matches!(self, Self::Text { action } if action.allowed_while_off())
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
            | Self::Deliveries { .. }
            | Self::Stats => View,
            Self::Create { .. }
            | Self::Update { .. }
            | Self::SetPinned { .. }
            | Self::Archive { .. }
            | Self::Restore { .. }
            | Self::Delete { .. }
            | Self::Review { .. }
            | Self::Accept { .. }
            | Self::ResolveConflict { .. }
            | Self::SetThreadDisabled { .. }
            | Self::StartFresh { .. }
            | Self::NotRelevant { .. } => Approve,
            Self::SetSettings { .. }
            | Self::SetProjectExcluded { .. }
            | Self::Export
            | Self::DeleteAll { .. } => Admin,
            Self::Project { action } => action.required_scope(),
            Self::Text { action } => action.required_scope(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_map_to_the_phase_one_categories_and_back() {
        assert_eq!(MemoryKind::Preference.category(), MemoryCategory::Personal);
        assert_eq!(MemoryKind::Convention.category(), MemoryCategory::Project);
        assert_eq!(MemoryKind::Fact.category(), MemoryCategory::Project);
        assert_eq!(MemoryKind::Lesson.category(), MemoryCategory::Experiential);
        assert_eq!(
            MemoryKind::from_category(MemoryCategory::Personal),
            Some(MemoryKind::Preference)
        );
        assert_eq!(MemoryKind::from_category(MemoryCategory::Working), None);
        for kind in MemoryKind::ALL {
            assert_eq!(MemoryKind::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn a_phase_one_snapshot_without_model_v2_fields_still_parses() {
        let old = serde_json::json!({
            "id": "mem_1", "category": "project",
            "scope": {"kind": "machine", "id": "host"},
            "title": "t", "body": "b", "details": null, "tags": [],
            "origin": "agent_proposed", "status": "active", "verification": "unverified",
            "importance": 3, "priority": 0, "pinned": false, "local_only": false,
            "expires_at": null, "superseded_by": null, "proposal": null,
            "source_harness": null, "source_thread_id": null, "source_turn_id": null,
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            "last_accessed_at": null, "injected_count": 0, "useful_count": 0,
            "not_useful_count": 0, "revision": 1
        });
        let memory: Memory = serde_json::from_value(old).unwrap();
        assert_eq!(memory.kind, None);
        assert!(!memory.accepted);
        assert_eq!(memory.scope.kind, MemoryScopeKind::Machine);
    }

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
