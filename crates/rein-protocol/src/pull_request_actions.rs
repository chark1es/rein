//! What a person can do to a pull request from its page: merge it, close it,
//! bring its branch up to date and the rest of its lifecycle.
//!
//! [`ForgePrLifecycle`] is one fresh read that names exactly the actions the
//! account can take now. The page draws only those, so a control never leads
//! to a refusal the forge had already announced. The daemon reads it again
//! before it acts, because the pull request may have moved on since.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::forge::ForgeRepoRef;

/// How a pull request's commits land on its base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeLifecycleMergeMethod {
    /// A merge commit.
    Merge,
    /// One squashed commit.
    Squash,
    /// The commits themselves, on top of the base branch.
    Rebase,
}

/// How a pull request's branch takes in the newest base commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeUpdateMethod {
    /// Merges the base branch into it.
    Merge,
    /// Rebases it onto the base branch, which rewrites its commits.
    Rebase,
}

/// One lifecycle action, without its options.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgePrActionKind {
    /// Merge now.
    Merge,
    /// Merge once the requirements are met.
    EnableAutoMerge,
    /// Cancel a merge that waits for the requirements.
    DisableAutoMerge,
    /// Put it in the merge queue (GitHub) or merge train (GitLab).
    JoinMergeQueue,
    /// Take it out of the merge queue or merge train.
    LeaveMergeQueue,
    /// Mark a draft ready for review.
    MarkReady,
    /// Turn it back into a draft.
    ConvertToDraft,
    /// Close it without merging.
    Close,
    /// Open a closed one again.
    Reopen,
    /// Bring its branch up to date with the base branch.
    UpdateBranch,
    /// Delete its source branch.
    DeleteBranch,
    /// Open a pull request that reverts it.
    Revert,
    /// Allow the workflow runs that wait for a maintainer.
    ApproveWorkflows,
}

impl ForgePrActionKind {
    /// Whether the action is decided from the code at the head commit, so a
    /// newer push has to stop it.
    pub fn acts_on_head(self) -> bool {
        match self {
            Self::Merge
            | Self::EnableAutoMerge
            | Self::JoinMergeQueue
            | Self::UpdateBranch
            | Self::DeleteBranch
            | Self::ApproveWorkflows => true,
            Self::DisableAutoMerge
            | Self::LeaveMergeQueue
            | Self::MarkReady
            | Self::ConvertToDraft
            | Self::Close
            | Self::Reopen
            | Self::Revert => false,
        }
    }
}

/// One lifecycle action to perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ForgePrLifecycleAction {
    /// Merge now.
    Merge {
        /// One of [`ForgePrLifecycle::merge_methods`].
        method: ForgeLifecycleMergeMethod,
    },
    /// Merge once the requirements are met.
    EnableAutoMerge {
        /// One of [`ForgePrLifecycle::merge_methods`]. `None` where a merge
        /// queue decides it.
        method: Option<ForgeLifecycleMergeMethod>,
    },
    /// Cancel a merge that waits for the requirements.
    DisableAutoMerge,
    /// Put it in the merge queue or merge train.
    JoinMergeQueue,
    /// Take it out of the merge queue or merge train.
    LeaveMergeQueue,
    /// Mark a draft ready for review.
    MarkReady,
    /// Turn it back into a draft.
    ConvertToDraft,
    /// Close it without merging.
    Close,
    /// Open a closed one again.
    Reopen,
    /// Bring its branch up to date with the base branch.
    UpdateBranch {
        /// One of [`ForgePrLifecycle::update_methods`].
        method: ForgeUpdateMethod,
    },
    /// Delete its source branch.
    DeleteBranch,
    /// Open a pull request that reverts it.
    Revert,
    /// Allow the workflow runs that wait for a maintainer.
    ApproveWorkflows,
}

impl ForgePrLifecycleAction {
    /// The action without its options.
    pub fn kind(self) -> ForgePrActionKind {
        match self {
            Self::Merge { .. } => ForgePrActionKind::Merge,
            Self::EnableAutoMerge { .. } => ForgePrActionKind::EnableAutoMerge,
            Self::DisableAutoMerge => ForgePrActionKind::DisableAutoMerge,
            Self::JoinMergeQueue => ForgePrActionKind::JoinMergeQueue,
            Self::LeaveMergeQueue => ForgePrActionKind::LeaveMergeQueue,
            Self::MarkReady => ForgePrActionKind::MarkReady,
            Self::ConvertToDraft => ForgePrActionKind::ConvertToDraft,
            Self::Close => ForgePrActionKind::Close,
            Self::Reopen => ForgePrActionKind::Reopen,
            Self::UpdateBranch { .. } => ForgePrActionKind::UpdateBranch,
            Self::DeleteBranch => ForgePrActionKind::DeleteBranch,
            Self::Revert => ForgePrActionKind::Revert,
            Self::ApproveWorkflows => ForgePrActionKind::ApproveWorkflows,
        }
    }
}

/// Why an account that may merge cannot do it yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMergeBlock {
    /// It is a draft.
    Draft,
    /// It conflicts with the base branch.
    Conflicts,
    /// Its branch must take in the newest base commits first.
    Behind,
    /// An approval is missing.
    Reviews,
    /// Required checks have not passed.
    Checks,
    /// Review discussions are unresolved.
    Discussions,
    /// Another rule of the base branch, or one the forge does not name.
    Rules,
    /// The forge is still working it out. Ask again in a moment.
    Checking,
}

/// A merge that waits for the requirements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeAutoMerge {
    /// How it will merge, when the forge says.
    pub method: Option<ForgeLifecycleMergeMethod>,
}

/// The merge queue or merge train of the base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeMergeQueue {
    /// The pull request is in it.
    pub queued: bool,
    /// Its place, counted from 1, when the forge says.
    pub position: Option<u32>,
}

/// What can be done to one pull request now, by the account that read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrLifecycle {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The full head commit this was read at. An action sends it back.
    pub head_sha: String,
    /// Every action that works now, and no other.
    pub actions: Vec<ForgePrActionKind>,
    /// Merge methods the repository allows.
    pub merge_methods: Vec<ForgeLifecycleMergeMethod>,
    /// The method to preselect: the repository's or the account's default.
    pub default_merge_method: Option<ForgeLifecycleMergeMethod>,
    /// Set when the account may merge but the pull request is not ready.
    pub merge_blocked: Option<ForgeMergeBlock>,
    /// Ways to bring the branch up to date.
    pub update_methods: Vec<ForgeUpdateMethod>,
    /// Set while a merge waits for the requirements.
    pub auto_merge: Option<ForgeAutoMerge>,
    /// Set when the base branch merges through a queue.
    pub merge_queue: Option<ForgeMergeQueue>,
    /// Names of the workflow runs [`ForgePrActionKind::ApproveWorkflows`]
    /// would allow.
    pub held_workflows: Vec<String>,
}

/// A pull request an action opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeOpenedPr {
    /// PR number.
    pub number: u32,
    /// Browser URL.
    pub web_url: String,
}

/// What an action did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrActionOutcome {
    /// The action.
    pub action: ForgePrActionKind,
    /// The commit a merge put on the base branch, when the forge reports it.
    pub commit: Option<String>,
    /// The pull request a revert opened.
    pub opened: Option<ForgeOpenedPr>,
    /// The forge accepted the action and is still carrying it out.
    pub in_progress: bool,
}

impl ForgePrActionOutcome {
    /// An action that is done and has nothing more to report.
    pub fn done(action: ForgePrActionKind) -> Self {
        Self {
            action,
            commit: None,
            opened: None,
            in_progress: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_keeps_its_wire_shape() {
        for (action, wire) in [
            (
                ForgePrLifecycleAction::Merge {
                    method: ForgeLifecycleMergeMethod::Squash,
                },
                r#"{"type":"merge","method":"squash"}"#,
            ),
            (
                ForgePrLifecycleAction::EnableAutoMerge { method: None },
                r#"{"type":"enable_auto_merge","method":null}"#,
            ),
            (
                ForgePrLifecycleAction::UpdateBranch {
                    method: ForgeUpdateMethod::Rebase,
                },
                r#"{"type":"update_branch","method":"rebase"}"#,
            ),
            (
                ForgePrLifecycleAction::LeaveMergeQueue,
                r#"{"type":"leave_merge_queue"}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&action).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<ForgePrLifecycleAction>(wire).unwrap(),
                action
            );
        }
    }
}
