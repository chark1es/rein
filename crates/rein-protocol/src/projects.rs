//! Projects: folders on a host that the sidebar lists even before they have a
//! thread.
//!
//! A project is a host plus an absolute workspace folder. Threads still group
//! by `(host, workspace_path)`; a registered project only adds a name, a
//! creation time and a sidebar row of its own. Adding one can open an
//! existing folder, create a new folder (optionally `git init`), or clone a
//! repository.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::HostId;

/// One registered project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Project {
    /// Stable id.
    pub id: String,
    /// Host that owns the folder.
    pub host: HostId,
    /// Absolute, canonical folder path on the host.
    pub path: String,
    /// Display name; defaults to the folder name.
    pub name: String,
    /// When the project was added.
    pub created_at: DateTime<Utc>,
    /// Whether the folder is a git work tree.
    pub git: bool,
    /// The repository the folder is a checkout of, as `host/owner/repo`
    /// (`github.com/acme/api`; the host in lower case, the path too only on
    /// a forge that ignores its case), read from its `origin` remote (or
    /// its only remote) each time projects are listed. Clients group the
    /// same repository on several computers into one project by it
    /// (ADR-134). Absent for a folder with no remote, and from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub repo: Option<String>,
}

/// How to add a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectSource {
    /// Register a folder that already exists.
    Existing {
        /// Folder path; `~` expands to the host user's home.
        path: String,
    },
    /// Create `parent/name`, optionally running `git init` in it.
    NewFolder {
        /// Existing folder to create the project in; `~` expands.
        parent: String,
        /// New folder name (one path segment).
        name: String,
        /// Run `git init` in the new folder.
        #[serde(default)]
        git_init: bool,
    },
    /// Clone a repository into `parent/<name or repository name>`.
    Clone {
        /// Clone URL, or `owner/repo` for GitHub.
        url: String,
        /// Existing folder to clone into; `~` expands.
        parent: String,
        /// Folder name; defaults to the repository name.
        #[serde(default)]
        name: Option<String>,
    },
}

/// One child folder in a directory listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DirectoryEntry {
    /// Folder name.
    pub name: String,
    /// Absolute path.
    pub path: String,
    /// Whether it is a git work tree (has a `.git` entry).
    pub git: bool,
}

/// The folders inside one directory, for picking a project location.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DirectoryListing {
    /// Absolute path that was listed.
    pub path: String,
    /// Parent directory, when there is one.
    pub parent: Option<String>,
    /// The host user's home directory, for `~` display.
    pub home: String,
    /// Child folders, sorted by name; hidden folders are left out.
    pub entries: Vec<DirectoryEntry>,
    /// Whether the listed folder is itself a git work tree.
    pub git: bool,
}

/// Where `git clone` has got, as git itself reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CloneStage {
    /// Started; git has not reported anything yet.
    Connecting,
    /// The remote is enumerating, counting or compressing objects.
    Counting,
    /// Objects are downloading.
    Receiving,
    /// Downloaded objects are being indexed.
    Resolving,
    /// Files are being written into the folder.
    Checkout,
}

/// Whether a clone is still going and how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CloneState {
    /// git is running.
    Running,
    /// Cloned (or the folder already held this repository) and registered.
    Done,
    /// git failed or stalled; the partial folder was removed.
    Failed,
    /// Stopped on request; the partial folder was removed.
    Cancelled,
}

/// One clone the daemon runs in the background, with its latest progress.
///
/// Progress arrives as [`ProjectCloneEvent`] frames; a client that reconnects
/// reads the current list with `ListProjectClones`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectClone {
    /// Identifies this clone, for Cancel.
    pub clone_id: String,
    /// Host that runs the clone.
    pub host: HostId,
    /// Repository being cloned, without any credentials in the URL.
    pub url: String,
    /// Absolute folder the repository goes into.
    pub path: String,
    /// Running, done, failed or cancelled.
    pub state: CloneState,
    /// The current stage.
    pub stage: CloneStage,
    /// How far the current stage is, 0 to 100, when git says.
    pub stage_percent: Option<u8>,
    /// The whole clone, 0 to 100: receiving is most of it, then resolving
    /// and checkout. Absent until git reports a percentage.
    pub percent: Option<u8>,
    /// Bytes received so far, when git reports them.
    #[ts(type = "number | null")]
    pub received_bytes: Option<u64>,
    /// Download speed in bytes per second, when git reports it.
    #[ts(type = "number | null")]
    pub bytes_per_second: Option<u64>,
    /// git has printed nothing for a while; the speed is no longer current.
    #[serde(default)]
    pub stalled: bool,
    /// Why it failed.
    #[serde(default)]
    pub error: Option<crate::ProtoError>,
    /// The registered project, once the clone is done.
    #[serde(default)]
    pub project: Option<Project>,
    /// The folder already held this repository, so it was opened instead of cloned.
    #[serde(default)]
    pub reused: bool,
    /// When the clone started.
    pub started_at: DateTime<Utc>,
    /// When it ended.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    /// The id the client sent with `StartProjectClone`, echoed so the client
    /// that started it can tell its own clone from anyone else's. Absent when
    /// none was sent, and from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub submission_id: Option<String>,
}

/// A transient clone progress frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectCloneEvent {
    /// The clone's latest state.
    pub clone: ProjectClone,
}

/// Where cloned repositories go on a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectSettings {
    /// The folder rein clones repositories into (`<root>/<repository>`), absolute.
    pub managed_root: String,
    /// The root used when none is set: `~/rein`, absolute.
    pub default_managed_root: String,
}
