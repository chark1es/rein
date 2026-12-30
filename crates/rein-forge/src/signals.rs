//! What a pull-request watch needs that the PR page's reads do not carry:
//! work held for an approval, a branch that is behind its base, and removal
//! from a merge queue.
//!
//! Every part is separately optional. `None` always means "this read cannot
//! say" (the forge has no such concept, the token may not see it, or the read
//! failed) and never "no", so a watch keeps what it knew instead of reporting
//! a change that did not happen.

use chrono::{DateTime, Utc};

use crate::error::{ForgeError, Result};

/// The watch-only state of one open pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrWatchSignals {
    /// The head commit these were read for, so a watch can tell that a push
    /// landed between this read and its others. `None` when nothing was read.
    pub head_sha: Option<String>,
    /// Base from the last GitHub detail read, for checking the test merge.
    pub base_sha: Option<String>,
    /// The target branch whose rules were read. Branches can share a commit.
    pub base_branch: Option<String>,
    /// The PR ended after an earlier read still showed it as open.
    pub ended: bool,
    /// Whether the forge refuses to merge the branch until it is brought up
    /// to date with its base. Separate from a merge conflict: the branch may
    /// merge cleanly and still be behind.
    pub rebase_required: Option<bool>,
    /// Work held for an approval that the check list does not describe well.
    ///
    /// `Some` is the full answer for the forge's own CI runs, even when it is
    /// empty. A check with
    /// [`ActionRequired`](rein_protocol::ForgeCheckStatus::ActionRequired)
    /// from anywhere else still speaks for itself.
    pub approvals: Option<Vec<PendingApproval>>,
    /// GitHub Actions runs that can still produce jobs on this head.
    pub workflows: WorkflowRuns,
    /// What the merge queue (GitHub) or merge train (GitLab) last did with it.
    pub merge_queue: Option<MergeQueueHistory>,
}

/// Whether GitHub reported every outstanding workflow.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkflowRuns {
    /// This forge has no separate workflow gate.
    #[default]
    NotApplicable,
    /// The token or server could not answer.
    Unavailable,
    /// Runs in progress or waiting for capacity, excluding approval holds.
    Unfinished(Vec<WorkflowRun>),
}

/// An Actions run that may have no check run yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowRun {
    /// Actions run ID, also in job details links.
    pub id: String,
    /// Workflow name.
    pub name: String,
    /// Run page.
    pub url: Option<String>,
}

/// One CI run that waits for a person or a deployment rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    /// The forge's id of the run.
    pub run_id: String,
    /// Workflow name.
    pub name: String,
    /// The deployment environment that holds the run. `None` when the whole
    /// run waits, such as a first-time contributor's workflow.
    pub environment: Option<String>,
    /// Where it can be approved.
    pub url: Option<String>,
}

/// The part of a merge queue's history a watch reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeQueueHistory {
    /// The newest removal that was not the merge itself.
    pub last_removal: Option<MergeQueueRemoval>,
}

/// One removal from a merge queue without a merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeQueueRemoval {
    /// The forge's id of the removal, stable across reads.
    pub id: String,
    /// When it happened.
    pub removed_at: DateTime<Utc>,
    /// Why, in plain words. `None` when the forge gives no reason.
    pub reason: Option<String>,
}

/// Turns the failure of one part into "cannot say".
///
/// A rate limit is still an error: the caller has to pause, and the parts
/// after this one would only spend more of the quota.
pub(crate) fn optional<T>(what: &str, read: Result<Option<T>>) -> Result<Option<T>> {
    match read {
        Err(error @ ForgeError::RateLimited { .. }) => Err(error),
        Err(error) => {
            tracing::debug!(%error, what, "a pull request watch signal could not be read");
            Ok(None)
        }
        read => read,
    }
}

/// GitHub's merge queue removal reason in plain words. `None` when it names
/// nothing.
pub(crate) fn github_removal_reason(raw: &str) -> Option<String> {
    let words = raw.trim().replace('_', " ").to_lowercase();
    let plain = match words.as_str() {
        "" | "unknown removal reason" => return None,
        "manual" => "someone removed it",
        "merge conflict" => "it conflicts with the queue",
        "ci failure" | "failed checks" => "the queue's checks failed",
        "ci timeout" => "the queue's checks timed out",
        "queue cleared" => "the queue was cleared",
        "roll back" => "the queue was rolled back",
        "branch protections" => "it does not meet the branch rules",
        "git tree invalid" | "invalid merge commit" => "the queue could not build a merge commit",
        // A sentence keeps its own capitals; a constant reads better without.
        _ if raw.contains(' ') => raw.trim(),
        _ => return Some(words),
    };
    Some(plain.to_owned())
}

/// Whether GitHub records a removal because the pull request merged.
pub(crate) fn github_removed_by_merge(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "merge" | "merged" | "already_merged"
    )
}

/// The reason in a GitLab "removed from the merge train" system note, or
/// `None` when the note is about something else.
pub(crate) fn gitlab_train_removal(note: &str) -> Option<Option<String>> {
    let rest = note
        .trim()
        .strip_prefix("removed this merge request from the merge train")?;
    let reason = rest
        .trim_start()
        .strip_prefix("because")
        .map(|reason| reason.split_whitespace().collect::<Vec<_>>().join(" "))
        .map(|reason| reason.trim_end_matches('.').to_owned())
        .filter(|reason| !reason.is_empty());
    Some(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_reasons_read_as_plain_words() {
        assert_eq!(
            github_removal_reason("CI_FAILURE").as_deref(),
            Some("the queue's checks failed")
        );
        assert_eq!(
            github_removal_reason("failed_checks").as_deref(),
            Some("the queue's checks failed")
        );
        assert_eq!(github_removal_reason("UNKNOWN_REMOVAL_REASON"), None);
        assert_eq!(github_removal_reason("  "), None);
        // A reason added after this was written is still passed on.
        assert_eq!(
            github_removal_reason("SOME_NEW_REASON").as_deref(),
            Some("some new reason")
        );
        assert_eq!(
            github_removal_reason("The base branch was deleted").as_deref(),
            Some("The base branch was deleted")
        );
        assert!(github_removed_by_merge("MERGE"));
        assert!(github_removed_by_merge("merged"));
        assert!(!github_removed_by_merge("MERGE_CONFLICT"));
    }

    #[test]
    fn only_a_train_removal_note_counts() {
        assert_eq!(
            gitlab_train_removal("removed this merge request from the merge train"),
            Some(None)
        );
        assert_eq!(
            gitlab_train_removal(
                "removed this merge request from the merge train because the pipeline did not \
                 succeed."
            ),
            Some(Some("the pipeline did not succeed".into()))
        );
        assert_eq!(gitlab_train_removal("started a merge train"), None);
        assert_eq!(
            gitlab_train_removal("I removed this merge request from the merge train"),
            None
        );
    }

    #[test]
    fn a_failed_part_is_unknown_but_a_rate_limit_is_an_error() {
        let failed: Result<Option<bool>> = Err(ForgeError::Network("reset".into()));
        assert!(matches!(optional("rebase", failed), Ok(None)));
        let limited: Result<Option<bool>> = Err(ForgeError::RateLimited {
            forge: rein_protocol::ForgeKind::GitHub,
            retry_after_secs: Some(30),
            retry_at: None,
            message: "slow down".into(),
        });
        assert!(matches!(
            optional("rebase", limited),
            Err(ForgeError::RateLimited { .. })
        ));
        assert!(matches!(optional("rebase", Ok(Some(true))), Ok(Some(true))));
    }
}
