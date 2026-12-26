//! A project's other repositories and folders.
//!
//! A project is one registered folder. Work often needs more than one: an API
//! and its client, or a repository and a folder of designs. The person lists
//! those folders on the project, says whether agents may change each one, and
//! picks which ones a new worktree thread gets. The list belongs to the
//! computer that owns the project, because every path is a path there.

use serde::{Deserialize, Serialize};

use crate::PairScope;
use crate::ids::HostId;
use crate::ts::TS;

/// The most folders one project lists besides its own.
pub const PROJECT_FOLDERS_MAX: usize = 16;
/// The longest folder name, in characters.
pub const PROJECT_FOLDER_NAME_MAX: usize = 80;

/// What a thread's agent may do in a project folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProjectFolderAccess {
    /// Read and change files, under the thread's own permission mode.
    #[default]
    ReadWrite,
    /// Read only. The folder is never copied into a worktree.
    ReadOnly,
}

/// One more repository or folder of a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectFolder {
    /// Stable id, which a thread start names.
    pub id: String,
    /// Absolute, canonical path on the project's host.
    pub path: String,
    /// Display name; defaults to the folder name.
    pub name: String,
    /// Whether the folder is a git work tree now.
    pub git: bool,
    /// What agents may do in it.
    pub access: ProjectFolderAccess,
    /// Whether a new thread includes it unless the person says otherwise.
    pub included: bool,
    /// The folder is not where it was; a thread cannot use it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub missing: bool,
}

/// A folder as the person saves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectFolderInput {
    /// The folder being kept or changed; a new one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub id: Option<String>,
    /// Folder path; `~` expands to the host user's home.
    pub path: String,
    /// Display name; defaults to the folder name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
    /// What agents may do in it.
    #[serde(default)]
    pub access: ProjectFolderAccess,
    /// Whether a new thread includes it by default.
    #[serde(default = "included")]
    pub included: bool,
}

fn included() -> bool {
    true
}

/// A project's other folders, in the person's order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectFoldersView {
    /// The project.
    pub project_id: String,
    /// Grows with each save. A save names the one it was made from.
    #[ts(type = "number")]
    pub revision: u64,
    /// The folders.
    pub folders: Vec<ProjectFolder>,
}

/// Reads or replaces a project's other folders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectFoldersRequest {
    /// Read the list.
    Get {
        /// Host that owns the project.
        host: HostId,
        /// The project.
        project_id: String,
    },
    /// Replace the list. Refused with `conflict` when the list changed since
    /// `revision`.
    Set {
        /// Host that owns the project.
        host: HostId,
        /// The project.
        project_id: String,
        /// [`ProjectFoldersView::revision`] as the person saw it.
        #[ts(type = "number")]
        revision: u64,
        /// Every folder the project keeps.
        folders: Vec<ProjectFolderInput>,
    },
}

impl ProjectFoldersRequest {
    /// The scope a paired device needs: a folder here is one agents may
    /// reach, so changing the list needs what adding a project needs.
    pub fn required_scope(&self) -> PairScope {
        match self {
            Self::Get { .. } => PairScope::View,
            Self::Set { .. } => PairScope::Files,
        }
    }
}

/// A worktree start that names which of the project's folders take part.
///
/// The object form of [`crate::WorktreeRequest`]. The project's own
/// repository always takes part. Sent only to a daemon whose `hello` reports
/// `project_folders`; an older one cannot read it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct WorktreeFolders {
    /// Branch for every new checkout; the daemon names it when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub branch: Option<String>,
    /// [`ProjectFolder::id`]s to include; empty is the project alone.
    pub folders: Vec<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::WorktreeRequest;

    #[test]
    fn a_worktree_start_keeps_its_old_forms_beside_the_folder_one() {
        let read = |value| serde_json::from_value::<WorktreeRequest>(value).expect("a request");
        assert_eq!(read(json!(true)), WorktreeRequest::Generated(true));
        assert_eq!(
            read(json!("feat/login")),
            WorktreeRequest::Named("feat/login".into())
        );
        let chosen = read(json!({"folders": ["pfd_1"]}));
        assert_eq!(
            chosen,
            WorktreeRequest::Folders(WorktreeFolders {
                branch: None,
                folders: vec!["pfd_1".into()],
            })
        );
        assert!(chosen.is_requested());
        assert_eq!(chosen.branch(), None);
        assert_eq!(
            serde_json::to_value(&chosen).expect("encode"),
            json!({"folders": ["pfd_1"]})
        );
        let named = read(json!({"branch": "fix", "folders": []}));
        assert_eq!(named.branch(), Some("fix"));
    }

    #[test]
    fn a_saved_folder_is_writable_and_included_unless_it_says_otherwise() {
        let input: ProjectFolderInput =
            serde_json::from_value(json!({"path": "~/code/web"})).expect("an input");
        assert_eq!(input.access, ProjectFolderAccess::ReadWrite);
        assert!(input.included);
        assert_eq!(input.id, None);
    }

    #[test]
    fn reading_needs_view_and_saving_needs_files() {
        let host = HostId::new("h");
        assert_eq!(
            ProjectFoldersRequest::Get {
                host: host.clone(),
                project_id: "prj_1".into(),
            }
            .required_scope(),
            PairScope::View
        );
        assert_eq!(
            ProjectFoldersRequest::Set {
                host,
                project_id: "prj_1".into(),
                revision: 0,
                folders: Vec::new(),
            }
            .required_scope(),
            PairScope::Files
        );
    }
}
