//! The seam between turns and memory (ADR-087).
//!
//! The thread manager asks a [`MemoryContextSource`] for a block right before a
//! prompt is claimed for delivery, and (for a harness with native session
//! instructions) before a fresh session starts. The manager enforces the
//! deadline: a source that answers late or not at all leaves the turn exactly
//! as it was. Nothing on this path calls a model.
//!
//! A turn has one deadline, shared by a fresh session's native retrieval and
//! the prompt's. A block is re-checked when it is handed over, and recorded
//! only once the harness took it.

use std::sync::Arc;
use std::time::Duration;

use rein_memory::project::ProjectIdentity;

use rein_protocol::{HarnessKind, MemoryDelivery, MemoryId, MemoryTier, ThreadId, TurnId};

/// How long a turn waits for memory before it goes without.
pub const MEMORY_DEADLINE: Duration = Duration::from_millis(150);

/// What a turn about to be delivered looks like to memory.
#[derive(Clone, Debug)]
pub struct MemoryContextRequest {
    /// The thread.
    pub thread_id: ThreadId,
    /// Its parent, for a subagent.
    pub parent_thread_id: Option<ThreadId>,
    /// Its workspace.
    pub workspace_path: String,
    /// The harness that will receive the block.
    pub harness: HarnessKind,
    /// The session generation the block is for.
    pub generation: u64,
    /// Thread id, daemon boot, session generation and compaction epoch: a
    /// fresh session, a switch, a rewind, a restart or a compaction all make
    /// a new key, so the core tier is sent again.
    pub session_key: String,
    /// The person's prompt, for keyword retrieval. Empty for a session start.
    pub prompt: String,
    /// Memories (at these revisions) the session already holds but that are
    /// not recorded as received yet: a fresh session's native instructions,
    /// confirmed only by its first prompt's write. They are not sent again.
    pub exclude: Vec<(MemoryId, u32)>,
    /// The model's context window, when the harness reported one.
    pub context_window: Option<u64>,
}

/// One memory in a prepared block.
#[derive(Clone, Debug)]
pub struct PreparedEntry {
    /// The memory.
    pub memory_id: MemoryId,
    /// The revision rendered.
    pub revision: u32,
    /// Its tier.
    pub tier: MemoryTier,
    /// Its estimated tokens.
    pub tokens: u32,
    /// Why it was picked.
    pub reasons: Vec<String>,
}

/// A rendered block ready to deliver.
#[derive(Clone, Debug)]
pub struct PreparedMemory {
    /// The thread.
    pub thread_id: ThreadId,
    /// The session key it was prepared for.
    pub session_key: String,
    /// The session generation it was prepared for.
    pub generation: u64,
    /// The memory settings epoch it was read under: a settings change
    /// (Labs off, retrieval off, budgets) moves it on.
    pub settings_epoch: u64,
    /// The store generation it was read under. Every committed write to
    /// `memory.db` that can change a block (a delete, an archive, an edit, a
    /// thread or project switch, retention, an agent's write) moves it on.
    /// A block read under an older epoch or generation is not sent.
    pub store_generation: u64,
    /// The project it was read for, with what git said about the workspace
    /// then: git answering differently at the pre-send check (the checkout
    /// replaced, a nearer repository, `HEAD` moved) means the block is not
    /// sent.
    pub project: Arc<ProjectIdentity>,
    /// The `<rein_memory>` block.
    pub block: String,
    /// How it will be delivered.
    pub delivery: MemoryDelivery,
    /// What went into it.
    pub entries: Vec<PreparedEntry>,
}

/// Hands memory to turns.
#[async_trait::async_trait]
pub trait MemoryContextSource: Send + Sync {
    /// How long a turn waits for memory, and how long a pre-send check
    /// waits for git: [`MEMORY_DEADLINE`] in production.
    fn budget(&self) -> Duration {
        MEMORY_DEADLINE
    }

    /// Starts resolving a workspace's project identity off the turn path.
    fn warm(&self, workspace_path: &str);

    /// The core block for a fresh session's native instructions.
    async fn session_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory>;

    /// The block for one prompt: core memories the session has not had yet,
    /// then memories that match the prompt.
    async fn prompt_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory>;

    /// Whether a prepared block may still be sent, checked at the moment
    /// it is handed to the harness: memory is on, nothing that decides who
    /// gets memory changed since it was read, and git, asked again, still
    /// describes the checkout its project was resolved from. Bounded by its
    /// own [`MEMORY_DEADLINE`]; a check that cannot finish answers `false`.
    async fn still_valid(&self, prepared: &PreparedMemory) -> bool;

    /// The in-memory half of [`Self::still_valid`], with no await and no
    /// git: memory is on and the settings epoch and store generation are
    /// the ones the block was read under. Called immediately before a write,
    /// after every check that awaited.
    fn still_fresh(&self, prepared: &PreparedMemory) -> bool;

    /// Records a block the harness took. Called only after the write (or
    /// the session start) succeeded, so the audit and the session's dedupe
    /// set never claim a delivery that did not happen.
    fn delivered(&self, prepared: PreparedMemory, turn_id: Option<TurnId>);

    /// Counts a retrieval that missed [`MEMORY_DEADLINE`].
    fn note_timeout(&self);

    /// Counts a block that could not be handed over (a harness that started
    /// without its instructions file).
    fn note_failure(&self, message: &str);
}
