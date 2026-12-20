//! Cross-harness memory in the daemon (ADR-085 to ADR-088).
//!
//! `rein-memory` is the store; this module decides who may see and change
//! what, hands memory to turns, exposes the memory tools and keeps the
//! settings. Memory is a Labs feature, off by default.

mod external;
mod inject;
mod scope;
mod service;
mod settings;
pub mod tools;

pub use external::TurnReader;
pub use inject::{
    MEMORY_DEADLINE, MemoryContextRequest, MemoryContextSource, MemorySlots, PreparedEntry,
    PreparedMemory, TITLE_INDEX_MAX, TITLE_INDEX_TOKENS, tier_block,
};
pub use rein_memory::store::AgentWrite;
pub use scope::ProjectResolver;
pub use service::{
    AGENT_WRITES_PER_HOUR, AgentContext, DB_FILE, MemoryEvent, MemoryService, OutsideContext,
    RememberInput, UpdateInput, memory_off, proto,
};
pub use settings::MemorySettingsStore;
