//! Secret refusal, re-exported from [`rein_core::secrets`] (ADR-240).
//!
//! The detector moved to `rein-core` so every store shares one pipeline;
//! this path keeps working for callers that name it.

pub use rein_core::secrets::*;

/// Whether a note holds a secret now: its title, body or a tag trips
/// [`check`] (a pattern, or a value rein holds now). The one
/// predicate every model-facing path asks (injection tiers, the title
/// index, withdrawals, tool answers): such a note is never quoted to a
/// model, not even by title.
pub fn memory_holds_secret(memory: &rein_protocol::Memory, live: &dyn LiveSecrets) -> bool {
    [memory.title.as_str(), memory.body.as_str()]
        .into_iter()
        .chain(memory.tags.iter().map(String::as_str))
        .any(|text| check(text, live).is_some())
}
