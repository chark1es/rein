//! Secret refusal, re-exported from [`rein_core::secrets`] (ADR-240).
//!
//! The detector moved to `rein-core` so every store shares one pipeline;
//! this path keeps working for callers that name it.

pub use rein_core::secrets::*;
