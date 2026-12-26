//! What a person can say and change in a pull request's discussion: its text,
//! comments, reactions, reviewers, labels, reviews and review threads.
//!
//! [`ForgePrReviewTools`] is one fresh read that names exactly what the
//! account can do now, so the page draws no control that leads to a refusal
//! the forge had already announced. A [`ForgePrWrite`] carries what the person
//! saw: the text they started editing from, or the commit they reviewed. The
//! daemon compares it with the forge again before it writes.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::forge::{ForgeLabel, ForgeRepoRef};

/// A reaction every supporting forge has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReaction {
    /// 👍
    ThumbsUp,
    /// 👎
    ThumbsDown,
    /// 😄
    Laugh,
    /// 🎉
    Hooray,
    /// 😕
    Confused,
    /// ❤️
    Heart,
    /// 🚀
    Rocket,
    /// 👀
    Eyes,
}

impl ForgeReaction {
    /// Every reaction, in the order a page shows them.
    pub const ALL: [Self; 8] = [
        Self::ThumbsUp,
        Self::ThumbsDown,
        Self::Laugh,
        Self::Hooray,
        Self::Confused,
        Self::Heart,
        Self::Rocket,
        Self::Eyes,
    ];
}

/// One reaction on one subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeReactionCount {
    /// The reaction.
    pub reaction: ForgeReaction,
    /// How many accounts left it.
    pub count: u32,
    /// This account is one of them.
    pub mine: bool,
}

/// Something in a pull request's discussion that has text and reactions.
///
/// GitHub numbers general and review comments apart, so an id alone does not
/// name one.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ForgePrSubject {
    /// The pull request itself.
    PullRequest,
    /// A general comment.
    Comment {
        /// `ForgeComment.comment_id`.
        comment_id: String,
    },
    /// A comment in a review thread.
    ReviewComment {
        /// `ForgeReviewComment.comment_id`.
        comment_id: String,
    },
}

/// What the account can do to one subject.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrSubjectTools {
    /// The subject.
    pub subject: ForgePrSubject,
    /// Its text can be edited. For the pull request, its title too.
    pub can_edit: bool,
    /// Reactions can be added and removed.
    pub can_react: bool,
    /// The reactions on it. Empty when there are none, or when the daemon did
    /// not read them; `can_react` is `false` then.
    pub reactions: Vec<ForgeReactionCount>,
}

/// Whether a reviewer is one person or a team.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewerKind {
    /// One account.
    User,
    /// A team of the repository's organization.
    Team,
}

/// Someone who can be asked for a review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeReviewer {
    /// User or team.
    pub kind: ForgeReviewerKind,
    /// Login of the user, or the team's name in the forge's API.
    pub id: String,
    /// Human name, when the forge reports one.
    pub name: Option<String>,
}

/// What a review decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeDraftReviewVerdict {
    /// Feedback without a decision.
    Comment,
    /// Approves the reviewed commit.
    Approve,
    /// Asks for changes before the merge.
    RequestChanges,
}

/// What can be done to a pull request's discussion now, by the account that
/// read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrReviewTools {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The full head commit this was read at.
    pub head_sha: String,
    /// The pull request and its comments. One that is missing here offers
    /// nothing.
    pub subjects: Vec<ForgePrSubjectTools>,
    /// Everyone asked for a review. GitLab keeps who has answered in the list;
    /// the other forges drop them.
    pub requested_reviewers: Vec<ForgeReviewer>,
    /// Reviewers can be requested and removed.
    pub can_request_reviewers: bool,
    /// Labels can be added and removed.
    pub can_label: bool,
    /// The verdicts a review can carry. Empty when no review can be submitted.
    pub verdicts: Vec<ForgeDraftReviewVerdict>,
    /// Threads that are open and can be resolved.
    pub resolvable_threads: Vec<String>,
    /// Threads that are resolved and can be reopened.
    pub reopenable_threads: Vec<String>,
}

/// Which list [`crate::ClientRequest::ForgeListPrChoices`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgePrChoiceKind {
    /// Users and teams a review can be requested from.
    Reviewers,
    /// Labels the repository has.
    Labels,
}

/// What a picker can offer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrChoices {
    /// Possible reviewers, without the pull request's author.
    pub reviewers: Vec<ForgeReviewer>,
    /// Labels.
    pub labels: Vec<ForgeLabel>,
    /// The forge has more matches than are listed.
    pub truncated: bool,
    /// The repository may have teams this account's token cannot list.
    pub teams_hidden: bool,
}

/// A text change that knows what it replaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeTextEdit {
    /// The text as the person saw it when they started. The edit is refused
    /// when the forge has another one by now.
    pub before: String,
    /// The new text.
    pub after: String,
}

/// One comment on a line of the reviewed diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeLineComment {
    /// File, relative to the repository root, after the change.
    pub path: String,
    /// Its path before the change, when it was renamed.
    pub previous_path: Option<String>,
    /// The line in the old file. Set for a removed or an unchanged line.
    pub old_line: Option<u32>,
    /// The line in the new file. Set for an added or an unchanged line.
    pub new_line: Option<u32>,
    /// The comment.
    pub body: String,
}

/// One change to a pull request's discussion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ForgePrWrite {
    /// Change the title, the description or both. `None` keeps the field.
    Edit {
        /// New title.
        title: Option<ForgeTextEdit>,
        /// New description. An empty one clears it.
        body: Option<ForgeTextEdit>,
    },
    /// Change a comment's text.
    EditComment {
        /// A comment or a review comment.
        subject: ForgePrSubject,
        /// The change.
        text: ForgeTextEdit,
    },
    /// Add or remove one of this account's reactions.
    React {
        /// What to react to.
        subject: ForgePrSubject,
        /// The reaction.
        reaction: ForgeReaction,
        /// Add it, or take it back.
        on: bool,
    },
    /// Request reviews and take requests back. Others stay as they are.
    SetReviewers {
        /// Ask these.
        add: Vec<ForgeReviewer>,
        /// Stop asking these.
        remove: Vec<ForgeReviewer>,
    },
    /// Add and remove labels by name. Others stay as they are.
    SetLabels {
        /// Labels to add. The repository must have them.
        add: Vec<String>,
        /// Labels to remove.
        remove: Vec<String>,
    },
    /// Submit a review with its line comments.
    SubmitReview {
        /// The decision.
        verdict: ForgeDraftReviewVerdict,
        /// Summary shown with the line comments.
        body: String,
        /// Line comments.
        comments: Vec<ForgeLineComment>,
        /// The full head commit that was reviewed. The review is refused when
        /// the pull request has another head by now.
        expected_head: String,
    },
    /// Resolve or reopen a review thread.
    ResolveThread {
        /// `ForgeReviewThread.thread_id`.
        thread_id: String,
        /// Resolve it, or open it again.
        resolved: bool,
    },
}

/// What a write did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrWritten {
    /// `false` when the pull request already was as asked.
    pub changed: bool,
    /// Browser URL of a submitted review, when the forge reports one.
    pub web_url: Option<String>,
    /// Something the forge did not do although the rest is done. Sending the
    /// write again would repeat the part that worked.
    pub problem: Option<String>,
}

impl ForgePrWritten {
    /// A write that did what it was asked, or had nothing left to do.
    pub fn done(changed: bool) -> Self {
        Self {
            changed,
            web_url: None,
            problem: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_keeps_its_wire_shape() {
        for (write, wire) in [
            (
                ForgePrWrite::React {
                    subject: ForgePrSubject::PullRequest,
                    reaction: ForgeReaction::ThumbsUp,
                    on: true,
                },
                r#"{"type":"react","subject":{"type":"pull_request"},"reaction":"thumbs_up","on":true}"#,
            ),
            (
                ForgePrWrite::EditComment {
                    subject: ForgePrSubject::ReviewComment {
                        comment_id: "7".into(),
                    },
                    text: ForgeTextEdit {
                        before: "a".into(),
                        after: "b".into(),
                    },
                },
                r#"{"type":"edit_comment","subject":{"type":"review_comment","comment_id":"7"},"text":{"before":"a","after":"b"}}"#,
            ),
            (
                ForgePrWrite::ResolveThread {
                    thread_id: "T1".into(),
                    resolved: false,
                },
                r#"{"type":"resolve_thread","thread_id":"T1","resolved":false}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&write).unwrap(), wire);
            assert_eq!(serde_json::from_str::<ForgePrWrite>(wire).unwrap(), write);
        }
    }

    #[test]
    fn a_review_says_which_commit_it_read() {
        let missing = r#"{"type":"submit_review","verdict":"approve","body":"","comments":[]}"#;
        assert!(serde_json::from_str::<ForgePrWrite>(missing).is_err());
    }
}
