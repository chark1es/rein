//! How rein names the branches it makes for new worktrees (ADR-262).
//!
//! The fixed prefix lives in [`crate::WorktreeSettings::branch_prefix`]. These
//! settings go beyond it: a prefix that says what the work is (`fix/…`,
//! `feat/…`), and the person's own naming rules.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// What the front of a generated branch name says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BranchPrefixStyle {
    /// Always [`crate::WorktreeSettings::branch_prefix`] (the default).
    #[default]
    Fixed,
    /// The kind of work the first prompt asks for, one of
    /// [`SEMANTIC_BRANCH_TYPES`], instead of the fixed prefix.
    Semantic,
}

/// The prefixes [`BranchPrefixStyle::Semantic`] picks from: the Conventional
/// Commits types people put on branches.
pub const SEMANTIC_BRANCH_TYPES: [&str; 8] = [
    "feat", "fix", "docs", "refactor", "perf", "test", "build", "chore",
];

/// The longest custom naming instructions, in characters.
pub const MAX_BRANCH_INSTRUCTIONS: usize = 1_000;

/// This machine's choices for generated branch names, beyond the prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BranchNaming {
    /// Fixed or semantic prefix.
    #[serde(default)]
    pub style: BranchPrefixStyle,
    /// The person's own naming rules, such as "start with the ticket number".
    /// With any set, the model that writes commit messages names the branch
    /// from the first prompt; empty never asks a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub instructions: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_object_is_the_fixed_prefix_and_no_model() {
        let naming: BranchNaming = serde_json::from_str("{}").unwrap();
        assert_eq!(naming, BranchNaming::default());
        assert_eq!(naming.style, BranchPrefixStyle::Fixed);
        assert_eq!(
            serde_json::to_value(BranchPrefixStyle::Semantic).unwrap(),
            "semantic"
        );
    }
}
