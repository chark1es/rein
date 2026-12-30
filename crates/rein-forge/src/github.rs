//! GitHub (github.com and GitHub Enterprise Server) client.
//!
//! REST handles listing, detail, diffs, comments and checks. GraphQL adds the
//! review and check state the REST PR lists leave out, and is used for review
//! threads because REST exposes flat inline comments with no thread
//! id and no resolved flag; the GraphQL `reviewThreads` connection has both.
//! If GraphQL is unavailable (very old GHES), the client falls back to grouping
//! REST comments by reply chain.

use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use chrono::Utc;
use rein_protocol::{
    ForgeActionBlock, ForgeCapabilities, ForgeCheck, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff, ForgeFileStatus,
    ForgeIssue, ForgeIssueComment, ForgeIssueCommentPage, ForgeIssueFilter, ForgeIssuePage,
    ForgeIssueUpdate, ForgeKind, ForgeLabel, ForgeMergeMethod, ForgeMergeable, ForgeNewPr,
    ForgePrAction, ForgePrActions, ForgePrFilter, ForgePrNotice, ForgePrState, ForgePrSummary,
    ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment, ForgeReviewState,
    ForgeReviewThread, ForgeReviewVerdict,
};
use reqwest::Method;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::actions::{PrFacts, approved_head, refused, same_head};
use crate::common::{
    RequiredSyntax, aggregate_review, duration_ms, end_times, finish_checks, fork_name,
    github_check_status, latest_verdicts, lenient_datetime, map_commit_gh_like, mark_required,
    optional_deadline, optional_read, optional_text, parse_datetime, parse_optional_datetime, text,
    validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, auth_header, next_link};
use crate::pulls::{check_head, full_sha};
use crate::remote::{api_base_url, validate_base_url};
use crate::signals::{github_removal_reason, github_removed_by_merge, optional};
use crate::{
    Forge, ForgeViewer, MergeQueueHistory, MergeQueueRemoval, PendingApproval, PrPage,
    PrWatchSignals,
};

mod artifacts;
mod pr_actions;
mod pr_review;
mod pull_requests;
mod stacks;

/// Pages per check source and commit (100 rows each).
const CHECK_PAGES: usize = 10;

/// Pages of branch rules or workflow runs read before the list counts as
/// incomplete (100 rows each).
const LINKED_PAGES: usize = 10;

/// Held runs whose environments are read per watch poll. A run past this is
/// still reported, without its environment.
const HELD_RUN_READS: usize = 10;

enum CheckSource {
    Runs,
    Statuses,
}

/// How long a branch-protection read that found no rule (or no access) is
/// trusted.
const RULES_MISS_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

#[derive(Default)]
struct Snapshot {
    pr: Arc<tokio::sync::OnceCell<Result<Value>>>,
    reviews: Arc<ReviewRead>,
    // Only used within a single explicit PR read, after paging checks.
    verified: tokio::sync::OnceCell<VerifiedChecks>,
}

enum WorkflowRead {
    Unread,
    Read(Option<Vec<Value>>),
}

struct VerifiedChecks {
    pr: Value,
    strict: Option<bool>,
    workflows: WorkflowRead,
    // The public log URL can differ from the job's Actions URL.
    running: std::collections::HashSet<String>,
}

struct CheckTarget {
    sha: String,
    // The target query also confirmed every field checked by REST.
    confirmed: bool,
}

#[derive(Default)]
struct ReviewRead {
    complete: tokio::sync::OnceCell<Result<Vec<ForgeReview>>>,
    // Only while there is another page. A detail can time out while
    // comments on the same snapshot are still waiting for that page.
    partial: Mutex<Vec<ForgeReview>>,
}

fn pending<T>(part: &Arc<tokio::sync::OnceCell<T>>) -> Arc<tokio::sync::OnceCell<T>> {
    if part.initialized() {
        Arc::default()
    } else {
        part.clone()
    }
}

type SnapshotKey = (String, Option<std::time::Instant>, bool, u64);

tokio::task_local! {
    static READ: (u64,Mutex<Vec<Arc<Snapshot>>>);
}

/// Keep the initial GitHub PR and reviews through a multi-section read.
/// A second scope always starts fresh for the final head check.
pub async fn pr_snapshot<F: std::future::Future>(read: F) -> F::Output {
    use std::sync::atomic::{AtomicU64, Ordering};
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    READ.scope(
        (GENERATION.fetch_add(1, Ordering::Relaxed), Mutex::default()),
        read,
    )
    .await
}

/// GitHub REST and GraphQL client.
pub struct GitHubClient {
    http: ForgeHttp,
    snapshots: Mutex<std::collections::HashMap<SnapshotKey, Weak<Snapshot>>>,
    api: String,
    graphql: String,
    base_url: String,
    /// Branch-protection URLs that answered `403`/`404`, and when.
    rules_misses: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl GitHubClient {
    /// Builds a client for one account. An empty token makes anonymous
    /// requests, which is enough for a read-only public-repository check.
    pub fn new(base_url: &str, token: &str, requests_per_minute: u32) -> Result<Self> {
        let base_url = validate_base_url(base_url)?;
        let api = api_base_url(ForgeKind::GitHub, &base_url);
        let graphql = graphql_url(&base_url);
        let auth = if token.trim().is_empty() {
            None
        } else {
            auth_header("authorization", &format!("Bearer {}", token.trim()))
        };
        let http = ForgeHttp::new(
            ForgeKind::GitHub,
            &base_url,
            auth,
            "application/vnd.github+json",
            requests_per_minute,
        )?;
        Ok(Self {
            http,
            snapshots: Mutex::default(),
            api,
            graphql,
            base_url,
            rules_misses: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    fn repo_url(&self, repo: &ForgeRepoRef) -> String {
        format!(
            "{}/repos/{}/{}",
            self.api,
            encode_segment(&repo.owner),
            encode_segment(&repo.repo)
        )
    }

    async fn get_json(&self, url: &str) -> Result<Value> {
        self.http.get_json(url).await
    }

    async fn get_all(&self, url: &str, max_pages: usize) -> Result<Vec<Value>> {
        self.pages(url, max_pages, false, None).await
    }

    // A later dismissal can reverse an earlier approval. Never calculate
    // a verdict or offer an action from just the beginning of the history.
    async fn review_pages(&self, url: &str) -> Result<Vec<Value>> {
        self.pages(url, LINKED_PAGES, true, None).await
    }

    // A list or detail may show what was read. A merge must know the
    // review history was complete, including on a retry from an old app.
    async fn require_reviews(&self, repo: &ForgeRepoRef, number: u32) -> Result<()> {
        let url = format!(
            "{}/pulls/{number}/reviews?per_page=100",
            self.repo_url(repo)
        );
        self.review_pages(&url).await.map(|_| ()).map_err(|error| {
            ForgeError::Conflict(format!(
                "The reviews of #{} could not all be read. Refresh before merging. {}",
                number, error
            ))
        })
    }

    async fn pages(
        &self,
        url: &str,
        max_pages: usize,
        reviews: bool,
        progress: Option<&ReviewRead>,
    ) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        let mut next = Some(url.to_owned());
        let mut page = 0;
        while let Some(current) = next {
            page += 1;
            if page > max_pages {
                if reviews {
                    return Err(ForgeError::Parse("GitHub returned more review pages than can be read. The review verdict is incomplete.".into()));
                }
                break;
            }
            // Conditional: an unchanged list answers `304`, which GitHub
            // does not count against the quota; the cached page keeps its
            // `Link`, so paging still works.
            let response = self.http.request(Method::GET, &current, None, true).await?;
            let following = self.http.next_page(&response.headers, &current)?;
            let value = self.http.json(response)?;
            // Not the end of the list: a watch would take every row that is
            // missing here for a new one on the next read.
            let array = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("GitHub returned no list".into()))?;
            if reviews && array.iter().any(|v| review_state(v).is_none()) {
                return Err(ForgeError::Parse(
                    "GitHub returned an unreadable review. The review verdict is incomplete."
                        .into(),
                ));
            }
            if let Some(progress) = progress
                && following.is_some()
            {
                progress
                    .partial
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(array.iter().filter_map(map_review));
            }
            values.extend(array.iter().cloned());
            next = following;
        }
        Ok(values)
    }

    // An account owns its own map. Ordinary panel requests share only
    // in-flight reads. No completed response survives the last reader.
    fn snapshot(&self, repo: &ForgeRepoRef, number: u32) -> Arc<Snapshot> {
        let generation = READ.try_with(|(id, _)| *id).unwrap_or_default();
        let key = (
            format!("{}/pulls/{number}", self.repo_url(repo)),
            self.http.write_generation(),
            crate::http::current_priority() == crate::http::Priority::Background,
            generation,
        );
        let mut map = self.snapshots.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, snapshot| snapshot.strong_count() > 0);
        let slot = map.entry(key).or_default();
        let snapshot = match slot.upgrade() {
            // Only an explicit multi-section read may use finished parts.
            Some(snapshot) if generation != 0 => return snapshot,
            Some(previous) => Arc::new(Snapshot {
                verified: Default::default(),
                pr: pending(&previous.pr),
                reviews: if previous.reviews.complete.initialized() {
                    Arc::default()
                } else {
                    previous.reviews.clone()
                },
            }),
            None => Arc::new(Snapshot::default()),
        };
        *slot = Arc::downgrade(&snapshot);
        let _ = READ.try_with(|(_, held)| {
            held.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(snapshot.clone())
        });
        snapshot
    }

    async fn fetch_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.get_json(&format!("{}/pulls/{number}", self.repo_url(repo)))
            .await
    }

    async fn fetch_reviews(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        progress: &ReviewRead,
    ) -> Result<Vec<ForgeReview>> {
        let url = format!(
            "{}/pulls/{number}/reviews?per_page=100",
            self.repo_url(repo)
        );
        progress
            .partial
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let values = self.pages(&url, LINKED_PAGES, true, Some(progress)).await?;
        progress
            .partial
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(values.iter().filter_map(map_review).collect())
    }

    /// The PR's review threads with their resolved flags, and whether any
    /// thread has more comments than were read. `None` when GraphQL is not
    /// available to this token (an old GHES, a missing scope), so the caller
    /// falls back to REST. A rate limit, a 5xx or a network failure is an
    /// error: the resolved flags are then unknown, and showing every thread
    /// as open would tell the agent to address threads already resolved.
    async fn review_threads(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Option<(Vec<ForgeReviewThread>, bool)>> {
        let query = r#"
query($owner: String!, $repo: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          isResolved
          isOutdated
          path
          line
          originalLine
          diffSide
          comments(first: 100) {
            pageInfo { hasNextPage }
            nodes {
              id
              databaseId
              body
              createdAt
              updatedAt
              url
              author { __typename login }
              replyTo { id }
            }
          }
        }
      }
    }
  }
}"#;
        let mut threads = Vec::new();
        let mut truncated = false;
        let mut cursor: Option<String> = None;
        let mut cursors = std::collections::HashSet::new();
        loop {
            let body = json!({
                "query": query,
                "variables": {
                    "owner": repo.owner,
                    "repo": repo.repo,
                    "number": number,
                    "cursor": cursor,
                }
            });
            let value = match self.http.post_json(&self.graphql, &body).await {
                Ok(value) => value,
                // Only before any thread data arrived: a REST fallback after
                // that would drop the resolution flags already read.
                Err(
                    ForgeError::Unauthorized { .. }
                    | ForgeError::Forbidden { .. }
                    | ForgeError::NotFound(_),
                ) if cursor.is_none() => return Ok(None),
                Err(error) => return Err(error),
            };
            if let Some(error) = graphql_rate_limit(&value) {
                return Err(error);
            }
            let connection = &value["data"]["repository"]["pullRequest"]["reviewThreads"];
            let invalid = || ForgeError::Parse("incomplete GitHub review threads".into());
            if let Some(errors) = value.get("errors") {
                let errors = errors.as_array().ok_or_else(invalid)?;
                if !errors.is_empty() {
                    // Once GraphQL has supplied thread data, falling back to
                    // REST would discard its resolution flags.
                    if cursor.is_none()
                        && connection.is_null()
                        && errors.iter().all(|error| {
                            matches!(
                                error["type"].as_str(),
                                Some("FORBIDDEN" | "NOT_FOUND" | "INSUFFICIENT_SCOPES")
                            )
                        })
                    {
                        return Ok(None);
                    }
                    return Err(invalid());
                }
            }
            let nodes = connection["nodes"].as_array().ok_or_else(invalid)?;
            for node in nodes {
                truncated |= node["comments"]["pageInfo"]["hasNextPage"]
                    .as_bool()
                    .ok_or_else(invalid)?;
                threads.push(map_review_thread(node).ok_or_else(invalid)?);
            }
            if !connection["pageInfo"]["hasNextPage"]
                .as_bool()
                .ok_or_else(invalid)?
            {
                break;
            }
            let next = optional_text(&connection["pageInfo"], "endCursor").ok_or_else(invalid)?;
            if next.is_empty() || !cursors.insert(next.clone()) {
                return Err(invalid());
            }
            cursor = Some(next);
        }
        Ok(Some((threads, truncated)))
    }

    /// Fills in what the REST lists leave out of a row: how its review and
    /// its checks stand and, for a search result, its branches.
    ///
    /// Best effort. When GraphQL refuses, fails or takes too long, the rows
    /// stay as REST gave them, with those facts unknown. GraphQL has a quota
    /// of its own: a wait for it that does not fit is refused at once.
    async fn fill_list_rows(&self, repo: &ForgeRepoRef, prs: &mut [ForgePrSummary]) {
        if prs.is_empty() {
            return;
        }
        let rows: String = prs
            .iter()
            .map(|pr| format!("p{0}: pullRequest(number: {0}) {{ ...row }}\n", pr.number))
            .collect();
        let query = format!(
            r#"
query($owner: String!, $repo: String!) {{
  repository(owner: $owner, name: $repo) {{
{rows}  }}
}}
fragment row on PullRequest {{
  headRefName
  headRefOid
  baseRefName
  reviewDecision
  latestOpinionatedReviews(first: 20) {{ nodes {{ state }} pageInfo {{ hasNextPage }} }}
  commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }}
}}"#
        );
        let body = json!({
            "query": query,
            "variables": { "owner": repo.owner, "repo": repo.repo }
        });
        let value = match self
            .http
            .post_json_within(&self.graphql, &body, crate::common::OPTIONAL_READS)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                tracing::debug!(%error, "GitHub PR rows stay without review and check state");
                return;
            }
        };
        for pr in prs {
            let row = &value["data"]["repository"][format!("p{}", pr.number)];
            if row.is_object() {
                fill_list_row(pr, row);
            }
        }
    }

    fn fallback_threads(comments: &[Value]) -> Vec<ForgeReviewThread> {
        let mut roots: Vec<ForgeReviewThread> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for comment in comments {
            let Some(mapped) = map_review_comment(comment) else {
                continue;
            };
            let root_id = mapped
                .in_reply_to
                .clone()
                .unwrap_or_else(|| mapped.comment_id.clone());
            if let Some(position) = index.get(&root_id).copied() {
                roots[position].comments.push(mapped);
                continue;
            }
            let thread = ForgeReviewThread {
                thread_id: root_id.clone(),
                path: mapped.path.clone(),
                line: mapped.line,
                side: mapped.side,
                resolved: false,
                outdated: false,
                comments: vec![mapped],
            };
            index.insert(root_id, roots.len());
            roots.push(thread);
        }
        roots
    }

    /// A token can lack access to either rule source. Any other failure
    /// must abort the read so a previously required check cannot disappear.
    ///
    /// Classic branch protection usually answers `404` (no rule) or `403`
    /// (no admin access), and an error is never ETag-cached, so that answer
    /// is kept for [`RULES_MISS_TTL`] instead of being asked on every checks
    /// poll.
    async fn branch_rules(&self, url: &str) -> Result<Option<Value>> {
        if self
            .rules_misses
            .lock()
            .ok()
            .and_then(|misses| misses.get(url).copied())
            .is_some_and(|at| at.elapsed() < RULES_MISS_TTL)
        {
            return Ok(None);
        }
        match self.get_json(url).await {
            Ok(value) => {
                if let Ok(mut misses) = self.rules_misses.lock() {
                    misses.remove(url);
                }
                Ok(Some(value))
            }
            Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) => {
                if let Ok(mut misses) = self.rules_misses.lock() {
                    misses.retain(|_, at| at.elapsed() < RULES_MISS_TTL);
                    misses.insert(url.to_owned(), std::time::Instant::now());
                }
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Every row of a list that pages with `Link: next`, read in full.
    ///
    /// `None` when the token cannot see the list at all (403 or 404 on the
    /// first page), which is stable. Anything else that leaves the list
    /// incomplete is an error: a failed or missing later page, a page that
    /// is not a list, a `total_count` that changes between pages or does not
    /// match the rows read, or more pages than [`LINKED_PAGES`].
    async fn linked_pages(&self, url: &str, key: Option<&str>) -> Result<Option<Vec<Value>>> {
        let what = key.unwrap_or("rules");
        let incomplete = || ForgeError::Parse(format!("incomplete GitHub {what} list"));
        let mut rows = Vec::new();
        let mut total = None;
        let mut next = Some(url.to_owned());
        let mut page = 0;
        while let Some(current) = next.take() {
            page += 1;
            if page > LINKED_PAGES {
                return Err(incomplete());
            }
            // Conditional: a cached page keeps its own `Link` header, so a
            // `304` still names the page after it.
            let response = self.http.request(Method::GET, &current, None, true).await?;
            next = self.http.next_page(&response.headers, &current)?;
            let value = match self.http.json(response) {
                Ok(value) => value,
                Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) if page == 1 => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            let batch = match key {
                Some(key) => &value[key],
                None => &value,
            }
            .as_array()
            .ok_or_else(|| ForgeError::Parse(format!("GitHub returned no {what} collection")))?;
            if let Some(count) = key.and_then(|_| value["total_count"].as_u64())
                && *total.get_or_insert(count) != count
            {
                return Err(incomplete());
            }
            rows.extend(batch.iter().cloned());
        }
        if total.is_some_and(|count| count != rows.len() as u64) {
            return Err(incomplete());
        }
        Ok(Some(rows))
    }

    async fn required_contexts(
        &self,
        repo: &ForgeRepoRef,
        base_ref: &str,
    ) -> Result<(Option<Vec<String>>, Option<bool>)> {
        let base = self.repo_url(repo);
        let branch = encode_segment(base_ref);
        let classic = self
            .branch_rules(&format!(
                "{base}/branches/{branch}/protection/required_status_checks"
            ))
            .await?;
        // Rulesets page like any list (30 rules by default). A
        // `required_status_checks` rule on a later page is still a rule.
        let rules = self
            .linked_pages(
                &format!("{base}/rules/branches/{branch}?per_page=100"),
                None,
            )
            .await?;
        if classic.is_none() && rules.is_none() {
            return Ok((None, None));
        }

        let strict = strict_checks(classic.as_ref(), rules.as_deref());
        let malformed = || ForgeError::Parse("invalid GitHub required status checks".into());
        let mut names = Vec::new();
        if let Some(value) = classic {
            if value.get("contexts").is_none() && value.get("checks").is_none() {
                return Err(malformed());
            }
            if let Some(contexts) = value.get("contexts") {
                for context in contexts.as_array().ok_or_else(malformed)? {
                    names.push(context.as_str().ok_or_else(malformed)?.to_owned());
                }
            }
            if let Some(checks) = value.get("checks") {
                for check in checks.as_array().ok_or_else(malformed)? {
                    names.push(optional_text(check, "context").ok_or_else(malformed)?);
                }
            }
        }
        if let Some(value) = rules {
            for rule in &value {
                if rule["type"].as_str().ok_or_else(malformed)? == "required_status_checks" {
                    let checks = rule["parameters"]["required_status_checks"]
                        .as_array()
                        .ok_or_else(malformed)?;
                    for check in checks {
                        names.push(optional_text(check, "context").ok_or_else(malformed)?);
                    }
                }
            }
        }
        Ok((Some(names), strict))
    }

    /// Both commit APIs return a total_count. Never accept a truncated
    /// page or a changing total as evidence that a commit passed.
    async fn check_pages(&self, commit: &str, source: CheckSource) -> Result<Vec<Value>> {
        let (endpoint, key) = match source {
            CheckSource::Runs => ("check-runs", "check_runs"),
            CheckSource::Statuses => ("status", "statuses"),
        };
        let mut rows = Vec::new();
        let mut expected = None;
        for page in 1..=CHECK_PAGES {
            let url = format!("{commit}/{endpoint}?per_page=100&page={page}");
            let response = self.http.request(Method::GET, &url, None, true).await?;
            let more = next_link(&response.headers).is_some();
            let value = match self.http.json(response) {
                Ok(value) => value,
                // A commit can have no combined status. A missing check-runs
                // endpoint or later page leaves the state unknown.
                Err(ForgeError::NotFound(_))
                    if page == 1 && matches!(source, CheckSource::Statuses) =>
                {
                    return Ok(rows);
                }
                Err(error) => return Err(error),
            };
            let total = value["total_count"]
                .as_u64()
                .ok_or_else(|| ForgeError::Parse(format!("GitHub returned no {key} count")))?;
            let batch = value[key]
                .as_array()
                .ok_or_else(|| ForgeError::Parse(format!("GitHub returned no {key} collection")))?;
            if *expected.get_or_insert(total) != total {
                break;
            }
            rows.extend(batch.iter().cloned());
            if rows.len() as u64 == total && !more {
                return Ok(rows);
            }
            if batch.len() != 100 || rows.len() as u64 >= total {
                break;
            }
        }
        Err(ForgeError::Parse(format!("incomplete GitHub {key} list")))
    }

    /// Drops cancelled check runs that a newer pull-request run of the same
    /// workflow replaced.
    ///
    /// `concurrency: cancel-in-progress` cancels the older run when a commit
    /// is pushed again or the PR is re-synchronised, and the cancelled jobs
    /// can carry other names (an unexpanded matrix), so "latest per name"
    /// keeps them and the PR reads as failing. Runs are grouped by workflow
    /// and event; only `pull_request` events are compared, because other
    /// events can run one commit in different scopes (a branch and a tag)
    /// that replace nothing. A required check is only replaced by a newer
    /// check of the same name, which GitHub's latest-per-name listing already
    /// does, so required checks are kept.
    ///
    /// When the token cannot read workflow runs at all (Actions disabled or
    /// no permission: 403 or 404), the cancelled checks stay: a missed
    /// replacement reads as a failure, never as a pass, and that answer is
    /// the same on every poll. Any other failure fails the check read. A
    /// one-poll outage that brought a dropped cancellation back would
    /// otherwise look like a new failure to a watch each time it happened.
    async fn drop_superseded_cancelled(
        &self,
        base: &str,
        sha: &str,
        runs: &mut Vec<Value>,
        required: &[String],
    ) -> Result<WorkflowRead> {
        if !runs
            .iter()
            .any(|run| run["conclusion"] == "cancelled" && run["check_suite"]["id"].is_u64())
        {
            return Ok(WorkflowRead::Unread);
        }
        let Some(workflow_runs) = self
            .linked_pages(
                &format!("{base}/actions/runs?head_sha={sha}&per_page=100"),
                Some("workflow_runs"),
            )
            .await?
        else {
            return Ok(WorkflowRead::Read(None));
        };
        // (workflow id, event) → newest run number, and suite → its run.
        let mut newest: std::collections::HashMap<(u64, String), u64> =
            std::collections::HashMap::new();
        let mut by_suite: std::collections::HashMap<u64, ((u64, String), u64)> =
            std::collections::HashMap::new();
        for run in &workflow_runs {
            let event = text(run, "event");
            if !matches!(event.as_str(), "pull_request" | "pull_request_target") {
                continue;
            }
            let (Some(workflow), Some(number), Some(suite)) = (
                run["workflow_id"].as_u64(),
                run["run_number"].as_u64(),
                run["check_suite_id"].as_u64(),
            ) else {
                continue;
            };
            let lineage = (workflow, event);
            let entry = newest.entry(lineage.clone()).or_insert(number);
            *entry = (*entry).max(number);
            by_suite.insert(suite, (lineage, number));
        }
        let superseded: std::collections::HashSet<u64> = runs
            .iter()
            .filter(|run| run["conclusion"] == "cancelled")
            .filter_map(|run| {
                let suite = run["check_suite"]["id"].as_u64()?;
                let (lineage, number) = by_suite.get(&suite)?;
                (newest.get(lineage).is_some_and(|top| number < top))
                    .then(|| run["id"].as_u64())
                    .flatten()
            })
            .collect();
        runs.retain(|run| {
            !run["id"]
                .as_u64()
                .is_some_and(|id| superseded.contains(&id))
                || required.iter().any(|name| run["name"] == *name)
        });
        Ok(WorkflowRead::Read(Some(workflow_runs)))
    }

    /// Whether the branch rules refuse the merge until the branch contains
    /// the newest base commit.
    ///
    /// `behind` says so directly. GitHub reports one state at a time, so a PR
    /// that also misses a review reads as `blocked`; the rule and the commit
    /// distance are then read on their own. `None` when GitHub has not worked
    /// it out, the branch conflicts, or no rule source is readable.
    async fn rebase_required(
        &self,
        repo: &ForgeRepoRef,
        pr: &Value,
        verified: Option<&VerifiedChecks>,
    ) -> Result<Option<bool>> {
        match pr["mergeable_state"].as_str() {
            Some("behind") => return Ok(Some(true)),
            Some("clean" | "unstable" | "has_hooks") => return Ok(Some(false)),
            Some("blocked" | "draft") => {}
            _ => return Ok(None),
        }
        let (Some(branch), Some(sha)) = (pr["base"]["ref"].as_str(), pr["head"]["sha"].as_str())
        else {
            return Ok(None);
        };
        let strict = match verified {
            Some(read) => read.strict,
            None => self.requires_newest_base(repo, branch).await?,
        };
        match strict {
            Some(true) => {}
            known => return Ok(known),
        }
        // The first page of a comparison carries every changed file; a later
        // page has the same counts without them.
        let compare = self
            .get_json(&format!(
                "{}/compare/{}...{sha}?per_page=1&page=2",
                self.repo_url(repo),
                encode_segment(branch)
            ))
            .await?;
        Ok(compare["behind_by"].as_u64().map(|behind| behind > 0))
    }

    /// Whether branch protection or a ruleset wants branches up to date
    /// before merging. `None` when none that is readable says so and classic
    /// protection could not be read: it may still hold the rule.
    async fn requires_newest_base(
        &self,
        repo: &ForgeRepoRef,
        base_ref: &str,
    ) -> Result<Option<bool>> {
        let base = self.repo_url(repo);
        let branch = encode_segment(base_ref);
        let classic = self
            .branch_rules(&format!(
                "{base}/branches/{branch}/protection/required_status_checks"
            ))
            .await?;
        if classic
            .as_ref()
            .is_some_and(|rule| rule["strict"].as_bool() == Some(true))
        {
            return Ok(Some(true));
        }
        let rules = self
            .linked_pages(
                &format!("{base}/rules/branches/{branch}?per_page=100"),
                None,
            )
            .await?;
        Ok(strict_checks(classic.as_ref(), rules.as_deref()))
    }

    /// Every workflow run of the head commit that waits for a person: a
    /// fork's workflow a maintainer has to allow, or a deployment environment
    /// that needs a review.
    ///
    /// A held fork workflow has no check runs, so only this read shows it.
    /// `None` when the token cannot see workflow runs.
    async fn workflow_runs(
        &self,
        repo: &ForgeRepoRef,
        pr: &Value,
        verified: Option<&VerifiedChecks>,
    ) -> Result<Option<(Vec<PendingApproval>, Vec<crate::WorkflowRun>)>> {
        let Some(sha) = pr["head"]["sha"].as_str() else {
            return Ok(None);
        };
        let base = self.repo_url(repo);
        let fetched;
        let runs = match verified.map(|read| &read.workflows) {
            Some(WorkflowRead::Read(runs)) => runs,
            _ => {
                fetched = self
                    .linked_pages(
                        &format!("{base}/actions/runs?head_sha={sha}&per_page=100"),
                        Some("workflow_runs"),
                    )
                    .await?;
                &fetched
            }
        };
        let Some(runs) = runs else {
            return Ok(None);
        };
        let runs: Vec<_> = runs
            .iter()
            .filter(|run| run["head_sha"].as_str().is_none_or(|head| head == sha))
            .collect();
        let attempt = |run: &Value| {
            Some((
                run["run_number"].as_u64()?,
                run["run_attempt"].as_u64().unwrap_or(1),
            ))
        };
        // A run that a newer one of the same workflow, event and branch
        // replaced can stay held for ever; nobody has to approve it.
        let lineage = |run: &Value| {
            Some((
                run["workflow_id"].as_u64()?,
                text(run, "event"),
                text(run, "head_branch"),
            ))
        };
        let mut newest = std::collections::HashMap::new();
        for &run in &runs {
            if let (Some(lineage), Some(number)) = (lineage(run), attempt(run)) {
                let top = newest.entry(lineage).or_insert(number);
                *top = (*top).max(number);
            }
        }

        let mut unfinished = Vec::new();
        let mut approvals = Vec::new();
        let mut reads = 0;
        for &run in &runs {
            let replaced = lineage(run)
                .and_then(|lineage| newest.get(&lineage))
                .zip(attempt(run))
                .is_some_and(|(top, number)| number < *top);
            // Separate runs of a workflow can execute concurrently. Only
            // retire old completed approval requests for a newer attempt.
            if replaced && run["status"] == "completed" {
                continue;
            }
            let id = run["id"].as_u64().ok_or_else(|| {
                ForgeError::Parse("GitHub returned a workflow run without an id".into())
            })?;
            let held = PendingApproval {
                run_id: id.to_string(),
                name: optional_text(run, "name")
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "workflow".into()),
                environment: None,
                url: optional_text(run, "html_url"),
            };
            if run["conclusion"] == "action_required" || run["status"] == "action_required" {
                approvals.push(held);
                continue;
            }
            let pending = || crate::WorkflowRun {
                id: held.run_id.clone(),
                name: held.name.clone(),
                url: held.url.clone(),
            };
            if matches!(
                run["status"].as_str(),
                Some("queued" | "requested" | "pending" | "in_progress")
            ) {
                unfinished.push(pending());
                continue;
            }
            if run["status"] != "waiting" {
                continue;
            }
            reads += 1;
            if reads > HELD_RUN_READS {
                approvals.push(held);
                continue;
            }
            let deployments = match self
                .get_json(&format!("{base}/actions/runs/{id}/pending_deployments"))
                .await
            {
                Ok(value) => value,
                // The run is still held; only its environment is unknown.
                Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) => {
                    approvals.push(held);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let deployments = deployments
                .as_array()
                .ok_or_else(|| ForgeError::Parse("invalid GitHub pending deployments".into()))?;
            if deployments.iter().all(waits_only_for_time) {
                unfinished.push(pending());
                continue;
            }
            approvals.extend(
                deployments
                    .iter()
                    .filter(|deployment| !waits_only_for_time(deployment))
                    .map(|deployment| PendingApproval {
                        environment: optional_text(&deployment["environment"], "name"),
                        ..held.clone()
                    }),
            );
        }
        Ok(Some((approvals, unfinished)))
    }

    /// The newest time the merge queue dropped the PR without merging it.
    ///
    /// Only GraphQL has the reason. A server without merge queues rejects the
    /// query, which reads as "cannot say".
    async fn merge_queue_history(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Option<MergeQueueHistory>> {
        let query = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      timelineItems(last: 1, itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) {
        nodes {
          ... on RemovedFromMergeQueueEvent { id createdAt reason }
        }
      }
    }
  }
}"#;
        let body = json!({
            "query": query,
            "variables": {"owner": repo.owner, "repo": repo.repo, "number": number}
        });
        let value = self.http.post_json(&self.graphql, &body).await?;
        if let Some(error) = graphql_rate_limit(&value) {
            return Err(error);
        }
        if value["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
        {
            return Ok(None);
        }
        let Some(nodes) =
            value["data"]["repository"]["pullRequest"]["timelineItems"]["nodes"].as_array()
        else {
            return Ok(None);
        };
        let last_removal = match nodes.last() {
            None => None,
            Some(node) if github_removed_by_merge(&text(node, "reason")) => None,
            Some(node) => Some(MergeQueueRemoval {
                id: optional_text(node, "id")
                    .ok_or_else(|| ForgeError::Parse("a merge queue removal has no id".into()))?,
                removed_at: parse_datetime(&node["createdAt"], "createdAt")?,
                reason: github_removal_reason(&text(node, "reason")),
            }),
        };
        Ok(Some(MergeQueueHistory { last_removal }))
    }

    /// What the base branch's rules leave of `methods`, and whether only a
    /// merge queue may merge. Rules the token cannot see change nothing: the
    /// merge itself is still refused.
    async fn merge_rules(
        &self,
        repo: &ForgeRepoRef,
        base_ref: &str,
        methods: &mut Vec<ForgeMergeMethod>,
    ) -> Result<bool> {
        let base = self.repo_url(repo);
        let branch = encode_segment(base_ref);
        let rules_url = format!("{base}/rules/branches/{branch}?per_page=100");
        let classic_url = format!("{base}/branches/{branch}/protection");
        let (rules, classic) = futures::try_join!(
            self.linked_pages(&rules_url, None),
            self.branch_rules(&classic_url),
        )?;
        let mut queue = false;
        let mut linear = classic
            .is_some_and(|value| value["required_linear_history"]["enabled"] == Value::Bool(true));
        for rule in rules.unwrap_or_default() {
            match rule["type"].as_str() {
                Some("merge_queue") => queue = true,
                Some("required_linear_history") => linear = true,
                Some("pull_request") => {
                    if let Some(allowed) = rule["parameters"]["allowed_merge_methods"].as_array() {
                        methods.retain(|method| {
                            allowed
                                .iter()
                                .any(|name| name.as_str() == Some(method_name(*method)))
                        });
                    }
                }
                _ => {}
            }
        }
        if linear {
            methods.retain(|method| *method != ForgeMergeMethod::Merge);
        }
        Ok(queue)
    }

    /// GitHub prefers the checks of its test merge when that commit has a
    /// rollup. Never combine contexts from different trees. REST also uses
    /// merge_commit_sha for the final merge, which is not a test merge.
    async fn check_target(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        pr: &Value,
    ) -> Result<CheckTarget> {
        let head = pr["head"]["sha"]
            .as_str()
            .ok_or_else(|| ForgeError::Parse("the PR has no head SHA".into()))?;
        let fallback = || CheckTarget {
            sha: head.to_owned(),
            confirmed: false,
        };
        let Some(merge) = pr["merge_commit_sha"]
            .as_str()
            .filter(|_| matches!(pr_state(pr), ForgePrState::Open | ForgePrState::Draft))
        else {
            return Ok(fallback());
        };
        let query = r#"query($owner: String!, $repo: String!, $number: Int!) {
          repository(owner: $owner, name: $repo) {
            pullRequest(number: $number) {
              headRefOid baseRefOid baseRefName state isDraft
              potentialMergeCommit {
                oid parents(first: 2) { nodes { oid } }
                statusCheckRollup { state }
              }
            }
          }
        }"#;
        let body = json!({"query": query, "variables": {
            "owner": repo.owner, "repo": repo.repo, "number": number
        }});
        let result = match self.http.post_json(&self.graphql, &body).await {
            Ok(value) => value,
            Err(
                error @ (ForgeError::RateLimited { .. }
                | ForgeError::Unauthorized { .. }
                | ForgeError::Conflict(_)),
            ) => return Err(error),
            Err(_) => return Ok(fallback()),
        };
        if let Some(error) = graphql_rate_limit(&result) {
            return Err(error);
        }
        let pull = &result["data"]["repository"]["pullRequest"];
        if pull["headRefOid"].as_str().is_some_and(|oid| oid != head) {
            return Err(ForgeError::Conflict(
                "the PR head moved while resolving its test merge".into(),
            ));
        }
        let commit = &pull["potentialMergeCommit"];
        if result["errors"].as_array().is_some_and(|e| !e.is_empty()) {
            return Ok(fallback());
        }
        let confirmed = pull["headRefOid"] == head
            && pull["baseRefOid"].is_string()
            && pull["baseRefOid"] == pr["base"]["sha"]
            && pull["baseRefName"].is_string()
            && pull["baseRefName"] == pr["base"]["ref"]
            && pull["state"] == "OPEN"
            && pull["isDraft"].as_bool() == Some(pr_state(pr) == ForgePrState::Draft)
            && commit["oid"] == merge;
        if !commit["statusCheckRollup"]["state"].is_string() {
            return Ok(CheckTarget {
                confirmed,
                ..fallback()
            });
        }
        // The other parent can be a newer base tip or the test merge
        // below this PR in a stack. Only the PR head has to be a parent.
        if commit["oid"] == merge
            && commit["parents"]["nodes"]
                .as_array()
                .is_some_and(|parents| parents.iter().any(|parent| parent["oid"] == head))
            && let Ok(sha) = full_sha(merge)
        {
            return Ok(CheckTarget { sha, confirmed });
        }
        Ok(fallback())
    }

    async fn verify_check_target(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        pr: &Value,
    ) -> Result<Value> {
        let current = self
            .http
            .get_json_fresh(&format!("{}/pulls/{number}", self.repo_url(repo)))
            .await?;
        if current["head"]["sha"] != pr["head"]["sha"] {
            return Err(ForgeError::Conflict(format!(
                "the PR head moved to {}",
                current["head"]["sha"]
            )));
        }
        if current["base"]["sha"] != pr["base"]["sha"]
            || current["base"]["ref"] != pr["base"]["ref"]
            || current["merge_commit_sha"] != pr["merge_commit_sha"]
            || pr_state(&current) != pr_state(pr)
        {
            return Err(ForgeError::Conflict(
                "the PR base, state or test merge changed while reading checks".into(),
            ));
        }
        Ok(current)
    }

    async fn checks_for_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        pr: &Value,
        snapshot: &Snapshot,
    ) -> Result<(ForgeChecks, String)> {
        let sha = pr["head"]["sha"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| ForgeError::Parse("the PR has no head SHA".into()))?;
        let base = self.repo_url(repo);

        // Both sources must be read in full. A rate-limited or failed
        // check-runs read next to a green commit status would otherwise look
        // like a complete, passing list while CI is still running.
        let target = self.check_target(repo, number, pr).await?.sha;
        let commit = format!("{base}/commits/{target}");
        let (mut runs, statuses, (required, strict)) = tokio::try_join!(
            self.check_pages(&commit, CheckSource::Runs),
            self.check_pages(&commit, CheckSource::Statuses),
            async {
                match pr["base"]["ref"].as_str() {
                    Some(branch) => self.required_contexts(repo, branch).await,
                    None => Ok((None, None)),
                }
            }
        )?;
        let workflows = self
            .drop_superseded_cancelled(
                &base,
                &target,
                &mut runs,
                required.as_deref().unwrap_or_default(),
            )
            .await?;
        // Check runs and commit statuses are independent even if their
        // names coincide. Either can be a failing branch gate.
        let mut checks: Vec<_> = runs
            .iter()
            .map(map_check_run)
            .chain(statuses.iter().map(map_status_context))
            .collect();
        if let Some(required) = required {
            mark_required(&mut checks, &required, RequiredSyntax::Exact);
        }
        let mut verified = None;
        if matches!(pr_state(pr), ForgePrState::Open | ForgePrState::Draft) {
            // A merge or its first rollup can appear without a push. The
            // second GraphQL observation also verifies the PR when complete.
            let after = self.check_target(repo, number, pr).await?;
            if after.sha != target {
                return Err(ForgeError::Conflict(
                    "the commit running CI changed while paging checks".into(),
                ));
            }
            if !after.confirmed {
                verified = Some(self.verify_check_target(repo, number, pr).await?);
            }
        }
        if READ.try_with(|_| ()).is_ok() {
            let running = runs
                .iter()
                .zip(&checks)
                .filter(|(_, check)| {
                    check.status.is_pending()
                        && check.status != rein_protocol::ForgeCheckStatus::ActionRequired
                })
                .filter_map(|(raw, _)| actions_run_id(raw))
                .map(str::to_owned)
                .collect();
            let _ = snapshot.verified.set(VerifiedChecks {
                pr: verified.unwrap_or_else(|| pr.clone()),
                strict,
                // Head workflows can differ from the merge's workflows.
                workflows: if target == sha {
                    workflows
                } else {
                    WorkflowRead::Unread
                },
                running,
            });
        }
        Ok((finish_checks(repo, number, sha, checks), target))
    }

    /// The check suites of commit `sha` with a failed run, each once. Reads
    /// every page of check runs; an incomplete list is an error.
    async fn failed_suites(&self, repo: &ForgeRepoRef, sha: &str) -> Result<Vec<u64>> {
        let commit = format!("{}/commits/{sha}", self.repo_url(repo));
        let mut suites: Vec<u64> = Vec::new();
        for run in &self.check_pages(&commit, CheckSource::Runs).await? {
            let failed = github_check_status(
                run["status"].as_str().unwrap_or_default(),
                run["conclusion"].as_str(),
            )
            .is_failure();
            if let Some(id) = run["check_suite"]["id"].as_u64()
                && failed
                && !suites.contains(&id)
            {
                suites.push(id);
            }
        }
        if suites.is_empty() {
            return Err(ForgeError::Conflict(
                "there are no failed checks to re-run".into(),
            ));
        }
        Ok(suites)
    }

    /// Re-requests check suites. A suite belongs to one commit, so a push
    /// cannot redirect this.
    async fn rerun_at(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected: Option<&str>,
    ) -> Result<u32> {
        validate_repo(repo)?;
        let base = self.repo_url(repo);
        let pr = self
            .http
            .get_json_fresh(&format!("{base}/pulls/{number}"))
            .await?;
        if let Some(head) = expected {
            check_head(head, &text(&pr["head"], "sha"), "re-run")?;
        }
        let target = self.check_target(repo, number, &pr).await?.sha;
        let suites = self.failed_suites(repo, &target).await?;
        for id in &suites {
            let fresh = self.verify_check_target(repo, number, &pr).await?;
            if self.check_target(repo, number, &fresh).await?.sha != target {
                return Err(ForgeError::Conflict("the commit running CI changed".into()));
            }
            self.http
                .post_json(&format!("{base}/check-suites/{id}/rerequest"), &json!({}))
                .await?;
        }
        Ok(suites.len() as u32)
    }
}

#[async_trait]
impl Forge for GitHubClient {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> ForgeCapabilities {
        crate::capabilities(ForgeKind::GitHub)
    }

    async fn viewer(&self) -> Result<ForgeViewer> {
        let response = self
            .http
            .request(Method::GET, &format!("{}/user", self.api), None, false)
            .await?;
        let scopes = response
            .headers
            .get("x-oauth-scopes")
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|scope| !scope.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let value = self.http.json(response)?;
        let login = text(&value, "login");
        if login.is_empty() {
            return Err(ForgeError::Parse("GitHub returned no login".into()));
        }
        Ok(ForgeViewer {
            login,
            display_name: optional_text(&value, "name"),
            scopes,
        })
    }

    async fn list_prs(
        &self,
        repo: &ForgeRepoRef,
        filter: &ForgePrFilter,
        page: u32,
    ) -> Result<PrPage> {
        validate_repo(repo)?;
        let page = page.max(1);
        let (url, search) = match filter {
            ForgePrFilter::Open => (
                format!(
                    "{}/pulls?state=open&per_page=50&page={page}&sort=updated&direction=desc",
                    self.repo_url(repo)
                ),
                false,
            ),
            ForgePrFilter::ByBranch { branch, owner } => (
                format!(
                    "{}/pulls?state=open&per_page=50&page={page}&head={}",
                    self.repo_url(repo),
                    // A request from a fork has its head in the fork owner's
                    // namespace (`alice:feature`); GitHub filters on that.
                    urlencode(&format!(
                        "{}:{branch}",
                        owner.as_deref().unwrap_or(&repo.owner)
                    ))
                ),
                false,
            ),
            ForgePrFilter::Mine | ForgePrFilter::ReviewRequested => {
                let qualifier = match filter {
                    ForgePrFilter::Mine => "author:@me",
                    _ => "review-requested:@me",
                };
                let query = format!(
                    "repo:{}/{} is:pr is:open {qualifier}",
                    repo.owner, repo.repo
                );
                (
                    format!(
                        "{}/search/issues?q={}&per_page=50&page={page}&sort=updated&order=desc",
                        self.api,
                        urlencode(&query)
                    ),
                    true,
                )
            }
        };
        let value = self.get_json(&url).await?;
        let mut page = if search {
            let items = value["items"]
                .as_array()
                .ok_or_else(|| ForgeError::Parse("GitHub search returned no items".into()))?;
            let total = value["total_count"].as_u64().unwrap_or(items.len() as u64);
            let prs = items
                .iter()
                .filter_map(|item| map_search_item(repo, item))
                .collect::<Vec<_>>();
            PrPage {
                has_more: total > u64::from(page) * 50,
                prs,
                page,
            }
        } else {
            let items = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("GitHub returned no PR list".into()))?;
            let prs = items
                .iter()
                .filter_map(|item| map_pr_summary(repo, item))
                .collect::<Vec<_>>();
            PrPage {
                has_more: items.len() == 50,
                prs,
                page,
            }
        };
        // A branch lookup only asks whether a PR exists.
        if !matches!(filter, ForgePrFilter::ByBranch { .. }) {
            self.fill_list_rows(repo, &mut page.prs).await;
        }
        Ok(page)
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let snapshot = self.snapshot(repo, number);
        let (value, reviews) = tokio::join!(
            snapshot.pr.get_or_init(|| self.fetch_pr(repo, number)),
            optional_read(
                optional_deadline(),
                snapshot.reviews.complete.get_or_init(|| self.fetch_reviews(
                    repo,
                    number,
                    &snapshot.reviews
                ))
            )
        );
        let mut pr = map_pr_detail(repo, value.as_ref().map_err(Clone::clone)?)?;
        pr.reviewers = match reviews {
            Some(Ok(all)) => {
                pr.summary.reviews_incomplete = None;
                latest_verdicts(all.clone())
            }
            _ => {
                let mut known = latest_verdicts(
                    snapshot
                        .reviews
                        .partial
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                );
                // A dismissal may still follow any approval.
                known.retain(|review| review.state != ForgeReviewState::Approved);
                known
            }
        };
        pr.summary.review = aggregate_review(&pr.reviewers);
        Ok(pr)
    }

    async fn get_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: u32,
    ) -> Result<ForgeDiffPage> {
        validate_repo(repo)?;
        let per_page = per_page.clamp(1, 100);
        let page = page.max(1);
        let url = format!(
            "{}/pulls/{number}/files?per_page={per_page}&page={page}",
            self.repo_url(repo)
        );
        let value = self.get_json(&url).await?;
        let items = value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("GitHub returned no diff files".into()))?;
        let files = items.iter().map(map_file_diff).collect::<Vec<_>>();
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            has_more: items.len() == per_page as usize,
            files,
            page,
            per_page,
        })
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let base = self.repo_url(repo);
        let snapshot = self.snapshot(repo, number);
        let url = format!("{base}/issues/{number}/comments?per_page=100");
        let (general, reviews, threads) = tokio::join!(
            self.get_all(&url, 5),
            snapshot.reviews.complete.get_or_init(|| self.fetch_reviews(
                repo,
                number,
                &snapshot.reviews
            )),
            self.review_threads(repo, number)
        );
        let general = general?;
        let reviews = reviews.clone()?;
        let comments = general.iter().filter_map(map_comment).collect::<Vec<_>>();
        let (threads, threads_truncated) = match threads? {
            Some(read) => read,
            None => {
                let inline = self
                    .get_all(&format!("{base}/pulls/{number}/comments?per_page=100"), 5)
                    .await?;
                (Self::fallback_threads(&inline), inline.len() >= 500)
            }
        };
        let has_more = general.len() >= 500 || threads_truncated;
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            comments,
            threads,
            reviews,
            has_more,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        self.checked_commit(repo, number)
            .await
            .map(|(checks, _)| checks)
    }

    async fn checked_commit(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(ForgeChecks, String)> {
        validate_repo(repo)?;
        let snapshot = self.snapshot(repo, number);
        let pr = snapshot
            .pr
            .get_or_init(|| self.fetch_pr(repo, number))
            .await
            .as_ref()
            .map_err(Clone::clone)?;
        match self.checks_for_pr(repo, number, pr, &snapshot).await {
            Err(ForgeError::Conflict(_)) => {
                // Retry once with a new pairing, outside the initial snapshot.
                let fresh = self
                    .http
                    .get_json_fresh(&format!("{}/pulls/{number}", self.repo_url(repo)))
                    .await?;
                self.checks_for_pr(repo, number, &fresh, &snapshot).await
            }
            result => result,
        }
    }

    async fn watch_signals(&self, repo: &ForgeRepoRef, number: u32) -> Result<PrWatchSignals> {
        validate_repo(repo)?;
        let snapshot = self.snapshot(repo, number);
        let verified = snapshot.verified.get();
        let pr = match verified {
            Some(checked) => checked.pr.clone(),
            None => self.fetch_pr(repo, number).await?,
        };
        if !matches!(pr_state(&pr), ForgePrState::Open | ForgePrState::Draft) {
            return Ok(PrWatchSignals {
                head_sha: optional_text(&pr["head"], "sha"),
                ended: true,
                ..PrWatchSignals::default()
            });
        }
        let rebase_required = optional("rebase", self.rebase_required(repo, &pr, verified).await)?;
        let (approvals, workflows) = match optional(
            "workflow runs",
            self.workflow_runs(repo, &pr, verified).await,
        )? {
            Some((held, mut unfinished)) => {
                if let Some(checked) = verified {
                    unfinished.retain(|run| !checked.running.contains(&run.id));
                }
                (Some(held), crate::WorkflowRuns::Unfinished(unfinished))
            }
            None => (None, crate::WorkflowRuns::Unavailable),
        };
        Ok(PrWatchSignals {
            head_sha: optional_text(&pr["head"], "sha"),
            base_sha: optional_text(&pr["base"], "sha"),
            base_branch: optional_text(&pr["base"], "ref"),
            ended: false,
            rebase_required,
            approvals,
            workflows,
            merge_queue: optional("merge queue", self.merge_queue_history(repo, number).await)?,
        })
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let url = format!(
            "{}/pulls/{number}/commits?per_page=100",
            self.repo_url(repo)
        );
        let values = self.get_all(&url, 5).await?;
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            truncated: values.len() >= 500,
            commits: values.iter().filter_map(map_commit_gh_like).collect(),
        })
    }

    async fn rerun_failed_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<u32> {
        self.rerun_at(repo, number, None).await
    }

    async fn rerun_failed_checks_at(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
    ) -> Result<u32> {
        self.rerun_at(repo, number, Some(&full_sha(expected_head)?))
            .await
    }

    async fn pr_actions(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePrActions> {
        validate_repo(repo)?;
        let repo_url = self.repo_url(repo);
        let reviews_url = format!("{repo_url}/pulls/{number}/reviews?per_page=100");
        let user_url = format!("{}/user", self.api);
        let (pr, repository, reviews, viewer) = futures::try_join!(
            self.fetch_pr(repo, number),
            self.http.request(Method::GET, &repo_url, None, true),
            async {
                Ok::<_, ForgeError>(
                    optional_read(optional_deadline(), self.review_pages(&reviews_url))
                        .await
                        .and_then(Result::ok),
                )
            },
            async { Ok::<_, ForgeError>(self.get_json(&user_url).await.ok()) },
        )?;
        let scopes = token_scopes(&repository.headers);
        let repository = self.http.json(repository)?;
        let head_sha = optional_text(&pr["head"], "sha").unwrap_or_default();
        let login = viewer.and_then(|viewer| optional_text(&viewer, "login"));
        let author = text(&pr["user"], "login");
        let own = login
            .as_deref()
            .is_some_and(|login| login.eq_ignore_ascii_case(&author));

        // GitHub names the allowed methods only to accounts that can push.
        let mut merge_methods: Vec<_> = [
            ("allow_merge_commit", ForgeMergeMethod::Merge),
            ("allow_squash_merge", ForgeMergeMethod::Squash),
            ("allow_rebase_merge", ForgeMergeMethod::Rebase),
        ]
        .into_iter()
        .filter(|(key, _)| repository[key].as_bool() != Some(false))
        .map(|(_, method)| method)
        .collect();
        // Neither a missing page nor a known prefix proves the viewer
        // still approves. A dismissal may be on the unread page. Leave
        // reviewing and closing available, and refuse merging on this read.
        let queue = if reviews.is_some() {
            self.merge_rules(repo, &text(&pr["base"], "ref"), &mut merge_methods)
                .await?
        } else {
            merge_methods.clear();
            false
        };

        let lacks_scope = scopes.is_some_and(|scopes| {
            !scopes.iter().any(|scope| scope == "repo")
                && (repository["private"].as_bool() == Some(true)
                    || !scopes.iter().any(|scope| scope == "public_repo"))
        });
        let account = if lacks_scope {
            Some(ForgeActionBlock::TokenScope)
        } else if repository["archived"].as_bool() == Some(true) {
            Some(ForgeActionBlock::NotPermitted)
        } else {
            None
        };
        // Permissions GitHub does not report are left to its own answer.
        let may = |roles: &[&str]| {
            let permissions = &repository["permissions"];
            !permissions.is_object()
                || roles
                    .iter()
                    .any(|role| permissions[role].as_bool() == Some(true))
        };
        let unless = |allowed: bool| (!allowed).then_some(ForgeActionBlock::NotPermitted);
        let push = may(&["push", "maintain", "admin"]);
        let manage = account.or(unless(own || push || may(&["triage"])));
        let review = account.or(own.then_some(ForgeActionBlock::OwnPullRequest));
        let merge = account.or(unless(push)).or(if reviews.is_none() {
            Some(ForgeActionBlock::Checking)
        } else if queue {
            Some(ForgeActionBlock::MergeQueue)
        } else {
            merge_block(&pr)
        });
        PrFacts {
            repo,
            number,
            state: pr_state(&pr),
            draft: pr["draft"].as_bool().unwrap_or(false),
            head_repo: fork_name(repo, &pr["head"]["repo"]),
            merge_methods,
            merge,
            approve: review.or(reviews
                .as_ref()
                .is_some_and(|reviews| approved_head(reviews, login.as_deref(), &head_sha))
                .then_some(ForgeActionBlock::AlreadyApproved)),
            request_changes: review,
            manage,
            resolve_threads: account.or(unless(own || push)),
            head_sha: Some(head_sha),
        }
        .finish()
    }

    async fn act_on_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        head_sha: &str,
        action: &ForgePrAction,
    ) -> Result<Option<ForgePrNotice>> {
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        same_head(pr["head"]["sha"].as_str(), head_sha)?;
        let url = format!("{}/pulls/{number}", self.repo_url(repo));
        match action {
            ForgePrAction::Merge { method } => {
                self.http
                    .put_json(
                        &format!("{url}/merge"),
                        &json!({"sha": head_sha, "merge_method": method_name(*method)}),
                    )
                    .await
                    .map_err(refused)?;
            }
            ForgePrAction::Review { verdict, body } => {
                let event = match verdict {
                    ForgeReviewVerdict::Approve => "APPROVE",
                    ForgeReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                };
                self.http
                    .post_json(
                        &format!("{url}/reviews"),
                        &json!({"commit_id": head_sha, "event": event, "body": rein_protocol::trim_message(body)}),
                    )
                    .await?;
            }
            ForgePrAction::Close => {
                self.http
                    .patch_json(&url, &json!({"state": "closed"}))
                    .await?;
            }
            ForgePrAction::Reopen => {
                self.http
                    .patch_json(&url, &json!({"state": "open"}))
                    .await?;
            }
            ForgePrAction::MarkReady => {
                let id = optional_text(&pr, "node_id")
                    .ok_or_else(|| ForgeError::Parse("the PR has no node id".into()))?;
                self.action_data(
                    "mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { clientMutationId } }",
                    json!({"id": id}),
                )
                .await?;
            }
            ForgePrAction::ResolveThread {
                thread_id,
                resolved,
            } => {
                // The mutation takes any thread the account can reach, so it
                // must be one of this pull request.
                let (threads, _) = self.review_threads(repo, number).await?.ok_or_else(|| {
                    ForgeError::Unsupported(
                        "this account cannot read GitHub's review threads, so it cannot resolve them"
                            .into(),
                    )
                })?;
                if !threads.iter().any(|thread| thread.thread_id == *thread_id) {
                    return Err(ForgeError::NotFound(
                        "that review thread is no longer on this pull request".into(),
                    ));
                }
                let query = if *resolved {
                    "mutation($id: ID!) { resolveReviewThread(input: {threadId: $id}) { clientMutationId } }"
                } else {
                    "mutation($id: ID!) { unresolveReviewThread(input: {threadId: $id}) { clientMutationId } }"
                };
                self.action_data(query, json!({"id": thread_id})).await?;
            }
        }
        Ok(None)
    }

    async fn reply(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: Option<&str>,
        comment_id: &str,
        body: &str,
    ) -> Result<ForgeReviewComment> {
        validate_repo(repo)?;
        let base = self.repo_url(repo);
        let url = format!("{base}/pulls/{number}/comments/{comment_id}/replies");
        let value = match self.http.post_json(&url, &json!({"body": body})).await {
            Ok(value) => value,
            Err(ForgeError::NotFound(_))
            | Err(ForgeError::Http {
                status: 404 | 422, ..
            }) => {
                let fallback = format!("{base}/pulls/{number}/comments");
                self.http
                    .post_json(&fallback, &json!({"body": body, "in_reply_to": comment_id}))
                    .await?
            }
            Err(error) => return Err(error),
        };
        let mut comment = map_review_comment(&value)
            .ok_or_else(|| ForgeError::Parse("GitHub returned no review comment".into()))?;
        if let Some(thread_id) = thread_id {
            comment.thread_id = Some(thread_id.to_owned());
        }
        Ok(comment)
    }

    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment> {
        validate_repo(repo)?;
        let url = format!("{}/issues/{number}/comments", self.repo_url(repo));
        let value = self.http.post_json(&url, &json!({"body": body})).await?;
        map_comment(&value).ok_or_else(|| ForgeError::Parse("GitHub returned no comment".into()))
    }

    async fn repo_info(&self, repo: &ForgeRepoRef) -> Result<rein_protocol::ForgeRepoInfo> {
        validate_repo(repo)?;
        let value = self.http.get_json(&self.repo_url(repo)).await?;
        Ok(crate::common::repo_info_from(repo, &value))
    }

    async fn open_pr(&self, repo: &ForgeRepoRef, request: &ForgeNewPr) -> Result<ForgePullRequest> {
        self.open_pr_within(repo, request, crate::http::DEFAULT_REQUEST_TIMEOUT)
            .await
    }

    async fn open_pr_within(
        &self,
        repo: &ForgeRepoRef,
        request: &ForgeNewPr,
        budget: std::time::Duration,
    ) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        if request.head.trim().is_empty() || request.base.trim().is_empty() {
            return Err(ForgeError::InvalidRequest(
                "opening a PR needs a head and a base branch".into(),
            ));
        }
        let head = crate::common::fork_head(repo, &request.head, request.head_repo.as_ref())?;
        let url = format!("{}/pulls", self.repo_url(repo));
        let mut body = json!({
            "title": request.title,
            "body": request.body,
            "head": head,
            "base": request.base,
            "draft": request.draft,
        });
        // A fork in the same organisation as its parent (`acme/fork` into
        // `acme/parent`) is ambiguous as `acme:feature`; GitHub requires the
        // head repository's name then, and accepts it for any fork.
        if let Some(fork) = request.head_repo.as_ref().filter(|fork| *fork != repo) {
            body["head_repo"] = json!(fork.repo);
        }
        let value = self.http.post_json_within(&url, &body, budget).await?;
        map_pr_detail(repo, &value)
    }

    async fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        filter: ForgeIssueFilter,
        page: u32,
        query: Option<&str>,
    ) -> Result<ForgeIssuePage> {
        crate::issues::github::list(&self.http, &self.api, repo, filter, page, query).await
    }

    async fn get_issue(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeIssue> {
        crate::issues::github::get(&self.http, &self.api, repo, number).await
    }

    async fn list_issue_comments(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        cursor: Option<&str>,
    ) -> Result<ForgeIssueCommentPage> {
        crate::issues::github::comments(&self.http, &self.api, repo, number, cursor).await
    }

    async fn comment_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeIssueComment> {
        crate::issues::github::comment(&self.http, &self.api, repo, number, body).await
    }

    async fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        issue: &rein_protocol::NewIssue,
    ) -> Result<ForgeIssue> {
        crate::issues::github::create(&self.http, &self.api, repo, issue).await
    }

    async fn update_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        update: &ForgeIssueUpdate,
    ) -> Result<ForgeIssue> {
        crate::issues::github::update(&self.http, &self.api, repo, number, update).await
    }

    async fn update_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        edit: &crate::pulls::PrEdit,
    ) -> Result<ForgePullRequest> {
        self.edit_pull(repo, number, edit).await
    }

    async fn set_thread_resolved(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool> {
        self.resolve_thread(repo, number, thread_id, resolved).await
    }

    async fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        review: &crate::pulls::NewReview,
    ) -> Result<crate::pulls::SubmittedReview> {
        self.post_review(repo, number, review).await
    }

    async fn merge_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        merge: &crate::pulls::MergeRequest,
    ) -> Result<crate::pulls::MergeOutcome> {
        self.merge_pull(repo, number, merge).await
    }

    async fn pr_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgePrLifecycle> {
        self.read_lifecycle(repo, number).await
    }

    async fn apply_pr_lifecycle(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
        action: rein_protocol::ForgePrLifecycleAction,
    ) -> Result<rein_protocol::ForgePrActionOutcome> {
        self.perform(repo, number, expected_head, action).await
    }

    async fn pr_review_tools(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgePrReviewTools> {
        self.read_review_tools(repo, number).await
    }

    async fn pr_choices(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        kind: rein_protocol::ForgePrChoiceKind,
        query: &str,
    ) -> Result<rein_protocol::ForgePrChoices> {
        self.read_choices(repo, number, kind, query).await
    }

    async fn write_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        write: &rein_protocol::ForgePrWrite,
    ) -> Result<rein_protocol::ForgePrWritten> {
        self.write_review(repo, number, write).await
    }

    async fn list_artifacts(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        revision: Option<&str>,
    ) -> Result<rein_protocol::ForgeArtifacts> {
        self.commit_artifacts(repo, number, revision).await
    }

    async fn download_artifact(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        revision: &str,
        artifact_id: &str,
    ) -> Result<Vec<u8>> {
        self.artifact_archive(repo, number, revision, artifact_id)
            .await
    }

    async fn pr_stack(&self, repo: &ForgeRepoRef, number: u32) -> Result<crate::stacks::StackRead> {
        self.stack_around(repo, number).await
    }

    async fn retarget_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        from: &str,
        to: &str,
    ) -> Result<bool> {
        self.retarget_pull(repo, number, from, to).await
    }

    async fn ci_jobs(&self, repo: &ForgeRepoRef, number: u32) -> Result<crate::pulls::CiJobs> {
        self.head_jobs(repo, number).await
    }

    async fn ci_job_log(
        &self,
        repo: &ForgeRepoRef,
        job_id: &str,
        max_bytes: usize,
    ) -> Result<crate::pulls::CiLog> {
        self.job_log(repo, job_id, max_bytes).await
    }
}

/// A GraphQL answer that is a rate limit. GitHub sends the GraphQL limit as
/// HTTP 200 with an error of type `RATE_LIMITED`, not as a status code.
fn graphql_rate_limit(value: &Value) -> Option<ForgeError> {
    // The forge's own message is not echoed: a fixed one cannot carry
    // anything that should not reach a client or a log.
    value["errors"]
        .as_array()?
        .iter()
        .any(|error| error["type"] == "RATE_LIMITED")
        .then(|| ForgeError::RateLimited {
            forge: ForgeKind::GitHub,
            retry_after_secs: None,
            retry_at: None,
            message: "the GraphQL rate limit was reached".into(),
        })
}

/// Whether a pending deployment waits for its timer and nothing else. A rule
/// with reviewers needs a person; one with neither is a custom protection
/// rule, which someone also has to look at.
fn waits_only_for_time(deployment: &Value) -> bool {
    deployment["wait_timer"]
        .as_u64()
        .is_some_and(|minutes| minutes > 0)
        && deployment["reviewers"]
            .as_array()
            .is_none_or(|reviewers| reviewers.is_empty())
}

/// GitHub's name of a merge method, in a merge and in a ruleset.
fn method_name(method: ForgeMergeMethod) -> &'static str {
    match method {
        ForgeMergeMethod::Squash => "squash",
        ForgeMergeMethod::Rebase => "rebase",
        // GitHub offers no other; a merge checks the method first.
        ForgeMergeMethod::Merge | ForgeMergeMethod::RebaseMerge | ForgeMergeMethod::FastForward => {
            "merge"
        }
    }
}

/// What GitHub says stands between an open PR and its merge.
fn merge_block(pr: &Value) -> Option<ForgeActionBlock> {
    match pr["mergeable_state"].as_str() {
        _ if pr["mergeable"].as_bool() == Some(false) => Some(ForgeActionBlock::Conflicts),
        Some("dirty") => Some(ForgeActionBlock::Conflicts),
        Some("behind") => Some(ForgeActionBlock::Behind),
        Some("blocked") => Some(ForgeActionBlock::Rules),
        // Also `unstable` (an optional check failed) and `has_hooks`.
        Some(state) if state != "unknown" && pr["mergeable"].as_bool() == Some(true) => None,
        _ => Some(ForgeActionBlock::Checking),
    }
}

/// The scopes of a classic or OAuth token. `None` for a token that reports
/// none (a fine-grained or a GitHub App token), whose permissions GitHub does
/// not tell.
fn token_scopes(headers: &reqwest::header::HeaderMap) -> Option<Vec<String>> {
    let scopes: Vec<String> = headers
        .get("x-oauth-scopes")?
        .to_str()
        .ok()?
        .split(',')
        .map(|scope| scope.trim().to_owned())
        .filter(|scope| !scope.is_empty())
        .collect();
    (!scopes.is_empty()).then_some(scopes)
}

fn graphql_url(base_url: &str) -> String {
    if base_url.eq_ignore_ascii_case("https://github.com") {
        "https://api.github.com/graphql".to_owned()
    } else {
        format!("{}/api/graphql", base_url.trim_end_matches('/'))
    }
}

fn encode_segment(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
}

fn urlencode(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
}

fn pr_state(value: &Value) -> ForgePrState {
    if value["merged_at"].as_str().is_some()
        || value["merged"].as_bool().unwrap_or(false)
        || value["state"].as_str() == Some("merged")
    {
        ForgePrState::Merged
    } else if value["state"].as_str() == Some("closed") {
        // Before the draft flag, which a closed draft keeps.
        ForgePrState::Closed
    } else if value["draft"].as_bool().unwrap_or(false) {
        ForgePrState::Draft
    } else {
        ForgePrState::Open
    }
}

pub(crate) fn map_pr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["number"].as_u64()? as u32;
    let title = text(value, "title");
    let author = text(&value["user"], "login");
    let head_branch = text(&value["head"], "ref");
    let base_branch = text(&value["base"], "ref");
    let head_sha = optional_text(&value["head"], "sha");
    let updated_at = parse_datetime(&value["updated_at"], "updated_at").ok()?;
    let web_url = optional_text(value, "html_url").unwrap_or_default();
    let state = pr_state(value);
    let (merged_at, closed_at) = end_times(
        state,
        lenient_datetime(value, "merged_at"),
        lenient_datetime(value, "closed_at"),
        updated_at,
    );
    Some(ForgePrSummary {
        reviews_incomplete: Some(true),
        repo: repo.clone(),
        number,
        title,
        state,
        author,
        head_branch,
        base_branch,
        head_sha,
        updated_at,
        merged_at,
        closed_at,
        web_url,
        checks: ForgeChecksState::Unknown,
        review: ForgeReviewState::Pending,
        draft: value["draft"].as_bool().unwrap_or(false),
    })
}

pub(crate) fn map_search_item(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["number"].as_u64()? as u32;
    let updated_at = parse_datetime(&value["updated_at"], "updated_at").ok()?;
    let pull = &value["pull_request"];
    // A search row is an issue: a merged PR's state stays `closed`, and the
    // merge shows only as `pull_request.merged_at`.
    let pull_merged_at = lenient_datetime(pull, "merged_at");
    let state = if pull_merged_at.is_some() {
        ForgePrState::Merged
    } else if value["state"].as_str() == Some("closed") {
        // Before the draft flag, which a closed draft keeps.
        ForgePrState::Closed
    } else if value["draft"].as_bool().unwrap_or(false) {
        ForgePrState::Draft
    } else {
        ForgePrState::Open
    };
    let (merged_at, closed_at) = end_times(
        state,
        pull_merged_at,
        lenient_datetime(value, "closed_at"),
        updated_at,
    );
    Some(ForgePrSummary {
        reviews_incomplete: Some(true),
        repo: repo.clone(),
        number,
        title: text(value, "title"),
        state,
        author: text(&value["user"], "login"),
        head_branch: String::new(),
        base_branch: String::new(),
        head_sha: None,
        updated_at,
        merged_at,
        closed_at,
        web_url: optional_text(value, "html_url")
            .or_else(|| optional_text(pull, "html_url"))
            .unwrap_or_default(),
        checks: ForgeChecksState::Unknown,
        review: ForgeReviewState::Pending,
        draft: value["draft"].as_bool().unwrap_or(false),
    })
}

/// Puts one PR's GraphQL answer on its list row.
fn fill_list_row(pr: &mut ForgePrSummary, row: &Value) {
    if pr.head_branch.is_empty() {
        pr.head_branch = text(row, "headRefName");
    }
    if pr.base_branch.is_empty() {
        pr.base_branch = text(row, "baseRefName");
    }
    if pr.head_sha.is_none() {
        pr.head_sha = optional_text(row, "headRefOid");
    }
    let latest = &row["latestOpinionatedReviews"];
    let decision = row["reviewDecision"].as_str();
    let known = matches!(
        decision,
        Some("APPROVED" | "CHANGES_REQUESTED" | "REVIEW_REQUIRED")
    ) || (row.get("reviewDecision").is_some_and(Value::is_null)
        && latest["nodes"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|v| review_state(v).is_some()))
        && latest["pageInfo"]["hasNextPage"] == false);
    pr.reviews_incomplete = (!known).then_some(true);
    pr.review = match row["reviewDecision"].as_str() {
        Some("APPROVED") => ForgeReviewState::Approved,
        Some("CHANGES_REQUESTED") => ForgeReviewState::ChangesRequested,
        Some(_) => ForgeReviewState::Pending,
        // GitHub decides nothing on a branch that needs no review; the
        // reviewers' own verdicts still stand.
        None => aggregate_review(
            &row["latestOpinionatedReviews"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(map_review)
                .collect::<Vec<_>>(),
        ),
    };
    if !known && pr.review == ForgeReviewState::Approved {
        pr.review = ForgeReviewState::Pending;
    }
    let rollup = &row["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"];
    pr.checks = match rollup.as_str() {
        Some("SUCCESS") => ForgeChecksState::Passing,
        Some("FAILURE" | "ERROR") => ForgeChecksState::Failing,
        Some("PENDING" | "EXPECTED") => ForgeChecksState::Pending,
        _ => ForgeChecksState::Unknown,
    };
}

fn map_pr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_pr_summary(repo, value)
        .ok_or_else(|| ForgeError::Parse("GitHub returned an incomplete PR".into()))?;
    let labels = value["labels"]
        .as_array()
        .map(|labels| {
            labels
                .iter()
                .map(|label| ForgeLabel {
                    name: text(label, "name"),
                    color: optional_text(label, "color"),
                })
                .collect()
        })
        .unwrap_or_default();
    let mergeable = match value["mergeable"].as_bool() {
        Some(true) => ForgeMergeable::Mergeable,
        Some(false) => ForgeMergeable::Conflicting,
        None => match value["mergeable_state"].as_str() {
            Some("dirty") => ForgeMergeable::Conflicting,
            Some("clean" | "unstable" | "blocked" | "behind" | "has_hooks") => {
                ForgeMergeable::Mergeable
            }
            _ => ForgeMergeable::Unknown,
        },
    };
    Ok(ForgePullRequest {
        summary,
        body: text(value, "body"),
        labels,
        mergeable,
        base_sha: optional_text(&value["base"], "sha"),
        additions: value["additions"].as_u64().unwrap_or(0) as u32,
        deletions: value["deletions"].as_u64().unwrap_or(0) as u32,
        line_counts_known: true,
        changed_files: value["changed_files"].as_u64().unwrap_or(0) as u32,
        changed_files_known: true,
        commits: value["commits"].as_u64().unwrap_or(0) as u32,
        created_at: parse_datetime(&value["created_at"], "created_at")
            .unwrap_or_else(|_| Utc::now()),
        reviewers: Vec::new(),
        merge_commit_sha: optional_text(value, "merge_commit_sha"),
    })
}

fn map_file_diff(value: &Value) -> ForgeFileDiff {
    let status = match value["status"].as_str().unwrap_or_default() {
        "added" => ForgeFileStatus::Added,
        "removed" => ForgeFileStatus::Deleted,
        "renamed" => ForgeFileStatus::Renamed,
        "copied" => ForgeFileStatus::Copied,
        "changed" => ForgeFileStatus::Changed,
        "modified" => ForgeFileStatus::Modified,
        _ => ForgeFileStatus::Unknown,
    };
    let additions = value["additions"].as_u64().unwrap_or(0) as u32;
    let deletions = value["deletions"].as_u64().unwrap_or(0) as u32;
    let patch = optional_text(value, "patch");
    ForgeFileDiff {
        path: text(value, "filename"),
        previous_path: optional_text(value, "previous_filename"),
        status,
        additions,
        deletions,
        binary: patch.is_none() && additions == 0 && deletions == 0,
        truncated: false,
        patch,
    }
}

fn map_comment(value: &Value) -> Option<ForgeComment> {
    Some(ForgeComment {
        comment_id: value["id"].as_u64()?.to_string(),
        author: text(&value["user"], "login"),
        body: text(value, "body"),
        created_at: parse_datetime(&value["created_at"], "created_at").ok()?,
        updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
            .ok()
            .flatten(),
        web_url: optional_text(value, "html_url"),
    })
}

fn map_review_comment(value: &Value) -> Option<ForgeReviewComment> {
    let side = match value["side"].as_str() {
        Some("LEFT") => ForgeDiffSide::Left,
        Some("RIGHT") => ForgeDiffSide::Right,
        _ => ForgeDiffSide::Unknown,
    };
    Some(ForgeReviewComment {
        comment_id: value["id"].as_u64()?.to_string(),
        thread_id: None,
        author: text(&value["user"], "login"),
        body: text(value, "body"),
        created_at: parse_datetime(&value["created_at"], "created_at").ok()?,
        updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
            .ok()
            .flatten(),
        web_url: optional_text(value, "html_url"),
        path: text(value, "path"),
        line: value["line"]
            .as_u64()
            .or_else(|| value["original_line"].as_u64())
            .map(|line| line as u32),
        side,
        in_reply_to: value["in_reply_to_id"].as_u64().map(|id| id.to_string()),
    })
}

/// A GraphQL actor's login as REST spells it: GraphQL drops the `[bot]` that
/// marks an app's account.
fn graphql_login(actor: &Value) -> String {
    let login = text(actor, "login");
    if actor["__typename"] == "Bot" && !login.ends_with("[bot]") {
        format!("{login}[bot]")
    } else {
        login
    }
}

fn map_review_thread(value: &Value) -> Option<ForgeReviewThread> {
    let side = match value["diffSide"].as_str() {
        Some("LEFT") => ForgeDiffSide::Left,
        Some("RIGHT") => ForgeDiffSide::Right,
        _ => ForgeDiffSide::Unknown,
    };
    let comments = value["comments"]["nodes"]
        .as_array()?
        .iter()
        .map(|comment| {
            let comment_id = comment["databaseId"]
                .as_u64()
                .map(|id| id.to_string())
                .or_else(|| optional_text(comment, "id"))?;
            Some(ForgeReviewComment {
                comment_id,
                thread_id: optional_text(value, "id"),
                author: graphql_login(&comment["author"]),
                body: text(comment, "body"),
                created_at: parse_datetime(&comment["createdAt"], "createdAt").ok()?,
                updated_at: parse_optional_datetime(comment.get("updatedAt"), "updatedAt")
                    .ok()
                    .flatten(),
                web_url: optional_text(comment, "url"),
                path: text(value, "path"),
                line: value["line"]
                    .as_u64()
                    .or_else(|| value["originalLine"].as_u64())
                    .map(|line| line as u32),
                side,
                in_reply_to: comment["replyTo"]["id"].as_str().map(ToOwned::to_owned),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ForgeReviewThread {
        thread_id: optional_text(value, "id")?,
        path: text(value, "path"),
        line: value["line"]
            .as_u64()
            .or_else(|| value["originalLine"].as_u64())
            .map(|line| line as u32),
        side,
        resolved: value["isResolved"].as_bool()?,
        outdated: value["isOutdated"].as_bool()?,
        comments,
    })
}

fn review_state(value: &Value) -> Option<ForgeReviewState> {
    Some(
        match value["state"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "approved" => ForgeReviewState::Approved,
            "changes_requested" => ForgeReviewState::ChangesRequested,
            "commented" => ForgeReviewState::Commented,
            "dismissed" => ForgeReviewState::Dismissed,
            "pending" => ForgeReviewState::Pending,
            _ => return None,
        },
    )
}

fn map_review(value: &Value) -> Option<ForgeReview> {
    let state = review_state(value)?;
    Some(ForgeReview {
        author: text(&value["user"], "login"),
        state,
        submitted_at: parse_optional_datetime(value.get("submitted_at"), "submitted_at")
            .ok()
            .flatten(),
        body: optional_text(value, "body").filter(|body| !body.is_empty()),
    })
}

fn strict_checks(classic: Option<&Value>, rules: Option<&[Value]>) -> Option<bool> {
    if rules.into_iter().flatten().any(|rule| {
        rule["type"] == "required_status_checks"
            && rule["parameters"]["strict_required_status_checks_policy"].as_bool() == Some(true)
    }) {
        return Some(true);
    }
    classic.map(|rule| rule["strict"].as_bool() == Some(true))
}

fn actions_run_id(row: &Value) -> Option<&str> {
    ["details_url", "html_url"].into_iter().find_map(|field| {
        let (_, path) = row[field].as_str()?.split_once("/actions/runs/")?;
        let id = path.split(['/', '?', '#']).next()?;
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
    })
}

fn map_check_run(value: &Value) -> ForgeCheck {
    let started_at = parse_optional_datetime(value.get("started_at"), "started_at")
        .ok()
        .flatten();
    let completed_at = parse_optional_datetime(value.get("completed_at"), "completed_at")
        .ok()
        .flatten();
    ForgeCheck {
        name: text(value, "name"),
        status: github_check_status(
            value["status"].as_str().unwrap_or_default(),
            value["conclusion"].as_str(),
        ),
        details_url: optional_text(value, "html_url")
            .or_else(|| optional_text(value, "details_url")),
        required: None,
        expected: None,
        description: optional_text(&value["output"], "title")
            .or_else(|| optional_text(&value["output"], "summary")),
        duration_ms: duration_ms(started_at.as_ref(), completed_at.as_ref()),
        started_at,
        completed_at,
    }
}

fn map_status_context(value: &Value) -> ForgeCheck {
    let updated_at = parse_optional_datetime(value.get("updated_at"), "updated_at")
        .ok()
        .flatten();
    let created_at = parse_optional_datetime(value.get("created_at"), "created_at")
        .ok()
        .flatten();
    ForgeCheck {
        name: text(value, "context"),
        status: github_check_status(value["state"].as_str().unwrap_or_default(), None),
        details_url: optional_text(value, "target_url"),
        required: None,
        expected: None,
        description: optional_text(value, "description"),
        duration_ms: duration_ms(created_at.as_ref(), updated_at.as_ref()),
        started_at: created_at,
        completed_at: updated_at,
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[tokio::test]
    async fn a_new_detail_read_shares_a_pending_head_but_not_finished_reviews() {
        let client = GitHubClient::new("https://github.com", "", 120).unwrap();
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "test".into(),
            repo: "repo".into(),
        };
        let first = client.snapshot(&repo, 7);
        first.reviews.complete.set(Ok(Vec::new())).unwrap();
        let next = client.snapshot(&repo, 7);
        assert!(Arc::ptr_eq(&first.pr, &next.pr));
        assert!(!next.reviews.complete.initialized());
        next.pr.set(Ok(serde_json::Value::Null)).unwrap();
        let last = client.snapshot(&repo, 7);
        assert!(!last.pr.initialized());
        assert!(Arc::ptr_eq(&next.reviews, &last.reviews));
    }
}
