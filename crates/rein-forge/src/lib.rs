//! Provider-agnostic forge operations for the UI and the agent.
//!
//! The daemon owns one [`Forge`] per configured account. Every provider
//! implements the same normalised operations — list PRs, read detail and diff,
//! read comments and threads, read checks, write a reply or comment, open a PR
//! — so the protocol and the UI never branch on the provider (ADR-001,
//! ADR-002).
//!
//! Credentials stay on the host that holds them (ADR-016). A [`Forge`] client
//! is constructed with a token the daemon loaded from its secret store; this
//! crate never persists one and never returns one from an operation.

#![deny(missing_docs)]

mod actions;
mod artifacts;
pub mod auth;
mod azure;
mod bitbucket;
mod bitbucket_data_center;
mod common;
pub mod context;
mod cursor_origin;
mod diff;
#[cfg(test)]
mod end_times_tests;
mod error;
mod gitcafe;
mod gitea;
mod github;
mod gitlab;
mod http;
pub mod issues;
pub mod jira;
mod paging;
mod pr_actions;
mod pr_review;
pub mod pulls;
pub mod remote;
mod signals;
pub mod stacks;
mod tanstack_source;

use std::sync::Arc;

use async_trait::async_trait;
use rein_protocol::{
    ForgeAccount, ForgeCapabilities, ForgeChecks, ForgeComment, ForgeCommentPage, ForgeCommits,
    ForgeCredentialSource, ForgeDiffPage, ForgeIssue, ForgeIssueComment, ForgeIssueCommentPage,
    ForgeIssueFilter, ForgeIssuePage, ForgeIssueUpdate, ForgeKind, ForgeNewPr, ForgePrAction,
    ForgePrActions, ForgePrFilter, ForgePrNotice, ForgePrSummary, ForgePullRequest, ForgeRepoInfo,
    ForgeRepoRef, ForgeReviewComment, NewIssue,
};

pub use actions::{ActedPr, act_on_pr, pr_head_ref, same_head, validate_head};
pub use azure::AzureDevOpsClient;
pub use bitbucket::BitbucketClient;
pub use bitbucket_data_center::BitbucketDataCenterClient;
pub use common::{finish_checks, validate_repo};
pub use context::{pr_context_for_agent, quote_for_agent, review_thread_for_agent};
pub use cursor_origin::{CURSOR_ORIGIN_BASE_URL, CursorOriginClient};
pub use diff::{paginate, parse_unified_diff, unified_diff};
pub use error::{ForgeError, Result};
pub use gitcafe::GitCafeClient;
pub use gitea::GiteaClient;
pub use github::{GitHubClient, pr_snapshot};
pub use gitlab::GitLabClient;
pub use http::{
    DEFAULT_REQUESTS_PER_MINUTE, ForgeHttp, HttpResponse, MAX_BODY_BYTES, Priority, background,
    current_priority, next_link, page_of, redact, token_prefixes, with_request_check,
};
pub use remote::{
    ForgeHost, ForgeHosts, api_base_url, base_urls_match, detect_remote, parse_pr_url,
    parse_remote, parse_repos, validate_base_url_for, validate_cloud_base_url,
};
pub use signals::{
    MergeQueueHistory, MergeQueueRemoval, PendingApproval, PrWatchSignals, WorkflowRun,
    WorkflowRuns,
};
pub use tanstack_source::TanStackSourceClient;

/// The authenticated identity behind one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeViewer {
    /// Login the forge reports.
    pub login: String,
    /// Human name, when the forge reports one.
    pub display_name: Option<String>,
    /// Scopes the token carries, when the forge reports them.
    pub scopes: Vec<String>,
}

/// One page of PR rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrPage {
    /// Matching PRs.
    pub prs: Vec<ForgePrSummary>,
    /// Page number returned.
    pub page: u32,
    /// Another page exists.
    pub has_more: bool,
}

/// Everything a forge client can do.
///
/// Implementations are stateless apart from their HTTP cache and rate limiter,
/// so the same client can serve several concurrent UI connections.
#[async_trait]
pub trait Forge: Send + Sync {
    /// Provider this client talks to.
    fn kind(&self) -> ForgeKind;

    /// Public web base URL this client was built for.
    fn base_url(&self) -> &str;

    /// Provider capabilities, used to hide impossible actions.
    fn capabilities(&self) -> ForgeCapabilities;

    /// Fetches the authenticated viewer, which also validates the token.
    async fn viewer(&self) -> Result<ForgeViewer>;

    /// Fetches the authenticated viewer with an optional repository hint.
    ///
    /// Forges whose credential is scoped to a repository (Bitbucket access
    /// tokens) cannot always call the account endpoint; the hint lets the
    /// client validate against that repository instead. The default ignores
    /// it.
    async fn viewer_for(&self, repo: Option<&ForgeRepoRef>) -> Result<ForgeViewer> {
        let _ = repo;
        self.viewer().await
    }

    /// The host this forge serves Git over SSH from, when that is not known
    /// from its web address. Only a self-hosted Bitbucket Data Center answers.
    async fn ssh_host(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Lists PRs with the requested filter.
    async fn list_prs(
        &self,
        repo: &ForgeRepoRef,
        filter: &ForgePrFilter,
        page: u32,
    ) -> Result<PrPage>;

    /// Fetches one PR's detail.
    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest>;

    /// Fetches one page of the PR diff.
    async fn get_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: u32,
    ) -> Result<ForgeDiffPage>;

    /// Fetches general comments, inline threads and reviews.
    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage>;

    /// Fetches the head commit's checks.
    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks>;

    /// The checked tree can be the proposed merge instead of the head.
    async fn checked_commit(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(ForgeChecks, String)> {
        let checks = self.list_checks(repo, number).await?;
        let target = checks.head_sha.clone();
        Ok((checks, target))
    }

    /// Reads what only a pull-request watch reports: held approvals, a branch
    /// that is behind, and removal from a merge queue.
    ///
    /// A part the forge or the token cannot answer is `None`. Only a rate
    /// limit or a failed read of the pull request itself is an error. The
    /// default knows nothing.
    async fn watch_signals(&self, repo: &ForgeRepoRef, number: u32) -> Result<PrWatchSignals> {
        let _ = (repo, number);
        Ok(PrWatchSignals::default())
    }

    /// Lists the PR's commits, oldest first.
    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits>;

    /// Re-runs the PR's failed checks and returns how many runs, suites or
    /// pipelines were re-requested.
    ///
    /// Forges whose CI is plain commit statuses answer
    /// [`ForgeError::Unsupported`]; see [`rerun_support`].
    async fn rerun_failed_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<u32> {
        let _ = (repo, number);
        Err(ForgeError::Unsupported(
            rerun_support(self.kind())
                .reason
                .unwrap_or_else(|| "this forge cannot re-run checks".into()),
        ))
    }

    /// [`Self::rerun_failed_checks`] for one commit: only CI of
    /// `expected_head` is re-run, and nothing when the PR's head is another
    /// commit.
    async fn rerun_failed_checks_at(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
    ) -> Result<u32> {
        let _ = (repo, number, expected_head);
        Err(ForgeError::Unsupported(
            rerun_support(self.kind())
                .reason
                .unwrap_or_else(|| "this forge cannot re-run checks at a commit".into()),
        ))
    }

    /// Replies to a comment or a review thread.
    async fn reply(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: Option<&str>,
        comment_id: &str,
        body: &str,
    ) -> Result<ForgeReviewComment>;

    /// Posts a general PR comment.
    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment>;

    /// What the account can do on a PR now, read fresh.
    ///
    /// This and [`Self::act_on_pr`] are the review page's own actions, on
    /// every forge rein can write to. [`Self::pr_lifecycle`] has the wider set
    /// (auto-merge, merge queues, branches, reverts) of fewer forges.
    async fn pr_actions(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePrActions> {
        let _ = (repo, number);
        Err(no_pr_actions(self.kind()))
    }

    /// Takes one action on a PR whose head is still `head_sha`; a head that
    /// moved is a [`ForgeError::Conflict`]. Call it through [`act_on_pr`],
    /// which checks a merge against [`Self::pr_actions`] first.
    async fn act_on_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        head_sha: &str,
        action: &ForgePrAction,
    ) -> Result<Option<ForgePrNotice>> {
        let _ = (repo, number, head_sha, action);
        Err(no_pr_actions(self.kind()))
    }

    /// Opens a pull request whose head branch already exists.
    async fn open_pr(&self, repo: &ForgeRepoRef, request: &ForgeNewPr) -> Result<ForgePullRequest>;

    /// The repository's default branch and, for a fork, its parent.
    ///
    /// Only forges that open a pull request from a fork's branch
    /// ([`ForgeKind::opens_pr_from_fork`]) answer with a parent; the default
    /// names none, so a pull request stays on the repository itself.
    async fn repo_info(&self, repo: &ForgeRepoRef) -> Result<ForgeRepoInfo> {
        Ok(ForgeRepoInfo {
            repo: repo.clone(),
            default_branch: None,
            parent: None,
        })
    }

    /// Lists issues from the repository's tracker.
    ///
    /// A forge whose issue tracker is disabled for this repository answers
    /// [`ForgeError::Unsupported`] with the reason; it never returns an empty
    /// list that would look like a tracker with no issues.
    async fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        filter: ForgeIssueFilter,
        page: u32,
        query: Option<&str>,
    ) -> Result<ForgeIssuePage> {
        let _ = (repo, filter, page, query);
        Err(issues::unread(self.kind()))
    }

    /// Reads one issue.
    async fn get_issue(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeIssue> {
        let _ = (repo, number);
        Err(issues::unread(self.kind()))
    }

    /// Reads one issue's comments.
    async fn list_issue_comments(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        cursor: Option<&str>,
    ) -> Result<ForgeIssueCommentPage> {
        let _ = (repo, number, cursor);
        Err(issues::unread(self.kind()))
    }

    /// Posts a comment on an issue.
    async fn comment_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeIssueComment> {
        let _ = (repo, number, body);
        Err(issues::unread(self.kind()))
    }

    /// Files a new issue.
    ///
    /// The answer is what the tracker stored: GitHub drops labels and
    /// assignees the account may not set, without refusing the issue.
    async fn create_issue(&self, repo: &ForgeRepoRef, issue: &NewIssue) -> Result<ForgeIssue> {
        let _ = (repo, issue);
        Err(issues::unread(self.kind()))
    }

    /// Changes an issue's title, body, state, labels or assignees.
    async fn update_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        update: &ForgeIssueUpdate,
    ) -> Result<ForgeIssue> {
        let _ = (repo, number, update);
        Err(issues::unread(self.kind()))
    }

    /// Opens a pull request that must be answered inside `budget`.
    ///
    /// The budget covers the rate-limit wait too: a wait it cannot cover fails
    /// at once with [`ForgeError::RateLimited`] instead of sleeping past the
    /// caller's deadline. Clients that own a [`ForgeHttp`] honour it; the
    /// default ignores it.
    async fn open_pr_within(
        &self,
        repo: &ForgeRepoRef,
        request: &ForgeNewPr,
        budget: std::time::Duration,
    ) -> Result<ForgePullRequest> {
        let _ = budget;
        self.open_pr(repo, request).await
    }

    /// Changes a pull request's title or description.
    async fn update_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        edit: &pulls::PrEdit,
    ) -> Result<ForgePullRequest> {
        let _ = (repo, number, edit);
        Err(pulls::unsupported(self.kind(), "edit a pull request"))
    }

    /// Resolves or reopens a review thread of this pull request. `false`
    /// when it already was in that state.
    async fn set_thread_resolved(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool> {
        let _ = (repo, number, thread_id, resolved);
        Err(pulls::unsupported(
            self.kind(),
            "resolve or reopen a review thread",
        ))
    }

    /// Submits a review of the head commit.
    ///
    /// An approval must name the commit it reviewed, and any review that
    /// names one is refused when the head has moved.
    async fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        review: &pulls::NewReview,
    ) -> Result<pulls::SubmittedReview> {
        let _ = (repo, number, review);
        Err(pulls::unsupported(self.kind(), "submit a review"))
    }

    /// Merges the pull request while its head is still the expected commit
    /// and the forge reports nothing in the way.
    async fn merge_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        merge: &pulls::MergeRequest,
    ) -> Result<pulls::MergeOutcome> {
        let _ = (repo, number, merge);
        Err(pulls::unsupported(self.kind(), "merge a pull request"))
    }

    /// Reads what this account can do to a pull request now.
    async fn pr_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgePrLifecycle> {
        let _ = (repo, number);
        Err(no_pr_actions(self.kind()))
    }

    /// Performs one lifecycle action.
    ///
    /// The pull request is read again first: an action it no longer offers
    /// changes nothing, and neither does one decided from the code once the
    /// head is no longer `expected_head`.
    async fn apply_pr_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
        action: rein_protocol::ForgePrLifecycleAction,
    ) -> Result<rein_protocol::ForgePrActionOutcome> {
        let _ = (repo, number, expected_head, action);
        Err(no_pr_actions(self.kind()))
    }

    /// Reads the stack of dependent pull requests around one of them.
    async fn pr_stack(&self, repo: &ForgeRepoRef, number: u32) -> Result<stacks::StackRead> {
        let _ = (repo, number);
        Err(pulls::unsupported(self.kind(), "read a pull request stack"))
    }

    /// Moves an open pull request from the base branch `from` onto `to`. One
    /// that merges into neither is refused, and `false` says it already was
    /// on `to`.
    async fn retarget_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        from: &str,
        to: &str,
    ) -> Result<bool> {
        let _ = (repo, number, from, to);
        Err(pulls::unsupported(
            self.kind(),
            "change a pull request's base branch",
        ))
    }

    /// Reads what this account can do to a pull request's discussion now.
    async fn pr_review_tools(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgePrReviewTools> {
        let _ = (repo, number);
        Err(no_pr_actions(self.kind()))
    }

    /// Lists the reviewers or labels a pull request can get. An empty `query`
    /// lists all of them; a forge without a search ignores it.
    async fn pr_choices(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        kind: rein_protocol::ForgePrChoiceKind,
        query: &str,
    ) -> Result<rein_protocol::ForgePrChoices> {
        let _ = (repo, number, kind, query);
        Err(no_pr_actions(self.kind()))
    }

    /// Performs one change to a pull request's discussion.
    ///
    /// The part it replaces or judges is read again first: a text that is not
    /// `before` any more, or a head that is not `expected_head`, stops it with
    /// nothing sent.
    async fn write_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        write: &rein_protocol::ForgePrWrite,
    ) -> Result<rein_protocol::ForgePrWritten> {
        let _ = (repo, number, write);
        Err(no_pr_actions(self.kind()))
    }

    /// Lists the CI jobs of the head commit, as sources of logs.
    async fn ci_jobs(&self, repo: &ForgeRepoRef, number: u32) -> Result<pulls::CiJobs> {
        let _ = (repo, number);
        Err(pulls::unsupported(self.kind(), "read CI logs"))
    }

    /// Reads the last `max_bytes` of a job's log. The job id comes from
    /// [`Forge::ci_jobs`].
    async fn ci_job_log(
        &self,
        repo: &ForgeRepoRef,
        job_id: &str,
        max_bytes: usize,
    ) -> Result<pulls::CiLog> {
        let _ = (repo, job_id, max_bytes);
        Err(pulls::unsupported(self.kind(), "read CI logs"))
    }

    /// Lists the CI artifacts of one of the pull request's commits, its head
    /// without `revision`.
    async fn list_artifacts(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        revision: Option<&str>,
    ) -> Result<rein_protocol::ForgeArtifacts> {
        let _ = (repo, number, revision);
        Err(artifacts::unsupported(self.kind()))
    }

    /// Downloads an artifact's archive, up to 64 MiB. The id comes from
    /// [`Forge::list_artifacts`] for the same commit; one of another commit is
    /// refused. The account's credential goes only to the forge, never to the
    /// file storage it redirects to.
    async fn download_artifact(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        revision: &str,
        artifact_id: &str,
    ) -> Result<Vec<u8>> {
        let _ = (repo, number, revision, artifact_id);
        Err(artifacts::unsupported(self.kind()))
    }
}

/// The error for a forge without pull request actions.
fn no_pr_actions(kind: ForgeKind) -> ForgeError {
    ForgeError::Unsupported(format!(
        "rein cannot merge, close or change a pull request on {} yet; do it on the forge's website",
        kind.display_name()
    ))
}

/// Opens a pull request, or returns the one an earlier attempt already
/// opened for the same head and base.
///
/// Creating a PR is not idempotent on the forge: a POST that times out after
/// the forge committed it reports a failure, and the retry is refused with
/// "a pull request already exists". On a conflict or a network failure this
/// looks up the PR for the head branch, inside what is left of `budget`, and
/// reuses it only when it is the same request: open or draft, into the same
/// base, from the head repository's owner, and with `pushed_sha` (the commit
/// rein just pushed) as its head. GitLab, Bitbucket and Gitea list PRs from
/// any fork by branch name, so the head commit is what tells a fork's
/// same-named branch apart. The detail read is checked again before it is
/// returned. Anything else returns the original error.
pub async fn open_pr_idempotent(
    client: &dyn Forge,
    repo: &ForgeRepoRef,
    request: &ForgeNewPr,
    pushed_sha: Option<&str>,
    budget: std::time::Duration,
) -> Result<ForgePullRequest> {
    let started = std::time::Instant::now();
    // A POST that times out would otherwise spend the whole budget and leave
    // nothing to look up the PR it may have created.
    let reserve = (budget / 4).min(OPEN_LOOKUP_RESERVE);
    let error = match client
        .open_pr_within(repo, request, budget.saturating_sub(reserve))
        .await
    {
        Ok(pr) => return Ok(pr),
        Err(
            error @ (ForgeError::Conflict(_) | ForgeError::Network(_) | ForgeError::Unanswered(_)),
        ) => error,
        Err(error) => return Err(error),
    };
    // Without the pushed commit nothing proves a listed PR is this one.
    let Some(pushed_sha) = pushed_sha.filter(|sha| !sha.trim().is_empty()) else {
        return Err(error);
    };
    let left = budget.saturating_sub(started.elapsed());
    if left.is_zero() {
        return Err(error);
    }
    let lookup = async {
        let head_owner = request
            .head_repo
            .as_ref()
            .map_or(repo.owner.clone(), |head| head.owner.clone());
        let filter = ForgePrFilter::ByBranch {
            branch: request.head.clone(),
            owner: Some(head_owner),
        };
        let page = client.list_prs(repo, &filter, 1).await?;
        let existing = page
            .prs
            .into_iter()
            .find(|pr| is_same_request(pr, request, pushed_sha));
        match existing {
            Some(summary) => {
                let detail = client.get_pr(repo, summary.number).await?;
                // The PR may have been retargeted, closed or pushed to
                // between the list and the detail read.
                Ok(is_same_request(&detail.summary, request, pushed_sha).then_some(detail))
            }
            None => Ok::<_, ForgeError>(None),
        }
    };
    match tokio::time::timeout(left, lookup).await {
        Ok(Ok(Some(pr))) => {
            tracing::info!(
                pr = pr.summary.number,
                "reused the pull request an earlier attempt opened"
            );
            Ok(pr)
        }
        _ => Err(error),
    }
}

/// The part of an open's budget kept for finding a PR a timed-out POST may
/// have created.
const OPEN_LOOKUP_RESERVE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a listed or read PR is the one `request` asked for: open or
/// draft, the same head branch and base, and the commit rein pushed.
fn is_same_request(
    pr: &rein_protocol::ForgePrSummary,
    request: &ForgeNewPr,
    pushed_sha: &str,
) -> bool {
    matches!(
        pr.state,
        rein_protocol::ForgePrState::Open | rein_protocol::ForgePrState::Draft
    ) && pr.head_branch == request.head
        && pr.base_branch == request.base
        && pr
            .head_sha
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(pushed_sha.trim()))
}

/// Builds a client for one stored account.
///
/// `token` is supplied by the daemon's secret store; it is not part of
/// [`ForgeAccount`] and never crosses the wire.
pub fn client_for(account: &ForgeAccount, token: &str) -> Result<Arc<dyn Forge>> {
    client_for_with_budget(account, token, http::DEFAULT_REQUESTS_PER_MINUTE)
}

/// Builds a client with an explicit local request budget.
pub fn client_for_with_budget(
    account: &ForgeAccount,
    token: &str,
    requests_per_minute: u32,
) -> Result<Arc<dyn Forge>> {
    let client: Arc<dyn Forge> = match account.forge {
        ForgeKind::GitHub => Arc::new(GitHubClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        // A `glab` token may be an OAuth token, which GitLab reads only as
        // Bearer; a pasted token keeps `PRIVATE-TOKEN`.
        ForgeKind::GitLab if account.source == ForgeCredentialSource::GlabCli => Arc::new(
            GitLabClient::with_bearer(&account.base_url, token, requests_per_minute)?,
        ),
        ForgeKind::GitLab => Arc::new(GitLabClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        ForgeKind::Gitea => Arc::new(GiteaClient::new(
            ForgeKind::Gitea,
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        ForgeKind::Forgejo => Arc::new(GiteaClient::new(
            ForgeKind::Forgejo,
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        ForgeKind::Bitbucket => {
            // The source remembers which scheme validated at add time, so a
            // workspace access token stays Bearer after a daemon restart even
            // though the account row also carries the viewer login.
            let basic = matches!(account.source, ForgeCredentialSource::BitbucketApiToken)
                || (matches!(account.source, ForgeCredentialSource::Pat)
                    && account.username.is_some());
            Arc::new(BitbucketClient::new(
                &account.base_url,
                token,
                if basic {
                    account.username.as_deref()
                } else {
                    None
                },
                requests_per_minute,
            )?)
        }
        ForgeKind::AzureDevOps => Arc::new(AzureDevOpsClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        ForgeKind::BitbucketDataCenter => Arc::new(BitbucketDataCenterClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        ForgeKind::GitCafe => Arc::new(GitCafeClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
        // The CLI holds the login; there is no token to pass on.
        ForgeKind::CursorOrigin => Arc::new(CursorOriginClient::new(account.username.as_deref())),
        ForgeKind::TanStackSource => Arc::new(TanStackSourceClient::new(
            &account.base_url,
            token,
            requests_per_minute,
        )?),
    };
    Ok(client)
}

/// Capabilities for one forge kind, without constructing a client.
pub fn capabilities(kind: ForgeKind) -> ForgeCapabilities {
    match kind {
        ForgeKind::GitHub => ForgeCapabilities {
            device_flow: true,
            review_threads: true,
            resolve_threads: true,
            nested_replies: true,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: true,
            graphql: true,
            rerun_checks: true,
            conditional_poll: true,
            pull_request_actions: true,
            pull_request_review: true,
            pull_request_artifacts: true,
            issues: issues::capabilities(ForgeKind::GitHub),
        },
        ForgeKind::GitLab => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: true,
            nested_replies: true,
            inline_review_comments: true,
            checks: true,
            pipelines: true,
            diff_pagination: true,
            graphql: false,
            rerun_checks: true,
            conditional_poll: false,
            pull_request_actions: true,
            pull_request_review: true,
            pull_request_artifacts: true,
            issues: issues::capabilities(ForgeKind::GitLab),
        },
        ForgeKind::Gitea => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: false,
            nested_replies: false,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: false,
            graphql: false,
            rerun_checks: false,
            conditional_poll: false,
            pull_request_actions: true,
            pull_request_review: true,
            pull_request_artifacts: false,
            issues: issues::capabilities(ForgeKind::Gitea),
        },
        ForgeKind::Forgejo => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: false,
            nested_replies: false,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: false,
            graphql: false,
            rerun_checks: false,
            conditional_poll: false,
            pull_request_actions: true,
            pull_request_review: true,
            pull_request_artifacts: false,
            issues: issues::capabilities(ForgeKind::Forgejo),
        },
        ForgeKind::Bitbucket => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: true,
            nested_replies: true,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: false,
            graphql: false,
            rerun_checks: false,
            conditional_poll: false,
            pull_request_actions: false,
            pull_request_review: false,
            pull_request_artifacts: false,
            issues: issues::capabilities(ForgeKind::Bitbucket),
        },
        ForgeKind::AzureDevOps => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: true,
            nested_replies: true,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: false,
            graphql: false,
            // Re-queuing a pipeline needs the Builds API and a broader token.
            rerun_checks: false,
            conditional_poll: false,
            pull_request_actions: false,
            pull_request_review: false,
            pull_request_artifacts: false,
            issues: issues::capabilities(ForgeKind::AzureDevOps),
        },
        // Read, comment, reply and open. These forges can do more; a flag says
        // what this crate's client does, so nothing is offered that would fail.
        ForgeKind::BitbucketDataCenter
        | ForgeKind::GitCafe
        | ForgeKind::CursorOrigin
        | ForgeKind::TanStackSource => ForgeCapabilities {
            device_flow: false,
            review_threads: true,
            resolve_threads: false,
            nested_replies: true,
            inline_review_comments: true,
            checks: true,
            pipelines: false,
            diff_pagination: matches!(kind, ForgeKind::GitCafe | ForgeKind::CursorOrigin),
            graphql: false,
            rerun_checks: false,
            conditional_poll: false,
            pull_request_actions: false,
            pull_request_review: false,
            pull_request_artifacts: false,
            issues: issues::capabilities(kind),
        },
    }
}

/// Whether a forge can re-run failed checks, with the reason when it cannot.
pub fn rerun_support(kind: ForgeKind) -> rein_protocol::ForgeRerunSupport {
    let supported = capabilities(kind).rerun_checks;
    rein_protocol::ForgeRerunSupport {
        supported,
        at_head: supported,
        reason: (!supported).then(|| match kind {
            ForgeKind::Gitea | ForgeKind::Forgejo => format!(
                "{} posts CI results as commit statuses and has no re-run API; re-run it in {}'s Actions tab",
                kind.display_name(),
                kind.display_name()
            ),
            ForgeKind::Bitbucket => "Bitbucket Cloud has no API to re-run build statuses; re-run the pipeline in Bitbucket"
                .to_owned(),
            ForgeKind::AzureDevOps => "Azure DevOps can only re-queue a pipeline through the Builds API with extra scopes; re-run it in Azure Pipelines"
                .to_owned(),
            ForgeKind::BitbucketDataCenter => "Bitbucket Data Center only records the results a build server sends it; re-run the build there"
                .to_owned(),
            ForgeKind::GitCafe | ForgeKind::CursorOrigin | ForgeKind::TanStackSource => format!(
                "rein cannot re-run checks on {} yet; re-run them on its website",
                kind.display_name()
            ),
            _ => format!("{} has no API to re-run checks", kind.display_name()),
        }),
    }
}

/// One capabilities row per forge a daemon offers.
///
/// TanStack Source is a private beta, so it has a row only with
/// `tanstack_source`. A client offers the forges it finds here.
pub fn capability_entries(tanstack_source: bool) -> Vec<rein_protocol::ForgeCapabilityEntry> {
    [
        ForgeKind::GitHub,
        ForgeKind::GitLab,
        ForgeKind::Gitea,
        ForgeKind::Forgejo,
        ForgeKind::Bitbucket,
        ForgeKind::BitbucketDataCenter,
        ForgeKind::AzureDevOps,
        ForgeKind::GitCafe,
        ForgeKind::CursorOrigin,
        ForgeKind::TanStackSource,
    ]
    .into_iter()
    .filter(|forge| tanstack_source || *forge != ForgeKind::TanStackSource)
    .map(|forge| rein_protocol::ForgeCapabilityEntry {
        forge,
        capabilities: capabilities(forge),
    })
    .collect()
}

/// Crate name, used by startup diagnostics.
pub const CRATE_NAME: &str = "rein-forge";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_matrix_is_complete() {
        assert_eq!(capability_entries(true).len(), 10);
        // The private beta has no row until someone turns it on.
        let entries = capability_entries(false);
        assert_eq!(entries.len(), 9);
        assert!(
            entries
                .iter()
                .all(|entry| entry.forge != ForgeKind::TanStackSource)
        );
        assert!(capabilities(ForgeKind::GitHub).device_flow);
        assert!(!capabilities(ForgeKind::GitLab).device_flow);
        assert!(capabilities(ForgeKind::GitLab).pipelines);
        assert!(!capabilities(ForgeKind::Gitea).nested_replies);
        assert!(capabilities(ForgeKind::Bitbucket).nested_replies);
        assert!(capabilities(ForgeKind::Bitbucket).resolve_threads);
        assert!(!capabilities(ForgeKind::Gitea).resolve_threads);
        assert!(capabilities(ForgeKind::AzureDevOps).inline_review_comments);
    }

    #[test]
    fn only_github_advertises_conditional_pr_polling() {
        assert!(capabilities(ForgeKind::GitHub).conditional_poll);
        for kind in [
            ForgeKind::GitLab,
            ForgeKind::Gitea,
            ForgeKind::Forgejo,
            ForgeKind::Bitbucket,
            ForgeKind::AzureDevOps,
        ] {
            assert!(!capabilities(kind).conditional_poll, "{kind:?}");
        }
    }

    #[test]
    fn pull_request_actions_are_announced_where_a_client_has_them() {
        for entry in capability_entries(true) {
            assert_eq!(
                entry.capabilities.pull_request_actions,
                matches!(
                    entry.forge,
                    ForgeKind::GitHub | ForgeKind::GitLab | ForgeKind::Gitea | ForgeKind::Forgejo
                ),
                "{:?}",
                entry.forge
            );
        }
    }

    #[test]
    fn artifacts_are_announced_where_a_client_reads_them() {
        for entry in capability_entries(true) {
            assert_eq!(
                entry.capabilities.pull_request_artifacts,
                matches!(entry.forge, ForgeKind::GitHub | ForgeKind::GitLab),
                "{:?}",
                entry.forge
            );
        }
    }

    #[test]
    fn rerun_is_offered_only_where_the_forge_has_an_api() {
        assert!(rerun_support(ForgeKind::GitHub).supported);
        assert!(rerun_support(ForgeKind::GitLab).supported);
        for kind in [
            ForgeKind::Gitea,
            ForgeKind::Forgejo,
            ForgeKind::Bitbucket,
            ForgeKind::AzureDevOps,
            ForgeKind::BitbucketDataCenter,
            ForgeKind::GitCafe,
            ForgeKind::CursorOrigin,
            ForgeKind::TanStackSource,
        ] {
            let support = rerun_support(kind);
            assert!(!support.supported);
            assert!(
                support
                    .reason
                    .as_deref()
                    .is_some_and(|reason| !reason.is_empty()),
                "{support:?}"
            );
        }
        assert!(
            rerun_support(ForgeKind::Gitea)
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("commit statuses"))
        );
    }
}
