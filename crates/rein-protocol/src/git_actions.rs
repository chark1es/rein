//! Git actions for a thread: status, commit, push and the text written for
//! commit messages and pull requests.
//!
//! Everything reported here comes from `git` on the host that owns the thread
//! workspace. Paths are workspace-relative, as git prints them, and each list
//! is bounded: a repository with thousands of changes still answers quickly,
//! and the client shows the count beside the first [`MAX_GIT_PATHS`] paths.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Most paths one change set carries.
///
/// `count` stays exact; only the paths are capped, so a large repository never
/// makes a status response unbounded.
pub const MAX_GIT_PATHS: usize = 100;

/// One kind of in-progress git operation that blocks a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GitOperation {
    /// A rebase (`rebase-merge` or `rebase-apply`).
    Rebase,
    /// A merge waiting for its commit.
    Merge,
    /// A cherry-pick waiting for its commit.
    CherryPick,
}

impl GitOperation {
    /// A lowercase label for messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
        }
    }
}

/// A bounded list of workspace-relative paths.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitChangeSet {
    /// Exact number of changes.
    #[ts(type = "number")]
    pub count: u32,
    /// The first [`MAX_GIT_PATHS`] paths, sorted as git prints them.
    pub paths: Vec<String>,
    /// Whether `paths` stops before `count`.
    pub truncated: bool,
}

impl GitChangeSet {
    /// Builds a set from every path, keeping the count and capping the list.
    pub fn new<I: IntoIterator<Item = String>>(paths: I) -> Self {
        let all: Vec<String> = paths.into_iter().collect();
        let count = u32::try_from(all.len()).unwrap_or(u32::MAX);
        let truncated = all.len() > MAX_GIT_PATHS;
        Self {
            count,
            paths: all.into_iter().take(MAX_GIT_PATHS).collect(),
            truncated,
        }
    }
}

/// The state of a thread workspace as `git` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitThreadStatus {
    /// Checked-out branch; `None` for a detached `HEAD`.
    pub branch: Option<String>,
    /// Upstream branch (`origin/main`), when the branch has one.
    pub upstream: Option<String>,
    /// Commits on the branch that the upstream lacks.
    #[ts(type = "number")]
    pub ahead: u32,
    /// Commits on the upstream that the branch lacks.
    #[ts(type = "number")]
    pub behind: u32,
    /// Changes already in the index.
    pub staged: GitChangeSet,
    /// Tracked changes not in the index.
    pub unstaged: GitChangeSet,
    /// Files git does not track and is not told to ignore.
    pub untracked: GitChangeSet,
    /// A rebase, merge or cherry-pick in progress, which blocks a commit.
    pub operation: Option<GitOperation>,
    /// The branch a pull request should target by default.
    pub default_branch: Option<String>,
    /// Commits on `HEAD` that the default branch lacks, counted against
    /// `origin/<default>` when it exists and the local branch otherwise.
    ///
    /// `None` when there is no default branch, no branch is checked out, the
    /// checked-out branch is the default branch, or the count could not be
    /// read. Unlike `ahead`, it does not need an
    /// upstream, so a branch that was never pushed still says whether it has
    /// anything a pull request could carry. A daemon older than the field
    /// sends nothing, which reads as `None`.
    #[serde(default)]
    #[ts(optional, type = "number | null")]
    pub ahead_of_default: Option<u32>,
    /// The remote a push from this workspace would publish to, chosen the
    /// way the push itself chooses it (`origin`, else the branch's remote,
    /// else the only remote). `None` when there is no remote, several and
    /// none of them is `origin`, or no branch is checked out. A daemon older than the field sends nothing,
    /// which a client reads as "unknown", not as "no remote".
    #[serde(default)]
    #[ts(optional, type = "string | null")]
    pub push_remote: Option<String>,
    /// How many git remotes the workspace has, so a client can tell "no
    /// remote" from "several and none chosen" when `push_remote` is `None`.
    /// A daemon older than the field sends nothing.
    #[serde(default)]
    #[ts(optional, type = "number | null")]
    pub remote_count: Option<u32>,
}

/// The branch and remote a git chain was decided from, pinned for every write
/// in it.
///
/// A client that decides "commit, push and open a pull request" from one
/// status sends this with each write. The daemon refuses the write, before it
/// changes anything, when the workspace no longer matches: another branch is
/// checked out, or a push would go to a different remote. One rule covers
/// every way the workspace can move under a running chain (an agent switching
/// branches, a terminal, a changed upstream) without each step guarding its
/// own case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitTarget {
    /// The branch that must be checked out.
    pub branch: String,
    /// The remote a push must go to; `None` when the chain does not push.
    #[serde(default)]
    pub push_remote: Option<String>,
}

impl GitThreadStatus {
    /// Whether any staged, unstaged or untracked path exists.
    pub fn is_dirty(&self) -> bool {
        self.staged.count > 0 || self.unstaged.count > 0 || self.untracked.count > 0
    }
}

/// What a commit produced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitCommitResult {
    /// Full commit id.
    pub commit: String,
    /// Short id, as `git rev-parse --short` prints it.
    pub short_commit: String,
    /// First line of the commit message git recorded.
    pub subject: String,
    /// Fresh status after the commit.
    pub status: GitThreadStatus,
}

/// What a push produced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitPushResult {
    /// Branch that was pushed.
    pub branch: String,
    /// The remote branch this push updated (`origin/main`).
    ///
    /// This is the push target, not the branch's tracking upstream: the
    /// upstream changes only when the request asked to set it.
    ///
    /// It travels as `upstream`, the key protocol version 1 has always used,
    /// so a client built before the rename keeps reading it and a newer client
    /// still parses a reply from an older daemon. [`Self::remote_branch`] is
    /// the honest name for what the value is.
    #[serde(rename = "upstream")]
    #[ts(rename = "upstream")]
    pub remote_branch: String,
    /// Fresh status after the push.
    pub status: GitThreadStatus,
}
