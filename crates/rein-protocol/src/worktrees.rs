//! Tracked git worktrees (subagent isolation, thread workspaces, harness-made).
//!
//! rein creates worktrees for isolated subagents, and threads (or the harness
//! CLIs under them) work in or create others. These types describe what the
//! daemon knows about each one so Settings can show what is in use, what is
//! settled, and let the owner clear the leftovers.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{SubagentId, ThreadId};

/// Who created a tracked worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeOrigin {
    /// rein created it for a worktree-isolated subagent and owns its directory
    /// and its `rein/sa-*` branch.
    Subagent,
    /// A thread's (or subagent child's) workspace is a linked worktree: one
    /// rein created for a thread that asked for a new checkout, or one it did
    /// not create (an editor's).
    Thread,
    /// A linked worktree of a thread's repository that the agent or its
    /// harness-native subagents created or touched during a turn.
    Harness,
}

/// Whether anything is using a tracked worktree right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    /// In use: its subagent has not finished, or a thread that accessed it is
    /// working.
    Active,
    /// Work finished and nothing running uses it.
    Settled,
    /// An owned subagent worktree whose subagent is finished but whose
    /// directory is still on disk (cleanup failed or the daemon restarted
    /// mid-run).
    Orphaned,
}

/// One thread (or subagent child) that used a worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorktreeAccess {
    /// The thread that used the worktree.
    pub thread_id: ThreadId,
    /// The thread's title; empty when the thread no longer exists.
    pub title: String,
    /// Set when the thread is a subagent child.
    pub subagent_id: Option<SubagentId>,
    /// Whether the thread is busy (running, queued, scheduled, awaiting
    /// approval, or pinned in Working).
    pub working: bool,
    /// When the daemon last saw this thread use the worktree.
    pub last_seen: DateTime<Utc>,
}

/// One worktree rein tracks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TrackedWorktree {
    /// Absolute worktree path; the stable key.
    pub path: String,
    /// Path of the repository's main worktree.
    pub repo: String,
    /// Checked-out branch, when known.
    pub branch: Option<String>,
    /// Who created it.
    pub origin: WorktreeOrigin,
    /// Whether anything is using it.
    pub status: WorktreeStatus,
    /// Whether the directory is on disk.
    pub exists: bool,
    /// Uncommitted changes; `None` when the directory is missing or git failed.
    pub dirty: Option<bool>,
    /// rein created it, so clearing may delete its `rein/sa-*` branch.
    pub owned: bool,
    /// The subagent that owns it, for `subagent` origin.
    pub subagent_id: Option<SubagentId>,
    /// The subagent's task, for owned entries.
    pub task: Option<String>,
    /// Threads that used it.
    pub accessed_by: Vec<WorktreeAccess>,
    /// When the daemon first saw it.
    pub first_seen: DateTime<Utc>,
    /// When the daemon last saw it in use.
    pub last_seen: DateTime<Utc>,
    /// Which checkout this row is about, for
    /// [`crate::ClientRequest::ClearWorktrees`] to name: another one can take
    /// its path. Opaque. `None` when the daemon could not tell, or is older.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub identity: Option<String>,
}

/// This machine's worktree settings.
///
/// Read and written by the daemon that would create the worktree, so the
/// location is a path on that machine. Existing worktrees are never moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorktreeSettings {
    /// Where new worktrees go: an absolute path or a `~` path. Empty uses
    /// `<data_dir>/worktrees`.
    #[serde(default)]
    pub location: Option<String>,
    /// Prefix for daemon-generated branch names. Empty adds no prefix; the
    /// trailing slash is optional. Defaults to `rein/` when the field is
    /// absent, while an explicit empty string is kept.
    #[serde(default = "default_branch_prefix")]
    pub branch_prefix: String,
    /// Semantic prefixes and custom naming rules (ADR-280). A daemon always
    /// answers with it; one that leaves it out is older. A save that leaves
    /// it out keeps what is stored, so an older app never clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub naming: Option<crate::BranchNaming>,
    /// The automatic cleanup (ADR-267). A daemon that has it always sends it,
    /// so its absence says an older daemon; a save without it, from an older
    /// app, keeps what is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cleanup: Option<WorktreeCleanup>,
}

impl Default for WorktreeSettings {
    fn default() -> Self {
        Self {
            location: None,
            branch_prefix: default_branch_prefix(),
            naming: None,
            cleanup: Some(WorktreeCleanup::default()),
        }
    }
}

/// Whether rein removes finished thread worktrees by itself (ADR-267).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorktreeCleanup {
    /// Days a worktree's threads must have been settled and unused before it
    /// is removed, 1 to [`MAX_CLEANUP_DAYS`]. `None`, the default, is off.
    #[serde(default)]
    pub after_days: Option<u16>,
}

/// The longest the automatic cleanup can wait, in days.
pub const MAX_CLEANUP_DAYS: u16 = 365;

/// What the automatic cleanup removed, and what its last check left in place
/// (ADR-267).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorktreeCleanupReport {
    /// When the last check ended; `None` before the first one.
    #[serde(default)]
    pub checked_at: Option<DateTime<Utc>>,
    /// The latest removals, newest first, from earlier checks too.
    #[serde(default)]
    pub removed: Vec<CleanedWorktree>,
    /// The worktrees rein made that the last check kept, with the reasons.
    #[serde(default)]
    pub kept: Vec<KeptWorktree>,
}

/// One worktree the automatic cleanup removed. Its branch is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CleanedWorktree {
    /// Where the checkout was.
    pub path: String,
    /// The branch that was checked out there.
    pub branch: String,
    /// The title of the thread that worked there.
    pub title: String,
    /// When it was removed.
    pub removed_at: DateTime<Utc>,
}

/// One worktree the automatic cleanup kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct KeptWorktree {
    /// Absolute worktree path.
    pub path: String,
    /// Checked-out branch, when known.
    pub branch: Option<String>,
    /// The title of the thread that decided it; empty when none did.
    pub title: String,
    /// Why it stays.
    pub reason: WorktreeKept,
    /// What git or the forge said, in English, when that is the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub detail: Option<String>,
}

/// Why the automatic cleanup kept a worktree. A client shows `detail`, or a
/// general text, for a reason it does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeKept {
    /// A thread that works there is not settled.
    NotSettled,
    /// A thread that works there is pinned.
    Pinned,
    /// A thread that works there is running, queued, snoozed, moving to
    /// another computer, or waiting on something that wakes it.
    Busy,
    /// A scheduled task runs there.
    Scheduled,
    /// A thread that works there was used less than the chosen days ago.
    UsedRecently,
    /// Its thread was deleted, so nothing could bring the worktree back.
    ThreadDeleted,
    /// rein could not prove it can check the worktree out again.
    NotRestorable,
    /// The folder is, or holds, one of the person's projects.
    Project,
    /// Its last commit is not in the remote's default branch, nor the head of
    /// a merged pull request linked to its threads; or a linked one is still
    /// open, which `detail` then names.
    NotMerged,
    /// A linked pull request could not be read.
    MergeUnknown,
    /// A check before the removal refused it; `detail` says which.
    Refused,
}

fn default_branch_prefix() -> String {
    DEFAULT_BRANCH_PREFIX.to_owned()
}

/// The built-in prefix for daemon-generated thread branches.
pub const DEFAULT_BRANCH_PREFIX: &str = "rein/";

/// A worktree a clear request left in place, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkippedWorktree {
    /// Absolute worktree path.
    pub path: String,
    /// Human-readable reason.
    pub reason: String,
    /// The [`TrackedWorktree::identity`] of the checkout the reason is about,
    /// to be sent back with a request to remove it anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub identity: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_without_the_cleanup_say_nothing_about_it() {
        let old: WorktreeSettings =
            serde_json::from_str(r#"{"location":null,"branch_prefix":"rein/"}"#).expect("old");
        assert_eq!(old.cleanup, None);
        assert_eq!(
            serde_json::to_value(&old).expect("json"),
            serde_json::json!({"location": null, "branch_prefix": "rein/"})
        );
        assert_eq!(
            serde_json::to_value(WorktreeSettings::default()).expect("json")["cleanup"],
            serde_json::json!({"after_days": null})
        );
    }
}
