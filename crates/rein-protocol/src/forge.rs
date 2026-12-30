//! Forge (pull request) types shared by the daemon, the UI and the agent.
//!
//! The daemon speaks one normalised model for every supported forge so the PR
//! view never branches on the provider (ADR-001, ADR-002). Provider-specific
//! shapes — GitHub check runs, GitLab pipelines, Gitea commit statuses,
//! Bitbucket build statuses, Azure DevOps policy evaluations — are flattened
//! into [`ForgeCheck`] and [`ForgeChecks`] here. Review comments keep their
//! inline anchor (path/line/side) and their thread so the UI can render a real
//! conversation and hand it to an agent.
//!
//! Credentials never cross this contract. [`ForgeAccount`] carries only public
//! metadata; the token lives in the daemon's secret store (ADR-016).

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A supported forge implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub enum ForgeKind {
    /// github.com or a GitHub Enterprise Server (GHES) instance.
    #[serde(rename = "github")]
    GitHub,
    /// gitlab.com or a self-hosted GitLab instance.
    #[serde(rename = "gitlab")]
    GitLab,
    /// gitea.com or a self-hosted Gitea instance.
    #[serde(rename = "gitea")]
    Gitea,
    /// codeberg.org or a self-hosted Forgejo instance.
    #[serde(rename = "forgejo")]
    Forgejo,
    /// bitbucket.org (Bitbucket Cloud).
    #[serde(rename = "bitbucket")]
    Bitbucket,
    /// dev.azure.com or a legacy `*.visualstudio.com` organization (Azure
    /// DevOps Services). Azure DevOps Server is not supported.
    #[serde(rename = "azure_devops")]
    AzureDevOps,
    /// A Bitbucket Data Center server a company runs itself. It shares only a
    /// name with Bitbucket Cloud: the API, the URLs and the tokens differ.
    #[serde(rename = "bitbucket_data_center")]
    BitbucketDataCenter,
    /// git.cafe, or its staging host. GitCafe has no self-hosted installs.
    #[serde(rename = "gitcafe")]
    GitCafe,
    /// Cursor Origin: Git on origin.cursor.com, pages on cursor.com/codebase.
    #[serde(rename = "cursor_origin")]
    CursorOrigin,
    /// source.tanstack.com, a private beta. A daemon lists its capabilities
    /// only when its operator turned the integration on.
    #[serde(rename = "tanstack_source")]
    TanStackSource,
}

impl ForgeKind {
    /// Stable lowercase identifier used in routes, config keys and blobatar
    /// seeds.
    pub fn slug(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Gitea => "gitea",
            Self::Forgejo => "forgejo",
            Self::Bitbucket => "bitbucket",
            Self::AzureDevOps => "azure_devops",
            Self::BitbucketDataCenter => "bitbucket_data_center",
            Self::GitCafe => "gitcafe",
            Self::CursorOrigin => "cursor_origin",
            Self::TanStackSource => "tanstack_source",
        }
    }

    /// Human-readable name for the UI.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Forgejo => "Forgejo",
            Self::Bitbucket => "Bitbucket Cloud",
            Self::AzureDevOps => "Azure DevOps",
            Self::BitbucketDataCenter => "Bitbucket Data Center",
            Self::GitCafe => "GitCafe",
            Self::CursorOrigin => "Cursor Origin",
            Self::TanStackSource => "TanStack Source",
        }
    }

    /// Whether the forge's API opens a pull request from a branch in another
    /// repository (a fork) as `owner:branch`. The other forges name the source
    /// repository differently, and rein does not open cross-repository
    /// requests there.
    pub fn opens_pr_from_fork(self) -> bool {
        matches!(self, Self::GitHub | Self::Gitea | Self::Forgejo)
    }

    /// Parses a slug or display name.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "github" | "gh" => Some(Self::GitHub),
            "gitlab" | "gl" => Some(Self::GitLab),
            "gitea" => Some(Self::Gitea),
            "forgejo" | "codeberg" => Some(Self::Forgejo),
            "bitbucket" | "bitbucket_cloud" | "bitbucket-cloud" | "bitbucket cloud" => {
                Some(Self::Bitbucket)
            }
            "azure_devops" | "azure-devops" | "azuredevops" | "azure" | "azure devops" => {
                Some(Self::AzureDevOps)
            }
            "bitbucket_data_center"
            | "bitbucket-data-center"
            | "bitbucket data center"
            | "bitbucket_server"
            | "bitbucket server" => Some(Self::BitbucketDataCenter),
            "gitcafe" | "git.cafe" => Some(Self::GitCafe),
            "cursor_origin" | "cursor-origin" | "cursor origin" => Some(Self::CursorOrigin),
            "tanstack_source" | "tanstack-source" | "tanstack source" => Some(Self::TanStackSource),
            _ => None,
        }
    }

    /// Whether the forge supports RFC 8628 device authorization.
    ///
    /// GitHub does. The others do not expose a device grant for this use
    /// case, so they use a token the user creates or a CLI's own login.
    pub fn supports_device_flow(self) -> bool {
        matches!(self, Self::GitHub)
    }
}

/// Where a stored credential came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCredentialSource {
    /// A personal access token the user pasted into the daemon.
    Pat,
    /// A token obtained through GitHub's OAuth device flow.
    OAuthDevice,
    /// Imported from `gh auth token` after the user explicitly asked.
    GhCli,
    /// Imported from `glab auth status --show-token` after the user asked.
    GlabCli,
    /// A Bitbucket Cloud API token, sent as HTTP Basic with the Atlassian
    /// account email as the username. (App passwords were retired in July
    /// 2026 and are no longer offered.)
    #[serde(rename = "bitbucket_api_token")]
    BitbucketApiToken,
    /// A Bitbucket Cloud OAuth or workspace access token, sent as Bearer.
    #[serde(rename = "bitbucket_access_token")]
    BitbucketAccessToken,
    /// Imported from the `cafe` CLI's stored login after the user asked.
    CafeCli,
    /// Imported from the `src` CLI's stored login after the user asked.
    SrcCli,
    /// The `origin` CLI's own login. rein holds no credential: Origin binds a
    /// login to a key that stays with its CLI, so every request runs through
    /// `origin api`.
    OriginCli,
}

impl ForgeCredentialSource {
    /// Short label for the account row.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pat => "personal access token",
            Self::OAuthDevice => "OAuth device flow",
            Self::GhCli => "gh CLI",
            Self::GlabCli => "glab CLI",
            Self::BitbucketApiToken => "Bitbucket API token (email + token)",
            Self::BitbucketAccessToken => "Bitbucket access token",
            Self::CafeCli => "cafe CLI",
            Self::SrcCli => "src CLI",
            Self::OriginCli => "origin CLI",
        }
    }

    /// Whether the daemon stores a secret for the account.
    pub fn stores_token(self) -> bool {
        !matches!(self, Self::OriginCli)
    }
}

/// What a forge implementation can do.
///
/// The UI uses this to hide actions that would silently do nothing and the
/// agent context renderer uses it to explain a degraded forge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCapabilities {
    /// OAuth device authorization grant.
    pub device_flow: bool,
    /// Inline review comments grouped into resolvable threads.
    pub review_threads: bool,
    /// Threads can be resolved through the API.
    pub resolve_threads: bool,
    /// A reply stays nested under the original comment.
    pub nested_replies: bool,
    /// Review comments can be anchored to a path and line.
    pub inline_review_comments: bool,
    /// Check runs/statuses are available.
    pub checks: bool,
    /// CI is exposed as pipelines and jobs (GitLab).
    pub pipelines: bool,
    /// The API paginates diffs server-side.
    pub diff_pagination: bool,
    /// GraphQL is used for review threads.
    pub graphql: bool,
    /// Failed checks can be re-run through the API (GitHub check suites, GitLab
    /// pipelines). The other forges expose no equivalent for the PR surface,
    /// or rein does not use it yet.
    pub rerun_checks: bool,
    /// PR detail is revalidated with a conditional GET (`ETag`/`304`) on every
    /// read, so an unchanged PR costs no extra request. The watch relies on it
    /// to stay inside the rate limit.
    #[serde(default)]
    pub conditional_poll: bool,
    /// Pull requests can be merged, closed and changed. What works for one
    /// pull request comes from `ForgeGetPrLifecycle`. A daemon built before
    /// that request omits this, and a client then never sends it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub pull_request_actions: bool,
    /// A pull request's text, comments, reactions, reviewers and labels can be
    /// changed and reviews submitted. What works for one pull request comes
    /// from `ForgeGetPrReviewTools`. A daemon built before that request omits
    /// this, and a client then never sends it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub pull_request_review: bool,
    /// CI artifacts of a pull request can be listed and opened. A daemon built
    /// before those requests omits this, and a client then never sends them.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub pull_request_artifacts: bool,
    /// What this forge's issue tracker can do. `read: false` hides Issues for
    /// the account; the rest hides actions that would not work.
    #[serde(default)]
    pub issues: crate::issues::ForgeIssueCapabilities,
}

/// One configured forge account.
///
/// `account_id` is daemon-chosen and stable across restarts. There may be
/// several accounts for the same forge (work and personal, two GHES hosts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeAccount {
    /// Daemon-chosen account id.
    pub account_id: String,
    /// Forge implementation.
    pub forge: ForgeKind,
    /// Public web base URL, no trailing slash (`https://github.com`).
    pub base_url: String,
    /// Authenticated login, when the forge reports one.
    pub username: Option<String>,
    /// Human name shown beside the login.
    pub display_name: Option<String>,
    /// Scopes the token reports, for the least-privilege warning.
    pub scopes: Vec<String>,
    /// Where the credential came from.
    pub source: ForgeCredentialSource,
    /// When the account was added.
    pub created_at: DateTime<Utc>,
}

/// A repository address independent of any one remote.
///
/// `owner` may contain `/` on GitLab (nested groups); on every other forge it
/// is a single path segment. `base_url` is the public web URL; the client
/// derives the API URL from the forge kind. Azure DevOps keeps the
/// organization in `base_url` (`https://dev.azure.com/acme`) and uses `owner`
/// for the project, so [`ForgeRepoRef::web_url`] inserts the `/_git/` segment.
/// Bitbucket Data Center keeps the path its server is mounted below in
/// `base_url`, and `owner` is a project key, or `~user` for a personal project.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct ForgeRepoRef {
    /// Forge implementation.
    pub forge: ForgeKind,
    /// Public web base URL, no trailing slash.
    pub base_url: String,
    /// Owner, GitLab namespace, or Azure DevOps or Bitbucket Data Center
    /// project.
    pub owner: String,
    /// Repository name without `.git`.
    pub repo: String,
}

impl ForgeRepoRef {
    /// `owner/repo`, with nested GitLab namespaces preserved.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// Browser URL for the repository.
    pub fn web_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        match self.forge {
            ForgeKind::AzureDevOps => format!("{base}/{}/_git/{}", self.owner, self.repo),
            ForgeKind::BitbucketDataCenter => match self.owner.strip_prefix('~') {
                Some(user) => format!("{base}/users/{user}/repos/{}", self.repo),
                None => format!("{base}/projects/{}/repos/{}", self.owner, self.repo),
            },
            ForgeKind::TanStackSource => format!("{base}/@{}/{}", self.owner, self.repo),
            _ => format!("{base}/{}/{}", self.owner, self.repo),
        }
    }

    /// Browser URL for one pull request or merge request.
    ///
    /// Every forge uses some `/pull…` path except GitLab, which nests merge
    /// requests under `/-/merge_requests/`.
    pub fn pr_web_url(&self, number: u32) -> String {
        let base = self.web_url();
        match self.forge {
            ForgeKind::GitHub
            | ForgeKind::GitCafe
            | ForgeKind::CursorOrigin
            | ForgeKind::TanStackSource => format!("{base}/pull/{number}"),
            ForgeKind::GitLab => format!("{base}/-/merge_requests/{number}"),
            ForgeKind::Gitea | ForgeKind::Forgejo => format!("{base}/pulls/{number}"),
            ForgeKind::Bitbucket | ForgeKind::BitbucketDataCenter => {
                format!("{base}/pull-requests/{number}")
            }
            ForgeKind::AzureDevOps => format!("{base}/pullrequest/{number}"),
        }
    }
}

/// One repository found in a workspace's git remotes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeRemote {
    /// Git remote name (`origin`, `upstream`, ...).
    pub remote: String,
    /// Parsed repository.
    pub repo: ForgeRepoRef,
    /// Original remote URL, with any embedded credentials removed.
    pub url: String,
}

/// Which pull requests to list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ForgePrFilter {
    /// Every open pull request in the repository.
    Open,
    /// Pull requests authored by the authenticated account.
    Mine,
    /// Open pull requests where the authenticated account is a requested
    /// reviewer.
    ReviewRequested,
    /// Open pull requests whose source branch is `branch`.
    ByBranch {
        /// Source branch name.
        branch: String,
        /// Owner of the repository the branch lives in, for a request from
        /// a fork (`alice` in `alice:feature`). `None` means the listed
        /// repository's own owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        owner: Option<String>,
    },
}

/// Lifecycle state of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgePrState {
    /// Open and ready for review.
    Open,
    /// Open but marked as a draft.
    Draft,
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
}

/// Whether the forge believes the branch can merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMergeable {
    /// No conflicts reported.
    Mergeable,
    /// The forge reports conflicts.
    Conflicting,
    /// The forge has not computed it yet, or the API cannot say.
    Unknown,
}

/// Aggregate review decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewState {
    /// At least one approving review and no outstanding change request.
    Approved,
    /// A reviewer requested changes.
    ChangesRequested,
    /// Review comments without a decision.
    Commented,
    /// A review is requested but not submitted.
    Pending,
    /// A review was dismissed.
    Dismissed,
}

/// One reviewer and their current decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeReview {
    /// Reviewer login.
    pub author: String,
    /// Decision.
    pub state: ForgeReviewState,
    /// Submission time, when the review was submitted.
    pub submitted_at: Option<DateTime<Utc>>,
    /// Review body, when one was left.
    pub body: Option<String>,
}

/// One label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeLabel {
    /// Label text.
    pub name: String,
    /// Six-digit hex colour without `#`, when the forge provides one.
    pub color: Option<String>,
}

/// A row in the PR list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrSummary {
    /// Repository the PR belongs to.
    pub repo: ForgeRepoRef,
    /// PR/MR number (`#482`).
    pub number: u32,
    /// Title.
    pub title: String,
    /// Open draft merged or closed.
    pub state: ForgePrState,
    /// Author login.
    pub author: String,
    /// Source branch.
    pub head_branch: String,
    /// Target branch.
    pub base_branch: String,
    /// Head commit SHA, when known.
    pub head_sha: Option<String>,
    /// Last update on the forge.
    pub updated_at: DateTime<Utc>,
    /// When the PR merged. Set only while the state is merged; a forge that
    /// does not report the time (Bitbucket Cloud) falls back to `updated_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub merged_at: Option<DateTime<Utc>>,
    /// When the PR was closed (declined or abandoned on some forges). Set
    /// while the state is closed, and also on a merged PR when the forge
    /// reports it; a closed PR whose forge gives no time falls back to
    /// `updated_at`. A reopened PR has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub closed_at: Option<DateTime<Utc>>,
    /// Browser URL.
    pub web_url: String,
    /// Aggregate check state, when the list endpoint reports it.
    pub checks: ForgeChecksState,
    /// Aggregate review state, when known.
    pub review: ForgeReviewState,
    /// Some reviews could not be read. The verdict is not final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reviews_incomplete: Option<bool>,
    /// Whether the PR is a draft.
    pub draft: bool,
}

/// A pull request detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePullRequest {
    /// Summary fields shared with the list.
    pub summary: ForgePrSummary,
    /// Markdown body.
    pub body: String,
    /// Labels.
    pub labels: Vec<ForgeLabel>,
    /// Mergeability.
    pub mergeable: ForgeMergeable,
    /// Base commit SHA.
    pub base_sha: Option<String>,
    /// Lines added.
    pub additions: u32,
    /// Lines deleted.
    pub deletions: u32,
    /// Files changed.
    pub changed_files: u32,
    /// Whether the forge could count the changed files.
    ///
    /// `false` means the count is unknown (a diffstat page failed or hit its
    /// cap), not that the PR changes no files; clients show it as unknown.
    pub changed_files_known: bool,
    /// Whether the forge reported the line counts.
    ///
    /// `false` means additions and deletions are unknown rather than zero;
    /// clients show them as unknown instead of `+0 −0` (Azure DevOps does not
    /// report totals without downloading every file).
    pub line_counts_known: bool,
    /// Commits in the PR.
    pub commits: u32,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// Reviewers and their decisions.
    pub reviewers: Vec<ForgeReview>,
    /// Merge commit SHA when merged.
    pub merge_commit_sha: Option<String>,
}

/// One file in a diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeFileStatus {
    /// New file.
    Added,
    /// Content changed.
    Modified,
    /// Removed file.
    Deleted,
    /// Moved or renamed.
    Renamed,
    /// Copied.
    Copied,
    /// Mode or type changed.
    Changed,
    /// The forge did not classify it.
    Unknown,
}

/// One changed file with its patch.
///
/// `patch` is `None` when the forge refuses to inline it (binary, generated,
/// or over the provider's size limit). `truncated` says the patch is present
/// but incomplete; `binary` says it has no text hunks at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeFileDiff {
    /// Path after the change.
    pub path: String,
    /// Path before a rename, when different.
    pub previous_path: Option<String>,
    /// Change kind.
    pub status: ForgeFileStatus,
    /// Lines added.
    pub additions: u32,
    /// Lines deleted.
    pub deletions: u32,
    /// Unified diff hunks, when available.
    pub patch: Option<String>,
    /// The file has no text patch.
    pub binary: bool,
    /// The forge truncated the patch.
    pub truncated: bool,
}

/// One page of a diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeDiffPage {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// Files in this page.
    pub files: Vec<ForgeFileDiff>,
    /// Page number, starting at 1.
    pub page: u32,
    /// Page size requested.
    pub per_page: u32,
    /// Another page exists.
    pub has_more: bool,
}

/// Which side of a diff an inline comment anchors to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeDiffSide {
    /// The old file.
    Left,
    /// The new file.
    Right,
    /// The forge did not report a side.
    Unknown,
}

/// One inline review comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeReviewComment {
    /// Provider comment id, as a string so any provider fits.
    pub comment_id: String,
    /// Thread/discussion id this comment belongs to.
    pub thread_id: Option<String>,
    /// Author login.
    pub author: String,
    /// Markdown body.
    pub body: String,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// Last edit, when edited.
    pub updated_at: Option<DateTime<Utc>>,
    /// Browser URL.
    pub web_url: Option<String>,
    /// File path the comment anchors to.
    pub path: String,
    /// Line number, when the forge reports one.
    pub line: Option<u32>,
    /// Side of the diff.
    pub side: ForgeDiffSide,
    /// Comment this is a reply to, when known.
    pub in_reply_to: Option<String>,
}

/// A resolved-or-open inline thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeReviewThread {
    /// Provider thread id.
    pub thread_id: String,
    /// File path.
    pub path: String,
    /// Line number, when known.
    pub line: Option<u32>,
    /// Side of the diff.
    pub side: ForgeDiffSide,
    /// Whether the conversation is resolved.
    pub resolved: bool,
    /// The anchored code is no longer in the diff.
    pub outdated: bool,
    /// Comments in chronological order.
    pub comments: Vec<ForgeReviewComment>,
}

/// A general (non-inline) comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeComment {
    /// Provider comment id.
    pub comment_id: String,
    /// Author login.
    pub author: String,
    /// Markdown body.
    pub body: String,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// Last edit, when edited.
    pub updated_at: Option<DateTime<Utc>>,
    /// Browser URL.
    pub web_url: Option<String>,
}

/// Everything the conversation tab needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCommentPage {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// General comments, oldest first.
    pub comments: Vec<ForgeComment>,
    /// Inline threads, oldest first.
    pub threads: Vec<ForgeReviewThread>,
    /// Submitted reviews and their decisions.
    pub reviews: Vec<ForgeReview>,
    /// The forge has more comments than this page returned.
    pub has_more: bool,
}

/// One check, job or commit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCheckStatus {
    /// Waiting in a queue.
    Queued,
    /// Running.
    InProgress,
    /// Finished successfully.
    Success,
    /// Finished with a failure.
    Failure,
    /// Finished without a verdict.
    Neutral,
    /// Cancelled by a user or the forge.
    Cancelled,
    /// Skipped by a condition.
    Skipped,
    /// Exceeded its time limit.
    TimedOut,
    /// Needs a manual action before it can run.
    ActionRequired,
    /// The forge reported an unknown state.
    Unknown,
}

impl ForgeCheckStatus {
    /// Whether the check is still running or queued.
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::InProgress | Self::ActionRequired)
    }

    /// Whether the check failed.
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failure | Self::TimedOut | Self::Cancelled)
    }

    /// Whether the check passed.
    pub fn is_success(self) -> bool {
        matches!(self, Self::Success | Self::Neutral | Self::Skipped)
    }
}

/// The aggregate state of a PR's checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeChecksState {
    /// Every check finished successfully.
    Passing,
    /// At least one check failed.
    Failing,
    /// Checks are still running.
    Pending,
    /// The forge reports no checks, or cannot report them.
    Unknown,
}

/// One check entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCheck {
    /// Workflow/job/context name.
    pub name: String,
    /// Current state.
    pub status: ForgeCheckStatus,
    /// Log or details URL.
    pub details_url: Option<String>,
    /// One-line description.
    pub description: Option<String>,
    /// When it started.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// Wall time in milliseconds, when both ends are known.
    pub duration_ms: Option<u64>,
    /// Whether the forge requires this check before merging. `None` when the
    /// forge or the token cannot say (GitHub without read access to the branch
    /// rules, a Gitea token that is not an admin).
    #[serde(default)]
    pub required: Option<bool>,
    /// `Some(true)` for a required check the branch rules name but the forge
    /// has not reported for this commit yet. It is listed as queued so the PR
    /// never reads as passing before it runs; a client words it as "expected".
    /// Absent from a daemon that predates it, and for every reported check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected: Option<bool>,
}

/// Whether the forge can re-run a PR's failed checks, and why not if it can't.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeRerunSupport {
    /// The forge exposes a re-run API for this check source.
    pub supported: bool,
    /// Why it does not, worded for a tooltip. `None` when supported.
    pub reason: Option<String>,
    /// `ForgeRerunChecks.expected_head` is honoured. A daemon built before it
    /// omits this and re-runs the newest commit's checks, whatever was seen.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub at_head: bool,
}

/// The checks tab and the agent context summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeChecks {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// Commit the checks ran against.
    pub head_sha: String,
    /// Aggregate state.
    pub state: ForgeChecksState,
    /// Total checks.
    pub total: u32,
    /// Checks that passed.
    pub passed: u32,
    /// Checks that failed.
    pub failed: u32,
    /// Checks still running.
    pub pending: u32,
    /// The checks themselves.
    pub checks: Vec<ForgeCheck>,
    /// Whether "Re-run failed" can work on this forge.
    pub rerun: ForgeRerunSupport,
    /// When the daemon fetched this snapshot.
    pub updated_at: DateTime<Utc>,
}

/// One commit of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCommit {
    /// Full commit id.
    pub sha: String,
    /// First line of the message.
    pub title: String,
    /// The rest of the message, when there is one.
    pub body: Option<String>,
    /// Author name as recorded in the commit.
    pub author: String,
    /// Forge login of the author, when the forge links one.
    pub author_login: Option<String>,
    /// When the commit was authored.
    pub authored_at: Option<DateTime<Utc>>,
    /// Web page of the commit.
    pub web_url: Option<String>,
}

/// The Commits tab: a PR's commits, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCommits {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The commits, oldest first, as far as the forge returned them.
    pub commits: Vec<ForgeCommit>,
    /// The PR has more commits than were fetched.
    pub truncated: bool,
}

/// What the forge says about one repository: the facts a fork's pull
/// request needs, which no local git configuration can prove.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeRepoInfo {
    /// The repository described.
    pub repo: ForgeRepoRef,
    /// Its default branch on the forge.
    pub default_branch: Option<String>,
    /// The repository it was forked from, when the forge says it is a fork.
    pub parent: Option<ForgeRepoParent>,
}

/// The repository a fork was made from, as the forge reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeRepoParent {
    /// The parent repository.
    pub repo: ForgeRepoRef,
    /// The parent's default branch, which a pull request from the fork targets.
    pub default_branch: Option<String>,
}

/// How a pull request's commits land on its base branch (ADR-266).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMergeMethod {
    /// Every commit, joined by a merge commit.
    Merge,
    /// One new commit with all the changes.
    Squash,
    /// Every commit replayed onto the base, without a merge commit.
    Rebase,
    /// Replayed onto the base, then joined by a merge commit.
    RebaseMerge,
    /// The base branch moves to the head commit; no commit is made.
    FastForward,
}

/// A decision on a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewVerdict {
    /// The changes may merge.
    Approve,
    /// Something must change first; it needs a body saying what.
    RequestChanges,
}

/// One action a person takes on a pull request (ADR-266).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ForgePrAction {
    /// Merge it.
    Merge {
        /// One of [`ForgePrActions::merge_methods`].
        method: ForgeMergeMethod,
    },
    /// Submit a review.
    Review {
        /// The decision.
        verdict: ForgeReviewVerdict,
        /// Markdown body; may be empty for an approval.
        #[serde(default)]
        body: String,
    },
    /// Close it without merging.
    Close,
    /// Open a closed one again.
    Reopen,
    /// Take a draft out of draft.
    MarkReady,
    /// Resolve a review thread, or open it again.
    ResolveThread {
        /// [`ForgeReviewThread::thread_id`].
        thread_id: String,
        /// `false` opens the thread again.
        resolved: bool,
    },
}

/// Why an action on a pull request is unavailable now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgeActionBlock {
    /// It makes no sense in the pull request's state (reopening an open
    /// one); a client leaves the action out.
    NotApplicable,
    /// The forge's API, or this kind of pull request there, cannot do it.
    Unsupported,
    /// The account may not do it on this repository.
    NotPermitted,
    /// The account's token lacks the scope.
    TokenScope,
    /// The account opened the pull request, and the forge takes no review
    /// from its author.
    OwnPullRequest,
    /// The account already approved it.
    AlreadyApproved,
    /// It is a draft.
    Draft,
    /// It conflicts with its base branch.
    Conflicts,
    /// The forge is still working out whether it can merge.
    Checking,
    /// A required check has not passed.
    RequiredChecks,
    /// The branch rules ask for something that is still missing (a review, a
    /// check, a resolved thread); the forge does not say which.
    Rules,
    /// The branch must be brought up to date with its base first.
    Behind,
    /// The base branch merges only through a merge queue.
    MergeQueue,
    /// The forge says it cannot merge now and gives no reason.
    NotMergeable,
    /// A reason a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// Whether one action is available, and why not when it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeActionSupport {
    /// The action can be sent.
    pub available: bool,
    /// Why it cannot. `None` when it can.
    pub block: Option<ForgeActionBlock>,
}

impl ForgeActionSupport {
    /// The action can be sent.
    pub const YES: Self = Self {
        available: true,
        block: None,
    };

    /// The action cannot be sent, for `block`.
    pub const fn no(block: ForgeActionBlock) -> Self {
        Self {
            available: false,
            block: Some(block),
        }
    }

    /// Available unless there is a block.
    pub fn unless(block: Option<ForgeActionBlock>) -> Self {
        block.map_or(Self::YES, Self::no)
    }
}

/// What the account can do on a pull request now (ADR-266).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgePrActions {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The head commit this answer was read for.
    pub head_sha: String,
    /// The repository the head branch lives in when it is another one (a
    /// fork), as the forge names it.
    pub head_repo: Option<String>,
    /// The methods the repository and the base branch's rules allow, the
    /// forge's default first.
    pub merge_methods: Vec<ForgeMergeMethod>,
    /// Merging.
    pub merge: ForgeActionSupport,
    /// Approving.
    pub approve: ForgeActionSupport,
    /// Requesting changes.
    pub request_changes: ForgeActionSupport,
    /// Closing.
    pub close: ForgeActionSupport,
    /// Reopening. `unsupported` on an open pull request means that closing
    /// it is final.
    pub reopen: ForgeActionSupport,
    /// Taking it out of draft.
    pub mark_ready: ForgeActionSupport,
    /// Resolving review threads and opening them again.
    pub resolve_threads: ForgeActionSupport,
    /// Starting a thread on it in its own worktree.
    pub start: ForgeActionSupport,
}

/// Something the person should know about an action that went through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ForgePrNotice {
    /// The review counts, but the forge did not take the comment that goes
    /// with it.
    CommentNotPosted,
    /// The forge accepted the merge and is still completing it.
    StillMerging,
    /// A notice a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// A title/body pair for a new pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeNewPr {
    /// Title.
    pub title: String,
    /// Markdown body.
    pub body: String,
    /// Source branch, already pushed.
    pub head: String,
    /// The repository `head` lives in when it is not the one the request
    /// opens on (a fork). GitHub, Gitea and Forgejo send `owner:branch`;
    /// the other forges refuse it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub head_repo: Option<ForgeRepoRef>,
    /// Target branch.
    pub base: String,
    /// Open as a draft. GitLab and Gitea have no draft field, so the client
    /// marks the title with `Draft:` or `WIP:` instead (and never prefixes one
    /// twice); GitCafe makes the request a draft right after opening it.
    #[serde(default)]
    pub draft: bool,
}

/// Where a PR handoff should create a thread when none is linked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeAgentTarget {
    /// Host that runs the harness.
    pub host: crate::ids::HostId,
    /// Harness to use.
    pub harness: crate::common::HarnessKind,
    /// Model slug.
    pub model: String,
    /// Absolute workspace path.
    pub workspace_path: String,
}

/// Result of handing a PR to an agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeHandoff {
    /// Thread that received the context.
    pub thread_id: crate::ids::ThreadId,
    /// First turn, when the handoff created the thread.
    pub turn_id: Option<crate::ids::TurnId>,
    /// The markdown context block that was sent.
    pub context: String,
    /// The PR summary at handoff time.
    pub pr: ForgePrSummary,
}

/// A pull request linked to a thread.
///
/// The link itself is durable metadata (account, repository and number). The
/// summary is the state last read from the forge, so a failed read is visible
/// as `summary: None` with `error` set rather than as stale or invented state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadPullRequest {
    /// Repository the PR belongs to.
    pub repo: ForgeRepoRef,
    /// PR/MR number.
    pub number: u32,
    /// Forge account the daemon reads it with.
    pub account_id: String,
    /// Latest state read from the forge.
    pub summary: Option<ForgePrSummary>,
    /// Why the latest read failed, when it did.
    pub error: Option<String>,
    /// The thread is watching this PR for changes.
    pub watching: bool,
    /// Something the watch cannot do, said plainly so the UI can show it
    /// beside the watch state. `None` when the watch covers every trigger.
    ///
    /// Today this is set when the account's login is unknown: comment and
    /// review triggers need it to tell the person's own words from someone
    /// else's, and pretending every author is someone else would wake the
    /// agent for its own comments.
    #[serde(default)]
    pub watch_notice: Option<String>,
    /// When the link was created.
    pub linked_at: DateTime<Utc>,
}

/// One thread that links to a pull request, for the PR page's reverse lookup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PrLinkedThread {
    /// Thread that holds the link.
    pub thread_id: crate::ids::ThreadId,
    /// Thread title, so the PR page can render a row without listing threads.
    pub title: String,
    /// The thread is watching this PR.
    pub watching: bool,
}

/// A capabilities row for one forge.
///
/// This list has only ever described forges, and older clients still read it
/// that way, so Linear's capabilities travel in
/// [`crate::ResponseBody::ForgeAccounts`]'s separate `linear` field instead of
/// widening `forge`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeCapabilityEntry {
    /// Forge the row describes.
    pub forge: ForgeKind,
    /// What it supports.
    pub capabilities: ForgeCapabilities,
}

/// A started device authorization the client can poll.
///
/// The device code itself never crosses this contract; the daemon keeps it and
/// only hands the client the short code and verification URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeDeviceFlow {
    /// Opaque id used to poll for completion.
    pub flow_id: String,
    /// Short code the user types at `verification_uri`.
    pub user_code: String,
    /// URL the user visits.
    pub verification_uri: String,
    /// Seconds until the code expires.
    #[ts(type = "number")]
    pub expires_in: u64,
    /// Suggested seconds between polls.
    #[ts(type = "number")]
    pub interval: u64,
}

/// One poll of a device authorization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeDeviceFlowStatus {
    /// The user has not approved yet.
    Pending {
        /// Seconds to wait before polling again.
        #[ts(type = "number")]
        interval: u64,
    },
    /// The forge asked the client to slow down.
    SlowDown {
        /// Seconds to wait before polling again.
        #[ts(type = "number")]
        interval: u64,
    },
    /// The user approved and the account was stored.
    Complete {
        /// The stored account (never the token).
        account: ForgeAccount,
    },
    /// The code expired; start a new flow.
    Expired,
    /// The user denied the authorization.
    Denied {
        /// Provider or daemon explanation.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr_end_times_are_left_out_when_absent_and_default_when_missing() {
        let open = ForgePrSummary {
            reviews_incomplete: None,
            repo: ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: "owner".into(),
                repo: "repo".into(),
            },
            number: 7,
            title: "Fix".into(),
            state: ForgePrState::Open,
            author: "someone".into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            head_sha: None,
            updated_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            merged_at: None,
            closed_at: None,
            web_url: "https://github.com/owner/repo/pull/7".into(),
            checks: ForgeChecksState::Unknown,
            review: ForgeReviewState::Pending,
            draft: false,
        };
        let json = serde_json::to_value(&open).unwrap();
        assert!(json.get("merged_at").is_none(), "{json}");
        assert!(json.get("closed_at").is_none(), "{json}");
        // An older daemon's payload has neither field.
        let parsed: ForgePrSummary = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, open);

        let merged = ForgePrSummary {
            state: ForgePrState::Merged,
            merged_at: Some("2026-01-02T00:00:00Z".parse().unwrap()),
            ..open
        };
        let json = serde_json::to_value(&merged).unwrap();
        assert_eq!(json["merged_at"], "2026-01-02T00:00:00Z");
        assert!(json.get("closed_at").is_none(), "{json}");
        assert_eq!(
            serde_json::from_value::<ForgePrSummary>(json).unwrap(),
            merged
        );
    }

    #[test]
    fn forge_kinds_round_trip_stable_slugs() {
        for kind in [
            ForgeKind::GitHub,
            ForgeKind::GitLab,
            ForgeKind::Gitea,
            ForgeKind::Forgejo,
            ForgeKind::Bitbucket,
            ForgeKind::AzureDevOps,
            ForgeKind::BitbucketDataCenter,
            ForgeKind::GitCafe,
            ForgeKind::CursorOrigin,
            ForgeKind::TanStackSource,
        ] {
            assert_eq!(ForgeKind::parse(kind.slug()), Some(kind));
            assert_eq!(ForgeKind::parse(kind.display_name()), Some(kind));
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, format!("\"{}\"", kind.slug()));
        }
        assert_eq!(
            ForgeKind::parse("Bitbucket Cloud"),
            Some(ForgeKind::Bitbucket)
        );
        assert_eq!(ForgeKind::parse("azure"), Some(ForgeKind::AzureDevOps));
    }

    #[test]
    fn azure_repo_urls_keep_the_git_segment() {
        let repo = ForgeRepoRef {
            forge: ForgeKind::AzureDevOps,
            base_url: "https://dev.azure.com/acme".into(),
            owner: "platform".into(),
            repo: "widget".into(),
        };
        assert_eq!(
            repo.web_url(),
            "https://dev.azure.com/acme/platform/_git/widget"
        );
    }

    #[test]
    fn repo_full_name_keeps_gitlab_namespaces() {
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitLab,
            base_url: "https://gitlab.com".into(),
            owner: "team/platform".into(),
            repo: "api".into(),
        };
        assert_eq!(repo.full_name(), "team/platform/api");
        assert_eq!(repo.web_url(), "https://gitlab.com/team/platform/api");
        assert_eq!(
            repo.pr_web_url(7),
            "https://gitlab.com/team/platform/api/-/merge_requests/7"
        );
    }

    #[test]
    fn pr_web_urls_follow_each_forges_shape() {
        let repo = |forge| ForgeRepoRef {
            forge,
            base_url: "https://example.test".into(),
            owner: "owner".into(),
            repo: "repo".into(),
        };
        assert_eq!(
            repo(ForgeKind::GitHub).pr_web_url(12),
            "https://example.test/owner/repo/pull/12"
        );
        assert_eq!(
            repo(ForgeKind::Gitea).pr_web_url(12),
            "https://example.test/owner/repo/pulls/12"
        );
        assert_eq!(
            repo(ForgeKind::Forgejo).pr_web_url(12),
            "https://example.test/owner/repo/pulls/12"
        );
        assert_eq!(
            repo(ForgeKind::Bitbucket).pr_web_url(12),
            "https://example.test/owner/repo/pull-requests/12"
        );
        let azure = ForgeRepoRef {
            forge: ForgeKind::AzureDevOps,
            base_url: "https://dev.azure.com/acme".into(),
            owner: "project".into(),
            repo: "api".into(),
        };
        assert_eq!(
            azure.pr_web_url(12),
            "https://dev.azure.com/acme/project/_git/api/pullrequest/12"
        );
    }

    #[test]
    fn newer_forges_keep_their_own_addresses() {
        let url = |forge, base_url: &str, owner: &str| {
            ForgeRepoRef {
                forge,
                base_url: base_url.into(),
                owner: owner.into(),
                repo: "shop".into(),
            }
            .pr_web_url(7)
        };
        // The path the server is mounted below stays in front.
        let server = "https://acme.test/bitbucket";
        assert_eq!(
            url(ForgeKind::BitbucketDataCenter, server, "WEB"),
            "https://acme.test/bitbucket/projects/WEB/repos/shop/pull-requests/7"
        );
        assert_eq!(
            url(ForgeKind::BitbucketDataCenter, server, "~ada"),
            "https://acme.test/bitbucket/users/ada/repos/shop/pull-requests/7"
        );
        assert_eq!(
            url(ForgeKind::GitCafe, "https://git.cafe", "acme"),
            "https://git.cafe/acme/shop/pull/7"
        );
        assert_eq!(
            url(
                ForgeKind::CursorOrigin,
                "https://cursor.com/codebase",
                "acme"
            ),
            "https://cursor.com/codebase/acme/shop/pull/7"
        );
        assert_eq!(
            url(
                ForgeKind::TanStackSource,
                "https://source.tanstack.com",
                "acme"
            ),
            "https://source.tanstack.com/@acme/shop/pull/7"
        );
    }

    #[test]
    fn only_the_origin_cli_keeps_its_own_credential() {
        for source in [
            ForgeCredentialSource::Pat,
            ForgeCredentialSource::GhCli,
            ForgeCredentialSource::CafeCli,
            ForgeCredentialSource::SrcCli,
        ] {
            assert!(source.stores_token(), "{source:?}");
        }
        assert!(!ForgeCredentialSource::OriginCli.stores_token());
        assert_eq!(
            serde_json::to_string(&ForgeCredentialSource::OriginCli).unwrap(),
            "\"origin_cli\""
        );
    }

    #[test]
    fn filter_is_internally_tagged() {
        let value = serde_json::to_value(ForgePrFilter::ByBranch {
            branch: "rein/fix".into(),
            owner: None,
        })
        .unwrap();
        assert_eq!(value["type"], "by_branch");
        assert_eq!(value["branch"], "rein/fix");
    }

    #[test]
    fn a_pr_action_is_tagged_and_an_unknown_block_still_parses() {
        let action = ForgePrAction::Merge {
            method: ForgeMergeMethod::RebaseMerge,
        };
        let value = serde_json::to_value(&action).unwrap();
        assert_eq!(value["type"], "merge");
        assert_eq!(value["method"], "rebase_merge");
        assert_eq!(
            serde_json::from_value::<ForgePrAction>(serde_json::json!({
                "type": "review", "verdict": "approve"
            }))
            .unwrap(),
            ForgePrAction::Review {
                verdict: ForgeReviewVerdict::Approve,
                body: String::new(),
            }
        );
        let support: ForgeActionSupport = serde_json::from_value(serde_json::json!({
            "available": false, "block": "a_later_reason"
        }))
        .unwrap();
        assert_eq!(support.block, Some(ForgeActionBlock::Unknown));
    }

    #[test]
    fn check_status_classes_are_exclusive() {
        assert!(ForgeCheckStatus::InProgress.is_pending());
        assert!(ForgeCheckStatus::Failure.is_failure());
        assert!(ForgeCheckStatus::Success.is_success());
        assert!(!ForgeCheckStatus::Unknown.is_success());
    }

    #[test]
    fn an_older_capability_row_without_issue_fields_still_deserialises() {
        let value = serde_json::json!({
            "device_flow": true,
            "review_threads": true,
            "resolve_threads": true,
            "nested_replies": true,
            "inline_review_comments": true,
            "checks": true,
            "pipelines": false,
            "diff_pagination": true,
            "graphql": true,
            "rerun_checks": true,
            "conditional_poll": true
        });
        let capabilities: ForgeCapabilities = serde_json::from_value(value).unwrap();
        assert!(!capabilities.issues.read);
        assert!(!capabilities.issues.write);
    }
}
