//! `rein.json`: a project config file checked into the repository (ADR-147).
//!
//! - [`parse`] reads and validates the file, ignoring (with a warning) what it
//!   does not know.
//! - [`store`] keeps this computer's approval of one exact file content per
//!   project, the project's overrides and the computer's settings, and
//!   resolves each setting: project override, computer, file, default.
//! - [`actions`] runs the file's actions in terminals: by hand, when a
//!   worktree is created, and when a thread settles.
//!
//! The docs page is `docs/project-config.md`; the JSON schema is
//! `docs/rein.schema.json`.

pub mod actions;
pub mod parse;
pub mod store;

pub use actions::ProjectActions;
pub use store::{ProjectConfigStore, project_key, read_folder};
