//! Dependent pull requests: a stack, where each one merges into the branch of
//! the one below it.
//!
//! [`ForgePrStack`] is one fresh read of the open pull requests around one of
//! them. Both writes, a restack and a merge of the bottom layers, send back a
//! [`ForgeStackPin`] for every layer they act on. The daemon reads the stack
//! again and changes nothing unless each pin still holds, so a person never
//! rewrites or merges a commit they did not see.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::forge::ForgeRepoRef;

/// One open pull request of a stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeStackLayer {
    /// PR number.
    pub number: u32,
    /// Title.
    pub title: String,
    /// Whether it is a draft.
    pub draft: bool,
    /// Its own branch.
    pub head_branch: String,
    /// The full commit its branch ends at.
    pub head_sha: String,
    /// The branch it merges into now.
    pub base_branch: String,
    /// The layer below it. `None` for the bottom one.
    pub parent: Option<u32>,
    /// How many layers are below it.
    pub depth: u32,
    /// Its base has commits it does not. `None` when the forge did not say.
    pub behind: Option<bool>,
}

/// The stack one pull request belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrStack {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// The pull request the stack was read for.
    pub number: u32,
    /// The branch the whole stack lands on.
    pub base_branch: String,
    /// Every layer, each one after the layer below it. A pull request nothing
    /// depends on, and that depends on none, is a stack of one.
    pub layers: Vec<ForgeStackLayer>,
    /// Set when the bottom layer still points at the branch of a pull request
    /// that is already merged. A restack moves it onto `base_branch`.
    pub merged_base: Option<u32>,
    /// Every open pull request was read. A stack that may miss a layer is
    /// shown, but not changed.
    pub complete: bool,
}

/// One layer as the person saw it when they confirmed a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeStackPin {
    /// PR number.
    pub number: u32,
    /// [`ForgeStackLayer::head_sha`].
    pub head_sha: String,
    /// [`ForgeStackLayer::base_branch`].
    pub base_branch: String,
}

/// A change to a stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeStackAction {
    /// Rebase every layer onto the one below it.
    Restack,
    /// Merge the bottom layers, in order.
    Merge,
}

/// What happened to one layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeStackStepStatus {
    /// Rebased or merged.
    Done,
    /// It was already in place.
    Unchanged,
    /// It was refused and is as it was.
    Failed,
    /// The change was sent and nobody knows whether it arrived. Look at the
    /// pull request before trying again.
    Unconfirmed,
    /// An earlier layer stopped the change before it got here.
    NotStarted,
}

/// One layer of a [`ForgeStackOutcome`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeStackStep {
    /// PR number.
    pub number: u32,
    /// What happened to it.
    pub status: ForgeStackStepStatus,
    /// The commit its branch ends at after a restack, or the commit a merge
    /// put on the base branch, when known.
    pub commit: Option<String>,
    /// Why it did not succeed.
    pub message: Option<String>,
}

/// What a stack change did, layer by layer.
///
/// It is only sent once something was changed, or may have been. A change that
/// was refused before that is an error instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeStackOutcome {
    /// The change.
    pub action: ForgeStackAction,
    /// Every step is done or was already in place, with nothing left to do.
    pub complete: bool,
    /// Every layer the change covered, bottom first.
    pub steps: Vec<ForgeStackStep>,
    /// What still needs a person although the steps themselves succeeded.
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outcome_keeps_its_wire_shape() {
        let outcome = ForgeStackOutcome {
            action: ForgeStackAction::Merge,
            complete: false,
            steps: vec![ForgeStackStep {
                number: 7,
                status: ForgeStackStepStatus::NotStarted,
                commit: None,
                message: None,
            }],
            warnings: Vec::new(),
        };
        let wire = r#"{"action":"merge","complete":false,"steps":[{"number":7,"status":"not_started","commit":null,"message":null}],"warnings":[]}"#;
        assert_eq!(serde_json::to_string(&outcome).unwrap(), wire);
        assert_eq!(
            serde_json::from_str::<ForgeStackOutcome>(wire).unwrap(),
            outcome
        );
    }
}
