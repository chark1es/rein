//! The seam between turns and memory (ADR-084).
//!
//! The thread manager asks a [`MemoryContextSource`] for a block right before a
//! prompt is claimed for delivery, and (for a harness with native session
//! instructions) before a fresh session starts. The manager enforces the
//! deadline: a source that answers late or not at all leaves the turn exactly
//! as it was. Nothing on this path calls a model.

use std::time::Duration;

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
    /// Starts resolving a workspace's project identity off the turn path.
    fn warm(&self, workspace_path: &str);

    /// The core block for a fresh session's native instructions.
    async fn session_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory>;

    /// The block for one prompt: core memories the session has not had yet,
    /// then memories that match the prompt.
    async fn prompt_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory>;

    /// Records a block that reached the harness (or is being written to it).
    fn delivered(&self, prepared: PreparedMemory, turn_id: Option<TurnId>);

    /// Counts a retrieval that missed [`MEMORY_DEADLINE`].
    fn note_timeout(&self);
}
