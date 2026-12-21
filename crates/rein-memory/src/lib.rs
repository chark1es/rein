//! rein's cross-harness memory store (ADR-085).
//!
//! A pure library: SQLite storage with FTS5 search, the ranking formula, token
//! budgets, the `<rein_memory>` renderer, secret refusal and project identity.
//! It knows nothing about threads, harnesses or settings; the daemon resolves
//! who may see what and passes it in as an [`store::Access`].
//!
//! Guiding principle: **rein remembers, not the agent.** The daemon owns
//! memory; harnesses only receive it.

#![deny(missing_docs)]

pub mod anchors;
pub mod backfill;
pub mod budget;
pub mod handles;
pub mod import;
pub mod layers;
pub mod markdown;
pub mod model;
pub mod project;
pub mod prompt;
pub mod rank;
pub mod render;
pub mod retrieve;
pub mod search;
pub mod secrets;
pub mod store;
pub mod tokens;
pub mod vault;
pub mod vault_codec;
pub mod vault_merge;
pub mod withdraw;

pub use store::{Access, Actor, MemoryStore, ScopeSet};

use rein_protocol::MemoryId;

/// What can go wrong with memory.
#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    /// The input broke a rule (length, category, scope).
    #[error("{0}")]
    Invalid(String),
    /// The text looked like a credential. Only the kind is named.
    #[error(
        "this looks like it contains {}; rein does not keep credentials in memory, so remove it and save again",
        .0.label()
    )]
    Secret(secrets::SecretKind),
    /// No such memory, or not one the caller may see.
    #[error("no memory {0} here")]
    NotFound(MemoryId),
    /// The change conflicts with the stored state.
    #[error("{0}")]
    Conflict(String),
    /// The caller may not do this.
    #[error("{0}")]
    Forbidden(String),
    /// The store failed.
    #[error("memory store: {0}")]
    Store(String),
}

#[cfg(test)]
mod tests;
