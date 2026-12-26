//! Pull request writes and CI logs an agent asks for.
//!
//! These types stay inside the daemon: they are not part of the wire protocol.
//! Every operation that acts on the code someone read (an approval, a merge)
//! names the head commit it was decided from, and is refused when the pull
//! request has moved on.

use rein_protocol::{ForgeCheckStatus, ForgeDiffSide, ForgeKind};

use crate::error::{ForgeError, Result};

/// A change to a pull request's title or description. `None` keeps the field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrEdit {
    /// New title.
    pub title: Option<String>,
    /// New description. An empty string clears it.
    pub body: Option<String>,
}

/// What a review decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewVerdict {
    /// Feedback without a decision.
    Comment,
    /// Approves the reviewed commit.
    Approve,
    /// Asks for changes before the merge.
    RequestChanges,
}

/// One comment anchored to a line of the reviewed diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLineComment {
    /// File, relative to the repository root.
    pub path: String,
    /// Line in the file, on `side`. The last line of a range.
    pub line: u32,
    /// First line of a range, when the comment covers several lines.
    pub start_line: Option<u32>,
    /// `Left` is the old file; anything else is the new one.
    pub side: ForgeDiffSide,
    /// The comment.
    pub body: String,
}

/// A review to submit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewReview {
    /// The decision.
    pub verdict: ReviewVerdict,
    /// Summary shown above the line comments.
    pub body: String,
    /// Line comments.
    pub comments: Vec<ReviewLineComment>,
    /// The full head commit that was reviewed. Required for an approval.
    pub expected_head: Option<String>,
}

/// A review the forge accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmittedReview {
    /// Forge id of the review.
    pub review_id: String,
    /// The commit the review is attached to.
    pub head_sha: String,
    /// Link to it, when the forge reports one.
    pub web_url: Option<String>,
}

/// How a pull request's commits land on its base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    /// A merge commit.
    Merge,
    /// One squashed commit.
    Squash,
    /// Each commit rebased onto the base.
    Rebase,
}

impl MergeMethod {
    /// The method's name, as GitHub spells it.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

/// A merge to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRequest {
    /// The full head commit the merge was decided from.
    pub expected_head: String,
    /// How to merge. `None` uses the repository's method when it allows only
    /// one, and is refused when there is a choice to make.
    pub method: Option<MergeMethod>,
    /// Title of the merge or squash commit.
    pub title: Option<String>,
    /// Message of the merge or squash commit.
    pub message: Option<String>,
}

/// A merge the forge performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    /// The commit on the base branch, when the forge reports it.
    pub merge_sha: Option<String>,
    /// How it was merged.
    pub method: MergeMethod,
}

/// One check of the head commit, as a source of logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiJob {
    /// The job whose log the forge can return. `None` for a check another
    /// service reports, whose log only that service has.
    pub job_id: Option<String>,
    /// Check name.
    pub name: String,
    /// Latest state.
    pub status: ForgeCheckStatus,
    /// Where a person reads it.
    pub details_url: Option<String>,
}

/// The CI jobs of a pull request's head commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiJobs {
    /// The commit the jobs ran on.
    pub head_sha: String,
    /// Every job and external check.
    pub jobs: Vec<CiJob>,
}

/// The end of one job's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiLog {
    /// Log text.
    pub text: String,
    /// Earlier output was left out.
    pub truncated: bool,
}

/// A full commit id, lowercased.
///
/// A short id is refused: two commits can share a prefix, and a guard that
/// matches by prefix would let one of them through.
pub fn full_sha(value: &str) -> Result<String> {
    let value = value.trim();
    if matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(ForgeError::InvalidRequest(
            "the expected head must be a full commit SHA, as the pull request read reports it"
                .into(),
        ))
    }
}

/// Refuses a write decided from another commit than the current head.
/// `done` completes "so nothing was …".
pub fn check_head(expected: &str, current: &str, done: &str) -> Result<()> {
    if full_sha(expected)?.eq_ignore_ascii_case(current.trim()) {
        return Ok(());
    }
    Err(ForgeError::Conflict(format!(
        "the pull request's head is now {current}, not {expected}, so nothing was {done}; read it again and decide from the new commit"
    )))
}

/// The error for an operation rein does not have on `kind`.
pub(crate) fn unsupported(kind: ForgeKind, action: &str) -> ForgeError {
    ForgeError::Unsupported(format!(
        "rein cannot {action} on {} yet, only on GitHub; do it on the forge's website",
        kind.display_name()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";

    #[test]
    fn only_a_full_sha_guards_a_write() {
        assert_eq!(full_sha(&HEAD.to_uppercase()).unwrap(), HEAD);
        for bad in ["", "9f2c1d0", "main", &"z".repeat(40)] {
            assert!(matches!(full_sha(bad), Err(ForgeError::InvalidRequest(_))));
        }
    }

    #[test]
    fn a_moved_head_names_both_commits() {
        assert!(check_head(HEAD, HEAD, "merged").is_ok());
        let other = "0".repeat(40);
        let Err(ForgeError::Conflict(message)) = check_head(HEAD, &other, "merged") else {
            panic!("a moved head must conflict");
        };
        assert!(message.contains(HEAD) && message.contains(&other));
        assert!(message.contains("nothing was merged"));
    }
}
