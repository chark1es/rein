//! Project identity actions (ADR-247).
//!
//! A repository project's key never moves once rein assigns it: a new root
//! (a merged unrelated history) becomes an alias of the project, and two
//! projects that turn out to be one are joined by a read-through alias, not
//! by re-keying their notes. The edge cases a root set cannot decide are
//! the person's to settle, with these actions:
//!
//! - **link**: a folder, a shallow clone or a repository before its first
//!   commit (a machine-local `path:` key) uses a repository project's notes.
//! - **merge**: one project becomes an alias of another; its notes are read
//!   as the other's.
//! - **split_fork**: checkouts whose remote is this one get their own
//!   project, `git:<root>#<host/owner/repo>`.
//! - **move_notes**: notes go from one project to another through the normal
//!   write path, so a note the target already holds is not copied twice.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::memory::{MemoryId, MemorySettingsView};

/// One identity action, sent as `MemoryRequest::Project`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MemoryProjectAction {
    /// A machine-local project (its `path:` key) uses `project_id`'s notes
    /// from now on. Notes saved under the local key stay there (move them
    /// with `move_notes`).
    Link {
        /// The `path:` key of the folder, shallow clone or unborn repository.
        anchor: String,
        /// The repository project it belongs to.
        project_id: String,
    },
    /// `from` becomes an alias of `into`: its notes and instructions are read
    /// as `into`'s. No note is rewritten.
    Merge {
        /// The project that becomes an alias.
        from: String,
        /// The project it joins.
        into: String,
    },
    /// Checkouts of `project_id` whose remote is `remote` get their own
    /// project, `git:<root>#<remote>`, on every computer.
    SplitFork {
        /// The project the fork shares roots with.
        project_id: String,
        /// The fork's remote, `host/owner/repo`.
        remote: String,
    },
    /// Moves notes from one project to another. A note the target already
    /// holds (same text) is superseded by it instead of copied; one deleted
    /// from the target stays deleted.
    MoveNotes {
        /// The project the notes are in.
        from: String,
        /// The project they go to.
        to: String,
        /// Only these notes; every note of `from` when absent.
        #[serde(default)]
        #[ts(optional = nullable)]
        ids: Option<Vec<MemoryId>>,
    },
    /// Stops suggesting one hint.
    DismissHint {
        /// The hint.
        hint: MemoryProjectHint,
    },
}

impl MemoryProjectAction {
    /// The scope a paired device needs: moving notes is an edit of memories
    /// (`approve`); changing which notes a project reads is a settings change
    /// (`admin`), like turning memory off for a project.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Approve};
        match self {
            Self::MoveNotes { .. } | Self::DismissHint { .. } => Approve,
            Self::Link { .. } | Self::Merge { .. } | Self::SplitFork { .. } => Admin,
        }
    }
}

/// What a hint suggests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryProjectHintKind {
    /// "These look like one project": a checkout reaches both.
    Merge,
    /// "Link to <name>": a rewritten history or a shallow clone whose remote
    /// matches an existing project.
    Link,
    /// "Keep this fork's notes separate": a checkout of the project whose
    /// remote is not one the project had.
    Split,
}

impl MemoryProjectHintKind {
    /// The stored word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Link => "link",
            Self::Split => "split",
        }
    }

    /// Parses the stored word.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "merge" => Self::Merge,
            "link" => Self::Link,
            "split" => Self::Split,
            _ => return None,
        })
    }
}

/// One suggestion on the Memory page. Suggestions are never acted on by
/// themselves.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct MemoryProjectHint {
    /// What it suggests.
    pub kind: MemoryProjectHintKind,
    /// The project the hint is about (a `path:` key for a local link).
    pub subject: String,
    /// The other project, or the fork's remote for `split`.
    pub target: String,
}

/// A project's identity, for the Memory page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryProjectIdentity {
    /// Normalised remotes (`host/owner/repo`), first seen first.
    pub remotes: Vec<String>,
    /// The project this one is an alias of.
    #[ts(optional = nullable)]
    pub merged_into: Option<String>,
    /// Projects that are aliases of this one.
    pub aliases: Vec<String>,
    /// A fork kept apart (`git:<root>#<remote>`).
    pub split_by_remote: bool,
    /// A machine-local project linked to this repository project.
    #[ts(optional = nullable)]
    pub linked_to: Option<String>,
}

/// The answer to an identity action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryProjectOutcome {
    /// Notes moved (only `move_notes`).
    pub moved: u32,
    /// Notes the target already held, superseded by its copy.
    pub merged: u32,
    /// Notes not moved because they were deleted from the target before.
    pub skipped: u32,
    /// Settings and projects after the action.
    pub settings: MemorySettingsView,
}
