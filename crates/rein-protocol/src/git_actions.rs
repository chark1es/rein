//! Git actions for a thread: status, commit, push and the text written for
//! commit messages and pull requests.
//!
//! Everything reported here comes from `git` on the host that owns the thread
//! workspace. Paths are workspace-relative, as git prints them, and each list
//! is bounded: a repository with thousands of changes still answers quickly,
//! and the client shows the count beside the first [`MAX_GIT_PATHS`] paths.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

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
    /// Digest of every path and change kind in Git order when the list is cut.
    /// Older daemons omit it. File contents are not included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub digest: Option<String>,
}

impl GitChangeSet {
    /// Builds a set from every path, keeping the count and capping the list.
    pub fn new<I: IntoIterator<Item = String>>(paths: I) -> Self {
        Self::from_changes(paths.into_iter().map(|path| (b'?', path, None)))
    }

    /// Status letter, current path and any staged rename's previous path.
    pub fn from_changes<'a>(
        changes: impl IntoIterator<Item = (u8, String, Option<&'a [u8]>)>,
    ) -> Self {
        let mut changes = changes.into_iter().peekable();
        let shown: Vec<_> = changes.by_ref().take(MAX_GIT_PATHS).collect();
        let mut count = u32::try_from(shown.len()).unwrap_or(u32::MAX);
        let truncated = changes.peek().is_some();
        let digest = truncated.then(|| {
            let mut hash = blake3::Hasher::new();
            let mut add = |kind: u8, path: &str, previous: Option<&[u8]>| {
                // Git paths cannot contain NUL.
                hash.update(&[kind]);
                hash.update(path.as_bytes());
                hash.update(&[0]);
                hash.update(previous.unwrap_or_default());
                hash.update(&[0]);
            };
            for (kind, path, previous) in &shown {
                add(*kind, path, *previous);
            }
            for (kind, path, previous) in changes {
                add(kind, &path, previous);
                count = count.saturating_add(1);
            }
            hash.finalize().to_hex().to_string()
        });
        Self {
            count,
            paths: shown.into_iter().map(|(_, path, _)| path).collect(),
            truncated,
            digest,
        }
    }
}

/// The state of a thread workspace as `git` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitThreadStatus {
    /// A persistent checkout lock. Show this status read-only until refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub index_lock: Option<String>,
    /// The full commit at confirmation, empty on an unborn branch. Absent on older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub head_commit: Option<String>,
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
    /// Where a push of the checked-out branch goes, resolved once by the
    /// daemon: the remote, its effective push URL, the forge repository that
    /// URL names, the same-name remote branch and that remote's default
    /// branch. `None` with a detached `HEAD` or no remote a push would choose.
    ///
    /// Everything a one-click chain decides (what to offer, whether to ask
    /// before pushing the default branch, the pull request's repository and
    /// base, the pin on every write) comes from this one record, never from
    /// the branch's tracking upstream or a separately detected remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub push_target: Option<GitPushTarget>,
    /// How many git remotes the workspace has, so a client can tell "no
    /// remote" from "several and none chosen" when `push_target` is `None`.
    /// A daemon older than the field sends nothing.
    #[serde(default)]
    #[ts(optional, type = "number | null")]
    pub remote_count: Option<u32>,
    /// Renames among the staged changes, whose old names `staged` does not
    /// list: a commit of chosen paths names both, or it would record half a
    /// rename. A daemon older than the field sends nothing, and a client then
    /// offers no choice of files.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<GitRename>>")]
    pub staged_renames: Vec<GitRename>,
    /// This daemon serves `GitFetch` and `GitPull`. Absent (false) from an
    /// older one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub can_pull: bool,
    /// A free name for a new branch, from the thread's title and the branch
    /// prefix in Settings, when the checked-out branch is (or may be) the
    /// push remote's default branch. Its presence says this daemon serves
    /// `GitCreateBranch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub suggested_branch: Option<String>,
    /// The thread's worktree is gone (ADR-264); every other field is empty
    /// then. Its presence says this daemon serves `RestoreWorktree`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub missing_worktree: Option<MissingWorktree>,
    /// The thread's worktree holds a fork's code, and its hooks, submodules
    /// and project setup have not run (ADR-266). It says this daemon serves
    /// `SetUpWorktree`; absent (false) otherwise, and from an older one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub setup_held: bool,
}

/// A worktree rein made for a thread, whose folder was removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MissingWorktree {
    /// Where it was, and where it is checked out again.
    pub path: String,
    /// The branch it was on, when rein knows it.
    pub branch: Option<String>,
    /// Whether it can be checked out again.
    pub restore: WorktreeRestore,
    /// Checking it out again was cut short, and what is there may hold somebody's
    /// files, so rein neither goes on in it nor deletes it: the person chooses.
    /// `restore` is `Blocked` then, for a client that does not know this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub interrupted: Option<InterruptedWorktree>,
}

/// What a checkout that was cut short left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InterruptedWorktree {
    /// Which checkout this is about, for `RestoreWorktree` to use it as it is and
    /// for `ClearWorktrees` to remove it. Opaque.
    pub identity: String,
    /// What a look found in it, as the end of a sentence without its full stop.
    pub reason: String,
}

/// Whether a removed worktree can be checked out again, as git says now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorktreeRestore {
    /// The next message, or `RestoreWorktree`, brings it back.
    Ready,
    /// The branch was deleted.
    BranchGone {
        /// The last commit the thread had there, when the repository still
        /// holds it: `RestoreWorktree` can make the branch again from it.
        commit: Option<String>,
    },
    /// The branch is checked out somewhere else, and stays there.
    BranchInUse {
        /// That checkout.
        path: String,
    },
    /// Something else is in the way.
    Blocked {
        /// What, as the end of a sentence without its full stop.
        reason: String,
    },
}

/// One staged rename.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitRename {
    /// The path in `HEAD`.
    pub from: String,
    /// The path now, as `staged` lists it.
    pub to: String,
}

/// This machine's Labs switch for git actions.
///
/// **Open fork pull requests in the main project** is off until the person
/// turns it on in Settings → Labs. While it is off, a status names no fork
/// candidates, every pull request opens on the repository the branch is
/// pushed to, and the daemon refuses a pinned open on any other repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitSettings {
    /// Whether Settings → Labs → **Open fork pull requests in the main
    /// project** is on for this machine.
    #[serde(default)]
    pub fork_prs: bool,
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
    /// The full commit at confirmation, empty on an unborn branch. Absent on older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub head_commit: Option<String>,
    /// The branch that must be checked out.
    pub branch: String,
    /// The remote a push must go to; `None` when the chain does not push, so
    /// a commit-only chain is not refused over a remote it never uses.
    #[serde(default)]
    pub push_remote: Option<String>,
    /// That remote's effective push URL (credentials redacted) as the chain
    /// saw it. A `pushurl` or `insteadOf` changed since is refused too: the
    /// same remote name can name another repository.
    #[serde(default)]
    pub push_url: Option<String>,
    /// The remote's effective fetch URL (`insteadOf` applied),
    /// redacted like `push_url`, where it differs from the push URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fetch_url: Option<String>,
    /// The repository the chain's pull request opens on, as the chain saw
    /// it: the forge-confirmed parent of the push repository in a fork, else
    /// the push repository. A pinned open on a parent is refused unless the
    /// forge still names it the push repository's parent and a remote still
    /// fetches it, so a changed upstream never sends the request somewhere
    /// else. A client older than the field sends nothing and the request
    /// opens on the push repository, as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub base_repo: Option<crate::forge::ForgeRepoRef>,
}

/// A remote that may hold a fork's main project: its fetch URL names a
/// different repository on the push repository's forge and host.
///
/// Local configuration only nominates. A remote named `upstream` can point at
/// an unrelated project, and a branch's remote can be a collaborator's fork,
/// so the git button opens a pull request on a candidate only when the forge
/// confirms that it is the push repository's parent (`ForgeRepoInfo`).
/// Without that confirmation the request opens on the push repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitPrCandidate {
    /// The remote whose fetch URL names `repo`.
    pub remote: String,
    /// The repository the fetch URL names.
    pub repo: crate::forge::ForgeRepoRef,
    /// The remote's default branch as the workspace knows it, from
    /// `<remote>/HEAD` (then `<remote>/main` or `<remote>/master`).
    pub default_branch: Option<String>,
    /// Commits on `HEAD` that `<remote>/<default_branch>` lacks; `None`
    /// without a default branch or a local copy of it.
    #[ts(type = "number | null")]
    pub ahead_of_default: Option<u32>,
}

/// Where a push of the checked-out branch goes, as the daemon resolved it.
///
/// The push itself names `refs/heads/<branch>:refs/heads/<branch>` on
/// `remote`, so the branch lands on the same-name branch there; `ahead` and
/// `behind` are counted against that branch, not the tracking upstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitPushTarget {
    /// The remote a push goes to (`origin`, else the branch's remote, else
    /// the only remote).
    pub remote: String,
    /// The remote's effective push URL (`pushurl` and `insteadOf` applied),
    /// with any credentials redacted.
    pub url: String,
    /// The remote's effective fetch URL (`insteadOf` applied),
    /// redacted like `push_url`, where it differs from the push URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fetch_url: Option<String>,
    /// The forge repository that URL names, when it is a supported forge.
    /// The branch is published here and nowhere else; a pull request from a
    /// chain opens here too, unless the forge confirms that one of
    /// `pr_candidates` is the main project this repository was forked from.
    #[serde(default)]
    pub repo: Option<crate::forge::ForgeRepoRef>,
    /// The branch pushed; it lands on the same name on `remote`.
    pub branch: String,
    /// Whether `<remote>/<branch>` is known locally (the branch was pushed).
    pub remote_branch_exists: bool,
    /// Commits on `HEAD` that `<remote>/<branch>` lacks; 0 when it is missing.
    #[ts(type = "number")]
    pub ahead: u32,
    /// Commits on `<remote>/<branch>` that `HEAD` lacks; 0 when it is missing.
    #[ts(type = "number")]
    pub behind: u32,
    /// The remote's default branch, from `<remote>/HEAD` (then `<remote>/main`
    /// or `<remote>/master`). `None` when the remote names none: the pull
    /// request's base is then the person's call.
    pub default_branch: Option<String>,
    /// Commits on `HEAD` that `<remote>/<default>` lacks. `None` on the
    /// default branch itself or without a default branch.
    #[ts(type = "number | null")]
    pub ahead_of_default: Option<u32>,
    /// The remote fetches and pushes to different forge repositories.
    /// Create PR may push first, even with fork routing off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub fetches_elsewhere: bool,
    /// With fork routing enabled, the remote-tracking refs may describe
    /// the fetch repository, so `remote_branch_exists`, `ahead`, `behind`,
    /// `default_branch` and `ahead_of_default` say nothing about the push
    /// repository: a client treats them as unknown and lets the daemon's push
    /// probe decide, never reads them as "behind".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub counts_unknown: bool,
    /// Remotes that may hold the main project `repo` was forked from (see
    /// [`GitPrCandidate`]), the push remote first. Read offline from git;
    /// one becomes a pull request's base only once the forge confirms it is
    /// `repo`'s parent. Empty for a forge rein does not open cross-repository
    /// requests on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<GitPrCandidate>>")]
    pub pr_candidates: Vec<GitPrCandidate>,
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
    /// The push landed but its status could not be refreshed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub status_unavailable: bool,
    /// Fresh status after the push.
    pub status: GitThreadStatus,
}
