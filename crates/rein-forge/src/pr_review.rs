//! Shared rules of the pull request discussion writes.
//!
//! What every client checks before it sends anything is here: a write that
//! says nothing, names a comment by something other than its number, or was
//! typed over a text that has changed since is refused with nothing sent.

use std::collections::HashSet;

use rein_protocol::{
    ForgeDiffSide, ForgeDraftReviewVerdict, ForgeKind, ForgeLineComment, ForgePrSubject,
    ForgePrWrite, ForgeReaction, ForgeReactionCount, ForgeReviewer, ForgeTextEdit,
};

use crate::error::{ForgeError, Result};
use crate::pulls::{NewReview, PrEdit, ReviewLineComment, ReviewVerdict, full_sha};

/// The most line comments one review carries.
const MAX_LINE_COMMENTS: usize = 100;

/// The most reviewers or labels one write names.
const MAX_NAMES: usize = 50;

fn invalid<T>(message: &str) -> Result<T> {
    Err(ForgeError::InvalidRequest(message.into()))
}

/// Refuses a write that cannot mean anything, before any request.
pub(crate) fn check(write: &ForgePrWrite) -> Result<()> {
    match write {
        ForgePrWrite::Edit { title, body } => {
            if title.is_none() && body.is_none() {
                return invalid("name a new title or description");
            }
            if title
                .as_ref()
                .is_some_and(|title| title.after.trim().is_empty())
            {
                return invalid("a pull request's title cannot be empty");
            }
            Ok(())
        }
        ForgePrWrite::EditComment { subject, text } => {
            if comment_number(subject)?.is_none() {
                return invalid("name the comment to edit");
            }
            if text.after.trim().is_empty() {
                return invalid("a comment cannot be empty");
            }
            Ok(())
        }
        ForgePrWrite::React { subject, .. } => comment_number(subject).map(drop),
        ForgePrWrite::SetReviewers { add, remove } => {
            let key = |reviewer: &ForgeReviewer| format!("{:?} {}", reviewer.kind, reviewer.id);
            check_names(
                add.iter().chain(remove).map(|reviewer| &reviewer.id),
                add.iter().map(key).collect(),
                remove.iter().map(key).collect(),
            )
        }
        ForgePrWrite::SetLabels { add, remove } => {
            check_names(add.iter().chain(remove), add.clone(), remove.clone())
        }
        ForgePrWrite::SubmitReview {
            verdict,
            body,
            comments,
            expected_head,
        } => {
            full_sha(expected_head)?;
            check_review(*verdict, body, comments)
        }
        ForgePrWrite::ResolveThread { thread_id, .. } => {
            if thread_id.trim().is_empty() {
                return invalid("name the review thread");
            }
            Ok(())
        }
    }
}

fn check_names<'a>(
    names: impl Iterator<Item = &'a String>,
    add: Vec<String>,
    remove: Vec<String>,
) -> Result<()> {
    let mut count = 0;
    for name in names {
        count += 1;
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return invalid("a name is empty or has control characters");
        }
    }
    if count == 0 {
        return invalid("name something to add or remove");
    }
    if count > MAX_NAMES {
        return invalid("change at most 50 at once");
    }
    let mut seen = HashSet::new();
    if add
        .iter()
        .chain(&remove)
        .all(|name| seen.insert(name.to_lowercase()))
    {
        Ok(())
    } else {
        invalid("the same name appears twice")
    }
}

fn check_review(
    verdict: ForgeDraftReviewVerdict,
    body: &str,
    comments: &[ForgeLineComment],
) -> Result<()> {
    let summary = !body.trim().is_empty();
    match verdict {
        ForgeDraftReviewVerdict::Comment if !summary && comments.is_empty() => {
            return invalid("write a summary or a line comment first");
        }
        ForgeDraftReviewVerdict::RequestChanges if !summary => {
            return invalid("say in the summary what has to change");
        }
        _ => {}
    }
    if comments.len() > MAX_LINE_COMMENTS {
        return invalid("a review can carry at most 100 line comments");
    }
    for comment in comments {
        if comment.body.trim().is_empty() {
            return invalid("a line comment cannot be empty");
        }
        if comment.path.trim().is_empty() {
            return invalid("a line comment names no file");
        }
        if !matches!(
            (comment.old_line, comment.new_line),
            (Some(1..), None | Some(1..)) | (None, Some(1..))
        ) {
            return invalid("a line comment names no line of the diff");
        }
    }
    Ok(())
}

/// The number of a comment, `None` for the pull request itself.
///
/// The id goes into a request path, so anything but digits is refused.
pub(crate) fn comment_number(subject: &ForgePrSubject) -> Result<Option<&str>> {
    let id = match subject {
        ForgePrSubject::PullRequest => return Ok(None),
        ForgePrSubject::Comment { comment_id } | ForgePrSubject::ReviewComment { comment_id } => {
            comment_id
        }
    };
    if !id.is_empty() && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(Some(id))
    } else {
        invalid("this comment cannot be changed here; do it on the forge's website")
    }
}

/// Refuses an edit of a text that is not the one the person started from.
/// `what` starts the message: "the title".
pub(crate) fn check_text(what: &str, edit: &ForgeTextEdit, current: &str) -> Result<()> {
    if edit.before == current {
        return Ok(());
    }
    Err(ForgeError::Conflict(format!(
        "{what} was changed on the forge after you started editing, so nothing was saved"
    )))
}

/// The edit for [`crate::Forge::update_pr`], checked against the current
/// texts. `None` when nothing would change.
pub(crate) fn checked_edit(
    title: Option<&ForgeTextEdit>,
    body: Option<&ForgeTextEdit>,
    current_title: &str,
    current_body: &str,
) -> Result<Option<PrEdit>> {
    if let Some(title) = title {
        check_text("the title", title, current_title)?;
    }
    if let Some(body) = body {
        check_text("the description", body, current_body)?;
    }
    let edit = PrEdit {
        title: title
            .map(|title| title.after.trim().to_owned())
            .filter(|title| title != current_title),
        body: body
            .map(|body| body.after.clone())
            .filter(|body| body != current_body),
    };
    Ok((edit != PrEdit::default()).then_some(edit))
}

/// The review for [`crate::Forge::submit_review`]. An unchanged line is
/// anchored in the new file.
pub(crate) fn as_new_review(
    verdict: ForgeDraftReviewVerdict,
    body: &str,
    comments: &[ForgeLineComment],
    expected_head: &str,
) -> NewReview {
    NewReview {
        verdict: match verdict {
            ForgeDraftReviewVerdict::Comment => ReviewVerdict::Comment,
            ForgeDraftReviewVerdict::Approve => ReviewVerdict::Approve,
            ForgeDraftReviewVerdict::RequestChanges => ReviewVerdict::RequestChanges,
        },
        body: body.to_owned(),
        comments: comments
            .iter()
            .filter_map(|comment| {
                let (line, side) = match (comment.new_line, comment.old_line) {
                    (Some(line), _) => (line, ForgeDiffSide::Right),
                    (None, Some(line)) => (line, ForgeDiffSide::Left),
                    (None, None) => return None,
                };
                Some(ReviewLineComment {
                    path: comment.path.clone(),
                    line,
                    start_line: None,
                    side,
                    body: comment.body.clone(),
                })
            })
            .collect(),
        expected_head: Some(expected_head.to_owned()),
    }
}

/// Counts reactions from `(name, login)` rows. A name the forge has and rein
/// does not is left out.
pub(crate) fn tally<'a>(
    rows: impl Iterator<Item = (&'a str, &'a str)>,
    parse: impl Fn(&str) -> Option<ForgeReaction>,
    viewer: &str,
) -> Vec<ForgeReactionCount> {
    let mut counts = ForgeReaction::ALL.map(|reaction| ForgeReactionCount {
        reaction,
        count: 0,
        mine: false,
    });
    for (name, login) in rows {
        let Some(reaction) = parse(name) else {
            continue;
        };
        if let Some(row) = counts.iter_mut().find(|row| row.reaction == reaction) {
            row.count += 1;
            row.mine |= login.eq_ignore_ascii_case(viewer);
        }
    }
    counts.into_iter().filter(|row| row.count > 0).collect()
}

/// The error for a comment another pull request has, or none.
pub(crate) fn no_comment(repo: &str, number: u32) -> ForgeError {
    ForgeError::NotFound(format!("{repo}#{number} has no such comment any more"))
}

/// The error for a review the person already started on the forge itself.
/// Submitting would publish it along.
pub(crate) fn unfinished_review(kind: ForgeKind) -> ForgeError {
    ForgeError::Conflict(format!(
        "you have an unfinished review of this pull request on {}, and submitting from here would publish it too; submit or discard it there first",
        kind.display_name()
    ))
}

/// The error for a review whose answer was lost. A second submission could
/// publish every line comment twice.
pub(crate) fn unconfirmed_review(kind: ForgeKind) -> ForgeError {
    ForgeError::Unanswered(format!(
        "{} did not confirm the review. Read the pull request before submitting again.",
        kind.display_name()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";

    fn edit(before: &str, after: &str) -> ForgeTextEdit {
        ForgeTextEdit {
            before: before.into(),
            after: after.into(),
        }
    }

    fn line(old_line: Option<u32>, new_line: Option<u32>) -> ForgeLineComment {
        ForgeLineComment {
            path: "a.rs".into(),
            previous_path: None,
            old_line,
            new_line,
            body: "here".into(),
        }
    }

    fn review(
        verdict: ForgeDraftReviewVerdict,
        body: &str,
        comments: Vec<ForgeLineComment>,
    ) -> bool {
        check(&ForgePrWrite::SubmitReview {
            verdict,
            body: body.into(),
            comments,
            expected_head: HEAD.into(),
        })
        .is_ok()
    }

    #[test]
    fn a_review_needs_something_to_say() {
        use ForgeDraftReviewVerdict::{Approve, Comment, RequestChanges};
        assert!(review(Approve, "", Vec::new()));
        assert!(!review(Comment, " ", Vec::new()));
        assert!(review(Comment, "", vec![line(None, Some(3))]));
        assert!(!review(RequestChanges, "", vec![line(None, Some(3))]));
        assert!(review(RequestChanges, "Rename it", Vec::new()));
        for nowhere in [line(None, None), line(Some(0), None), line(None, Some(0))] {
            assert!(!review(Comment, "", vec![nowhere]));
        }
    }

    #[test]
    fn a_review_names_the_full_commit() {
        let write = ForgePrWrite::SubmitReview {
            verdict: ForgeDraftReviewVerdict::Approve,
            body: String::new(),
            comments: Vec::new(),
            expected_head: "9f2c1d0".into(),
        };
        assert!(matches!(check(&write), Err(ForgeError::InvalidRequest(_))));
    }

    #[test]
    fn only_a_number_reaches_a_request_path() {
        let subject = |id: &str| ForgePrSubject::Comment {
            comment_id: id.into(),
        };
        assert_eq!(comment_number(&subject("12")).unwrap(), Some("12"));
        assert_eq!(comment_number(&ForgePrSubject::PullRequest).unwrap(), None);
        for bad in ["", "../1", "PRRC_kw", "1/reactions"] {
            assert!(comment_number(&subject(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_edit_over_a_newer_text_is_refused() {
        let title = edit("Old", "New");
        assert!(matches!(
            checked_edit(Some(&title), None, "Someone else's", ""),
            Err(ForgeError::Conflict(_))
        ));
        let changed = checked_edit(Some(&title), Some(&edit("b", "b")), "Old", "b")
            .unwrap()
            .expect("a change");
        assert_eq!(changed.title.as_deref(), Some("New"));
        assert_eq!(changed.body, None, "an unchanged field is not sent");
        assert_eq!(
            checked_edit(Some(&edit("Old", " Old ")), None, "Old", "").unwrap(),
            None
        );
    }

    #[test]
    fn a_name_is_changed_once() {
        let labels = |add: &[&str], remove: &[&str]| {
            let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
            check(&ForgePrWrite::SetLabels {
                add: owned(add),
                remove: owned(remove),
            })
            .is_ok()
        };
        assert!(labels(&["bug"], &["docs"]));
        assert!(!labels(&[], &[]));
        assert!(!labels(&["bug"], &["Bug"]));
        assert!(!labels(&[" "], &[]));
    }

    #[test]
    fn an_unchanged_line_is_anchored_in_the_new_file() {
        let new = as_new_review(
            ForgeDraftReviewVerdict::Comment,
            "",
            &[line(Some(4), Some(6)), line(Some(5), None)],
            HEAD,
        );
        assert_eq!(new.comments[0].line, 6);
        assert_eq!(new.comments[0].side, ForgeDiffSide::Right);
        assert_eq!(new.comments[1].line, 5);
        assert_eq!(new.comments[1].side, ForgeDiffSide::Left);
    }

    #[test]
    fn reactions_are_counted_once_per_kind() {
        let parse = |name: &str| (name == "+1").then_some(ForgeReaction::ThumbsUp);
        let rows = [("+1", "bob"), ("+1", "Alice"), ("parrot", "bob")];
        assert_eq!(
            tally(rows.into_iter(), parse, "alice"),
            [ForgeReactionCount {
                reaction: ForgeReaction::ThumbsUp,
                count: 2,
                mine: true,
            }]
        );
    }
}
