//! Acting on a pull request: merge, review, close, reopen, mark ready and
//! resolve threads (ADR-266).
//!
//! Every write names the head commit the person looked at. The forge checks it
//! where its API can (a merge on GitHub, GitLab, Gitea, Forgejo and Azure
//! DevOps, an approval on GitLab, a review on GitHub and Gitea); everywhere
//! else the head is read again right before the write. What the account may do
//! is read from the forge, and rein never asks one to bypass a rule.

use rein_protocol::{
    ForgeActionBlock, ForgeActionSupport, ForgeKind, ForgeMergeMethod, ForgePrAction,
    ForgePrActions, ForgePrNotice, ForgePrState, ForgePullRequest, ForgeRepoRef,
    ForgeReviewVerdict,
};
use serde_json::Value;

use crate::Forge;
use crate::error::{ForgeError, Result};

/// What an action left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActedPr {
    /// The pull request read after it; `None` when that read failed.
    pub pr: Option<ForgePullRequest>,
    /// Something the person should know.
    pub notice: Option<ForgePrNotice>,
}

/// Takes one action on the pull request as the person saw it at `head_sha`.
///
/// A merge is checked against what the forge allows first, so a client that
/// asks anyway cannot use an administrator's right to pass over the branch
/// rules. A head that moved is a [`ForgeError::Conflict`] and nothing is sent.
/// A write that may have gone through without the forge saying so is
/// [`ForgeError::Unanswered`], and no other error is.
pub async fn act_on_pr(
    client: &dyn Forge,
    repo: &ForgeRepoRef,
    number: u32,
    head_sha: &str,
    action: &ForgePrAction,
) -> Result<ActedPr> {
    validate_head(head_sha)?;
    if let ForgePrAction::Review {
        verdict: ForgeReviewVerdict::RequestChanges,
        body,
    } = action
        && body.trim().is_empty()
    {
        return Err(ForgeError::InvalidRequest(
            "say what should change when you request changes".into(),
        ));
    }
    let merging = matches!(action, ForgePrAction::Merge { .. });
    if let ForgePrAction::Merge { method } = action {
        let now = client.pr_actions(repo, number).await?;
        same_head(Some(&now.head_sha), head_sha)?;
        if let Some(block) = now.merge.block {
            return Err(ForgeError::Conflict(block_reason(block).into()));
        }
        if !now.merge_methods.contains(method) {
            return Err(ForgeError::Conflict(
                "this repository does not allow that merge method".into(),
            ));
        }
    }
    let notice = match client.act_on_pr(repo, number, head_sha, action).await {
        Ok(notice) => notice,
        // A merge whose answer was lost may have gone through. It did when
        // the commit it named is what was merged; with another one, someone
        // else pushed and merged, and this attempt stays an open question.
        Err(error @ ForgeError::Unanswered(_)) if merging => {
            let pr = client.get_pr(repo, number).await.ok();
            return match pr.filter(|pr| pr.summary.state == ForgePrState::Merged) {
                Some(pr) if same_head(pr.summary.head_sha.as_deref(), head_sha).is_ok() => {
                    Ok(ActedPr {
                        pr: Some(pr),
                        notice: None,
                    })
                }
                Some(_) => Err(ForgeError::Unanswered(
                    "the pull request is merged now, but not with the commit you looked at".into(),
                )),
                None => Err(error),
            };
        }
        // Forges word a stale pin in their own ways, some like a conflict
        // with the base branch.
        Err(error @ ForgeError::Conflict(_)) => {
            return Err(match client.get_pr(repo, number).await {
                Ok(pr) => same_head(pr.summary.head_sha.as_deref(), head_sha)
                    .err()
                    .unwrap_or(error),
                Err(_) => error,
            });
        }
        Err(error) => return Err(error),
    };
    let pr = client.get_pr(repo, number).await.ok();
    // Azure DevOps and Bitbucket complete a merge after they answered.
    let unfinished = merging
        && pr
            .as_ref()
            .is_some_and(|pr| pr.summary.state != ForgePrState::Merged);
    Ok(ActedPr {
        notice: notice.or(unfinished.then_some(ForgePrNotice::StillMerging)),
        pr,
    })
}

/// The ref that names a pull request's head on its own repository's remote.
///
/// Bitbucket Cloud and Azure DevOps have none (Azure's `refs/pull/N/merge` is
/// the merge attempt), and rein knows none on GitCafe, Cursor Origin and
/// TanStack Source, so there it is the source branch, which a fork's request
/// does not have on this remote ([`ForgePrActions::start`]).
pub fn pr_head_ref(forge: ForgeKind, number: u32, head_branch: &str) -> String {
    match forge {
        ForgeKind::GitHub | ForgeKind::Gitea | ForgeKind::Forgejo => {
            format!("refs/pull/{number}/head")
        }
        ForgeKind::GitLab => format!("refs/merge-requests/{number}/head"),
        ForgeKind::BitbucketDataCenter => format!("refs/pull-requests/{number}/from"),
        ForgeKind::Bitbucket
        | ForgeKind::AzureDevOps
        | ForgeKind::GitCafe
        | ForgeKind::CursorOrigin
        | ForgeKind::TanStackSource => format!("refs/heads/{head_branch}"),
    }
}

/// Refuses a head commit that is not one, before it reaches a URL or git.
pub fn validate_head(head_sha: &str) -> Result<()> {
    // Bitbucket abbreviates to twelve characters.
    if (7..=64).contains(&head_sha.len()) && head_sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(());
    }
    Err(ForgeError::InvalidRequest(format!(
        "{head_sha:?} is not a commit"
    )))
}

/// Refuses a head other than the one the person looked at.
pub fn same_head(now: Option<&str>, seen: &str) -> Result<()> {
    match now {
        Some(now) if now.eq_ignore_ascii_case(seen) => Ok(()),
        Some(_) => Err(ForgeError::Conflict(
            "new commits were pushed to this pull request since you looked at it; look at them, then try again"
                .into(),
        )),
        None => Err(ForgeError::Conflict(
            "the forge no longer names this pull request's head commit".into(),
        )),
    }
}

/// Why a merge is refused, in an error's words. Clients word the block
/// themselves in the person's language.
fn block_reason(block: ForgeActionBlock) -> &'static str {
    match block {
        ForgeActionBlock::NotApplicable => "this pull request is not open",
        ForgeActionBlock::Unsupported => "this forge cannot merge it through its API",
        ForgeActionBlock::NotPermitted => "this account may not merge in this repository",
        ForgeActionBlock::TokenScope => "this account's token lacks the scope to merge",
        ForgeActionBlock::Draft => "this pull request is a draft; mark it ready first",
        ForgeActionBlock::Conflicts => "this pull request conflicts with its base branch",
        ForgeActionBlock::Checking => {
            "the forge is still working out whether this can merge; try again in a moment"
        }
        ForgeActionBlock::RequiredChecks => "a required check has not passed",
        ForgeActionBlock::Rules => "the branch rules are not met yet",
        ForgeActionBlock::Behind => "the branch must be brought up to date with its base first",
        ForgeActionBlock::MergeQueue => "the base branch merges only through a merge queue",
        ForgeActionBlock::OwnPullRequest
        | ForgeActionBlock::AlreadyApproved
        | ForgeActionBlock::NotMergeable
        | ForgeActionBlock::Unknown => "the forge says this cannot be merged now",
    }
}

/// The answer of a refused write: `405` ("not mergeable") is a state, like a
/// `409`.
pub(crate) fn refused(error: ForgeError) -> ForgeError {
    match error {
        ForgeError::Http {
            status: 405,
            message,
        } => ForgeError::Conflict(message),
        other => other,
    }
}

/// Whether the comment that goes with a verdict was posted. The verdict
/// already counts, so a failure is a notice and not an error: trying again
/// would submit the verdict twice.
pub(crate) fn comment_notice<T>(posted: Result<T>) -> Option<ForgePrNotice> {
    posted.err().map(|error| {
        tracing::warn!(%error, "a review counts, but its comment was not posted");
        ForgePrNotice::CommentNotPosted
    })
}

/// A title without the prefixes that make it a draft on a forge that marks
/// drafts there, or an error when it has none rein knows (a server can
/// configure its own).
pub(crate) fn ready_title(title: &str, prefixes: &[&str]) -> Result<String> {
    let mut rest = title.trim_start();
    loop {
        let current = rest;
        let Some(prefix) = prefixes.iter().find(|prefix| {
            current
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        }) else {
            break;
        };
        rest = current[prefix.len()..].trim_start();
    }
    if rest.is_empty() || rest.len() == title.trim_start().len() {
        return Err(ForgeError::Unsupported(
            "rein does not recognise this server's draft marker; edit the title on the forge"
                .into(),
        ));
    }
    Ok(rest.to_owned())
}

/// Whether `login`'s newest verdict is an approval of `head_sha` itself
/// (GitHub- and Gitea-shaped reviews, oldest first).
pub(crate) fn approved_head(reviews: &[Value], login: Option<&str>, head_sha: &str) -> bool {
    let Some(login) = login else { return false };
    reviews
        .iter()
        .rfind(|review| {
            review["user"]["login"]
                .as_str()
                .is_some_and(|author| author.eq_ignore_ascii_case(login))
                && matches!(
                    review["state"].as_str(),
                    Some("APPROVED" | "CHANGES_REQUESTED" | "REQUEST_CHANGES" | "DISMISSED")
                )
        })
        .is_some_and(|review| {
            review["state"] == "APPROVED"
                && review["dismissed"].as_bool() != Some(true)
                && review["commit_id"].as_str() == Some(head_sha)
        })
}

/// What a client read about a pull request, before it is turned into the
/// answer. The blocks are the ones of an open, ready pull request;
/// [`PrFacts::finish`] adds what its state rules out.
pub(crate) struct PrFacts<'a> {
    pub repo: &'a ForgeRepoRef,
    pub number: u32,
    pub state: ForgePrState,
    pub draft: bool,
    pub head_sha: Option<String>,
    pub head_repo: Option<String>,
    pub merge_methods: Vec<ForgeMergeMethod>,
    pub merge: Option<ForgeActionBlock>,
    pub approve: Option<ForgeActionBlock>,
    pub request_changes: Option<ForgeActionBlock>,
    /// Closing, reopening and marking ready.
    pub manage: Option<ForgeActionBlock>,
    pub resolve_threads: Option<ForgeActionBlock>,
}

impl PrFacts<'_> {
    pub(crate) fn finish(self) -> Result<ForgePrActions> {
        use ForgeActionBlock::{Draft, NotApplicable, NotPermitted, TokenScope, Unsupported};
        let kind = self.repo.forge;
        let open = matches!(self.state, ForgePrState::Open | ForgePrState::Draft);
        let merged = self.state == ForgePrState::Merged;
        let when = |applies: bool, block: Option<ForgeActionBlock>| {
            ForgeActionSupport::unless(if applies { block } else { Some(NotApplicable) })
        };
        let merge = match self.merge {
            // Leaving draft would not help an account that may not merge.
            Some(block @ (NotPermitted | TokenScope)) => Some(block),
            _ if self.draft => Some(Draft),
            None if self.merge_methods.is_empty() => Some(Unsupported),
            block => block,
        };
        let fork_without_ref = self.head_repo.is_some()
            && matches!(
                kind,
                ForgeKind::Bitbucket
                    | ForgeKind::AzureDevOps
                    | ForgeKind::GitCafe
                    | ForgeKind::CursorOrigin
                    | ForgeKind::TanStackSource
            );
        Ok(ForgePrActions {
            repo: self.repo.clone(),
            number: self.number,
            head_sha: self
                .head_sha
                .filter(|sha| !sha.is_empty())
                .ok_or_else(|| ForgeError::Parse("the pull request has no head commit".into()))?,
            head_repo: self.head_repo,
            merge_methods: self.merge_methods,
            merge: when(open, merge),
            approve: when(open, self.approve),
            request_changes: when(open, self.request_changes),
            close: when(open, self.manage),
            // Bitbucket never reopens a declined request, which a client says
            // before it closes one.
            reopen: if kind == ForgeKind::Bitbucket {
                when(!merged, Some(Unsupported))
            } else {
                when(!open && !merged, self.manage)
            },
            mark_ready: when(open && self.draft, self.manage),
            resolve_threads: ForgeActionSupport::unless(self.resolve_threads),
            start: when(!merged, fork_without_ref.then_some(Unsupported)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo(forge: ForgeKind) -> ForgeRepoRef {
        ForgeRepoRef {
            forge,
            base_url: "https://forge.test".into(),
            owner: "acme".into(),
            repo: "widget".into(),
        }
    }

    fn facts(repo: &ForgeRepoRef) -> PrFacts<'_> {
        PrFacts {
            repo,
            number: 7,
            state: ForgePrState::Open,
            draft: false,
            head_sha: Some("abc1234".into()),
            head_repo: None,
            merge_methods: vec![ForgeMergeMethod::Merge],
            merge: None,
            approve: None,
            request_changes: None,
            manage: None,
            resolve_threads: None,
        }
    }

    #[test]
    fn a_pull_requests_state_decides_what_applies() {
        let github = repo(ForgeKind::GitHub);
        let open = facts(&github).finish().unwrap();
        assert!(open.merge.available && open.close.available && open.start.available);
        assert_eq!(open.reopen.block, Some(ForgeActionBlock::NotApplicable));
        assert_eq!(open.mark_ready.block, Some(ForgeActionBlock::NotApplicable));

        let draft = PrFacts {
            state: ForgePrState::Draft,
            draft: true,
            ..facts(&github)
        }
        .finish()
        .unwrap();
        assert_eq!(draft.merge.block, Some(ForgeActionBlock::Draft));
        assert!(draft.mark_ready.available && draft.approve.available);

        let closed = PrFacts {
            state: ForgePrState::Closed,
            draft: true,
            ..facts(&github)
        }
        .finish()
        .unwrap();
        assert!(closed.reopen.available && closed.start.available);
        for support in [
            closed.merge,
            closed.close,
            closed.mark_ready,
            closed.approve,
        ] {
            assert_eq!(support.block, Some(ForgeActionBlock::NotApplicable));
        }

        let merged = PrFacts {
            state: ForgePrState::Merged,
            ..facts(&github)
        }
        .finish()
        .unwrap();
        for support in [merged.merge, merged.reopen, merged.start] {
            assert_eq!(support.block, Some(ForgeActionBlock::NotApplicable));
        }
    }

    #[test]
    fn a_missing_permission_is_named_before_the_draft() {
        let github = repo(ForgeKind::GitHub);
        let actions = PrFacts {
            state: ForgePrState::Draft,
            draft: true,
            merge: Some(ForgeActionBlock::NotPermitted),
            ..facts(&github)
        }
        .finish()
        .unwrap();
        assert_eq!(actions.merge.block, Some(ForgeActionBlock::NotPermitted));
    }

    #[test]
    fn a_forks_head_can_be_fetched_only_where_the_forge_has_a_ref_for_it() {
        for (kind, available) in [
            (ForgeKind::GitHub, true),
            (ForgeKind::GitLab, true),
            (ForgeKind::Forgejo, true),
            (ForgeKind::Bitbucket, false),
            (ForgeKind::AzureDevOps, false),
        ] {
            let repo = repo(kind);
            let actions = PrFacts {
                head_repo: Some("alice/widget".into()),
                ..facts(&repo)
            }
            .finish()
            .unwrap();
            assert_eq!(actions.start.available, available, "{kind:?}");
        }
        assert_eq!(pr_head_ref(ForgeKind::GitHub, 7, "x"), "refs/pull/7/head");
        assert_eq!(
            pr_head_ref(ForgeKind::GitLab, 7, "x"),
            "refs/merge-requests/7/head"
        );
        assert_eq!(
            pr_head_ref(ForgeKind::Bitbucket, 7, "alice/fix"),
            "refs/heads/alice/fix"
        );
        assert_eq!(
            pr_head_ref(ForgeKind::BitbucketDataCenter, 7, "alice/fix"),
            "refs/pull-requests/7/from"
        );
    }

    #[test]
    fn a_head_must_be_a_commit_and_the_one_seen() {
        assert!(validate_head("aaaa1111bbbb").is_ok());
        for bad in ["", "abc", "main", "--upload-pack=x", "aaaa1111/../x"] {
            assert!(validate_head(bad).is_err(), "{bad:?}");
        }
        assert!(same_head(Some("ABC1234"), "abc1234").is_ok());
        let Err(ForgeError::Conflict(message)) = same_head(Some("def5678"), "abc1234") else {
            panic!("a moved head is a conflict");
        };
        assert!(message.contains("new commits were pushed"), "{message}");
        assert!(same_head(None, "abc1234").is_err());
    }

    #[test]
    fn a_draft_title_loses_every_marker_and_nothing_else() {
        let known = ["Draft:", "[Draft]", "WIP:"];
        assert_eq!(ready_title("Draft: Fix it", &known).unwrap(), "Fix it");
        assert_eq!(
            ready_title("[draft] WIP: Drafting tools", &known).unwrap(),
            "Drafting tools"
        );
        assert!(ready_title("Fix it", &known).is_err());
        assert!(ready_title("Draft:", &known).is_err());
        // A title shorter than a marker, and one cut inside a character.
        assert!(ready_title("é", &known).is_err());
    }

    #[test]
    fn an_approval_counts_for_the_commit_it_was_given_on() {
        let review = |state: &str, commit: &str| json!({"user": {"login": "Bob"}, "state": state, "commit_id": commit});
        let approved = [review("APPROVED", "abc")];
        assert!(approved_head(&approved, Some("bob"), "abc"));
        assert!(!approved_head(&approved, Some("bob"), "def"));
        assert!(!approved_head(&approved, Some("carol"), "abc"));
        assert!(!approved_head(&approved, None, "abc"));
        let taken_back = [
            review("APPROVED", "abc"),
            review("CHANGES_REQUESTED", "abc"),
        ];
        assert!(!approved_head(&taken_back, Some("bob"), "abc"));
        let commented = [review("APPROVED", "abc"), review("COMMENTED", "abc")];
        assert!(approved_head(&commented, Some("bob"), "abc"));
    }
}
