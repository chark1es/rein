//! `rein.json`: a project config file checked into the repository (ADR-147).
//!
//! - [`parse`] reads and validates the file, ignoring (with a warning) what it
//!   does not know.
//! - [`store`] keeps this computer's approval of one exact file content per
//!   project, the project's overrides and the computer's settings, and
//!   resolves each setting: project override, computer, file, default.
//! - [`actions`] runs the file's actions in terminals: by hand, when a
//!   worktree is created, and when a thread settles.
//! - [`worktree_commands`] runs the file's own commands for making and
//!   removing a worktree, behind their own approval (ADR-262).
//!
//! The docs page is `docs/project-config.md`; the JSON schema is
//! `docs/rein.schema.json`.

pub mod actions;
pub mod parse;
pub mod store;
pub mod worktree_commands;

pub use actions::ProjectActions;
pub use store::{ProjectConfigStore, project_key, read_folder};
