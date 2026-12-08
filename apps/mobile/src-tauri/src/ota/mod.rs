//! Over-the-air interface updates for the phone app (ADR-120,
//! `docs/mobile-ota.md`).
//!
//! The phone downloads a signed build of the web interface (`apps/ui/dist`)
//! and runs it from the next start, like Expo's updates. Native code, Rust and
//! plugins still ship through the stores. A bundle is only taken when:
//!
//! - this build has a runtime fingerprint and the updater key compiled in
//!   (`REIN_OTA_RUNTIME`, `REIN_UPDATER_PUBKEY`; a local or emulator build has
//!   neither, so it never checks and always serves its built-in interface);
//! - its manifest is signed with that key, names the same fingerprint, and is
//!   newer than anything the phone already has;
//! - its archive matches the signed size and SHA-256 and unpacks safely.
//!
//! [`assets::OtaAssets`] serves the chosen bundle; [`state`] decides which
//! one each start uses and rolls back a bundle that never drew its first
//! screen.

pub mod archive;
pub mod assets;
pub mod fetch;
pub mod files;
pub mod manifest;
pub mod runtime;
pub mod state;
#[cfg(test)]
mod test_keys;

pub use runtime::{BuildConfig, Ota, OtaStatus, Outcome, STAGED_EVENT};
