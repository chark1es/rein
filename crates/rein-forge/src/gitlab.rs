//! GitLab (gitlab.com and self-hosted) client.
//!
//! GitLab's REST v4 has everything the PR view needs: merge requests,
//! paginated diffs, discussions with resolvable inline notes, and pipelines
//! with jobs.
//!
//! Authentication is a personal access token in `PRIVATE-TOKEN`. GitLab does
//! not implement RFC 8628 device authorization; see `docs/forges.md`.

use async_trait::async_trait;
use rein_protocol::{
    ForgeActionBlock, ForgeCapabilities, ForgeCheck, ForgeCheckStatus, ForgeChecks,
    ForgeChecksState, ForgeComment, ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage,
    ForgeDiffSide, ForgeFileDiff, ForgeFileStatus, ForgeIssue, ForgeIssueComment,
    ForgeIssueCommentPage, ForgeIssueFilter, ForgeIssuePage, ForgeIssueUpdate, ForgeKind,
    ForgeLabel, ForgeMergeMethod, ForgeMergeable, ForgeNewPr, ForgePrAction, ForgePrActions,
    ForgePrFilter, ForgePrNotice, ForgePrState, ForgePrSummary, ForgePullRequest, ForgeRepoRef,
    ForgeReview, ForgeReviewComment, ForgeReviewState, ForgeReviewThread, ForgeReviewVerdict,
};
use reqwest::Method;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::actions::{PrFacts, comment_notice, ready_title, refused, same_head};
use crate::common::{
    aggregate_review, duration_ms, encode_project_path, end_times, finish_checks,
    gitlab_check_status, if_readable, lenient_datetime, optional_deadline, optional_read,
    optional_text, parse_datetime, parse_optional_datetime, split_message, text, validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, header_u64};
use crate::pulls::{check_head, full_sha};
use crate::remote::{api_base_url, validate_base_url};
use crate::signals::{gitlab_train_removal, optional};
use crate::{Forge, ForgeViewer, MergeQueueHistory, MergeQueueRemoval, PrPage, PrWatchSignals};

mod artifacts;
mod pr_actions;
mod pr_review;

/// Job pages read when GitLab states no total (100 jobs each). Without a
/// total, more pages than this is an error.
const JOB_PAGES_UNCOUNTED: usize = 5;

/// The most jobs read when GitLab states the pipeline's total (`x-total`).
/// Large monorepo pipelines run several hundred jobs; a longer list is an
/// error rather than a guess.
const JOB_ROWS_MAX: u64 = 5_000;

/// The most job pages read for a stated total (100 jobs each, the most
/// GitLab serves per page).
const JOB_PAGES_MAX: u64 = JOB_ROWS_MAX / 100;

/// The title markers that make a merge request a draft. Servers before 14.8
/// also take `WIP`.
const DRAFT_MARKERS: &[&str] = &["Draft:", "[Draft]", "(Draft)", "WIP:", "[WIP]"];

/// GitLab's access level for a developer, who may merge and manage merge
/// requests unless a branch rule says otherwise.
const DEVELOPER: u64 = 30;

/// GitLab REST v4 client.
pub struct GitLabClient {
    http: ForgeHttp,
    api: String,
    base_url: String,
}

impl GitLabClient {
    /// Builds a client for one account.
    pub fn new(base_url: &str, token: &str, requests_per_minute: u32) -> Result<Self> {
        Self::with_scheme(base_url, token, requests_per_minute, false)
    }

    /// Builds a client that sends the token as `Authorization: Bearer`.
    ///
    /// For a token imported from `glab`: after `glab auth login` in the
    /// browser it is an OAuth access token, which GitLab accepts only as a
    /// Bearer token, never in `PRIVATE-TOKEN`. GitLab takes personal,
    /// project and group access tokens as Bearer too, so a `glab` holding
    /// one of those works the same.
    pub fn with_bearer(base_url: &str, token: &str, requests_per_minute: u32) -> Result<Self> {
        Self::with_scheme(base_url, token, requests_per_minute, true)
    }

    fn with_scheme(
        base_url: &str,
        token: &str,
        requests_per_minute: u32,
        bearer: bool,
    ) -> Result<Self> {
        let base_url = validate_base_url(base_url)?;
        let api = api_base_url(ForgeKind::GitLab, &base_url);
        let auth = if token.trim().is_empty() {
            None
        } else if bearer {
            crate::http::auth_header("authorization", &format!("Bearer {}", token.trim()))
        } else {
            crate::http::auth_header("private-token", token.trim())
        };
        let http = ForgeHttp::new(
            ForgeKind::GitLab,
            &base_url,
            auth,
            "application/json",
            requests_per_minute,
        )?;
        Ok(Self {
            http,
            api,
            base_url,
        })
    }

    fn project_url(&self, repo: &ForgeRepoRef) -> String {
        format!("{}/projects/{}", self.api, encode_project_path(repo))
    }

    fn mr_url(&self, repo: &ForgeRepoRef, number: u32) -> String {
        format!("{}/merge_requests/{number}", self.project_url(repo))
    }

    async fn get_pages(&self, url: &str, max_pages: usize) -> Result<(Vec<Value>, bool)> {
        let mut values = Vec::new();
        let mut next = Some(url.to_owned());
        let mut page = 0;
        while let Some(current) = next {
            page += 1;
            if page > max_pages {
                return Ok((values, true));
            }
            let response = self
                .http
                .request(Method::GET, &current, None, false)
                .await?;
            let headers = response.headers.clone();
            let value = match self.http.json(response) {
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) if page > 1 => {
                    return Err(ForgeError::Parse("missing later GitLab page".into()));
                }
                result => result?,
            };
            let array = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("invalid GitLab list".into()))?;
            values.extend(array.iter().cloned());
            next = self.http.next_page(&headers, &current)?;
            if next.is_none()
                && (header_u64(&headers, "x-total")
                    .is_some_and(|total| total > values.len() as u64)
                    || header_u64(&headers, "x-next-page").is_some_and(|page| page > 0))
            {
                return Ok((values, true));
            }
        }
        Ok((values, false))
    }

    /// Every job of a pipeline, or an error when the list is incomplete.
    ///
    /// Page one's `x-total` (and `x-total-pages`) sizes the read, up to
    /// [`JOB_ROWS_MAX`] jobs; a larger total is an error before page two.
    /// A total that changes between pages, more rows than the total, a list
    /// that ends before it, or, without a total, more than
    /// [`JOB_PAGES_UNCOUNTED`] pages is an error too. A 403 or 404 on page
    /// one is returned as is (the caller falls back to the pipeline row); on
    /// a later page it is an incomplete list.
    async fn job_pages(&self, url: &str) -> Result<Vec<Value>> {
        let incomplete = || ForgeError::Parse("incomplete GitLab job list".into());
        let mut values = Vec::new();
        let mut total = None;
        let mut max_pages = JOB_PAGES_UNCOUNTED;
        let mut next = Some(url.to_owned());
        let mut page = 0;
        while let Some(current) = next.take() {
            page += 1;
            if page > max_pages {
                return Err(incomplete());
            }
            let response = self
                .http
                .request(Method::GET, &current, None, false)
                .await?;
            let headers = response.headers.clone();
            let value = match self.http.json(response) {
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) if page > 1 => {
                    return Err(ForgeError::Parse("missing later GitLab page".into()));
                }
                result => result?,
            };
            let rows = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("invalid GitLab list".into()))?;
            values.extend(rows.iter().cloned());
            if let Some(count) = header_u64(&headers, "x-total") {
                // A total that changes between pages is a moving list.
                if *total.get_or_insert(count) != count || values.len() as u64 > count {
                    return Err(incomplete());
                }
                if page == 1 {
                    if count > JOB_ROWS_MAX {
                        return Err(ForgeError::Parse(format!(
                            "the GitLab pipeline has {count} jobs, more than rein reads"
                        )));
                    }
                    let per_page = (rows.len() as u64).max(1);
                    let pages = header_u64(&headers, "x-total-pages")
                        .unwrap_or_else(|| count.div_ceil(per_page))
                        .max(1);
                    if pages > JOB_PAGES_MAX {
                        return Err(incomplete());
                    }
                    max_pages = usize::try_from(pages).map_err(|_| incomplete())?;
                }
            }
            next = self.http.next_page(&headers, &current)?;
            if next.is_none()
                && (total.is_some_and(|count| count != values.len() as u64)
                    || header_u64(&headers, "x-next-page").is_some_and(|page| page > 0))
            {
                return Err(incomplete());
            }
        }
        Ok(values)
    }

    async fn fetch_mr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.http.get_json(&self.mr_url(repo, number)).await
    }

    /// The pipeline of the merge request's head commit `sha`, or `Null`.
    ///
    /// Right after a push GitLab can still name the previous commit's
    /// pipeline, whose jobs say nothing about `sha`.
    async fn head_pipeline(&self, repo: &ForgeRepoRef, mr: &Value, sha: &str) -> Result<Value> {
        let named = &mr["head_pipeline"];
        let of_another_commit = !sha.is_empty()
            && named["sha"].as_str().is_some_and(|ran| ran != sha)
            && !runs_on_merge_result(named);
        if named["id"].as_u64().is_some() && !of_another_commit {
            return Ok(named.clone());
        }
        let url = format!("{}/pipelines?sha={sha}&per_page=1", self.project_url(repo));
        let value = self.http.get_json(&url).await?;
        // No pipeline is an empty list; anything else is not an answer.
        Ok(value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("invalid GitLab pipeline list".into()))?
            .first()
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// A pipeline's jobs, or its own status when it lists none.
    async fn pipeline_checks(
        &self,
        repo: &ForgeRepoRef,
        pipeline: &Value,
    ) -> Result<Vec<ForgeCheck>> {
        let mut checks = Vec::new();
        if let Some(id) = pipeline["id"].as_u64() {
            let jobs_url = format!(
                "{}/pipelines/{id}/jobs?per_page=100",
                self.project_url(repo)
            );
            // Jobs this token may not list (hidden pipelines answer 403 or
            // 404) leave the pipeline's own status, which already sums every
            // job. Any other failure fails the read: a rate limit or a 5xx is
            // not an empty job list.
            let jobs = match self.job_pages(&jobs_url).await {
                Ok(jobs) => jobs,
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) => Vec::new(),
                Err(error) => return Err(error),
            };
            for job in &jobs {
                checks.push(map_job(job));
            }
        }
        if checks.is_empty() && pipeline["status"].as_str().is_some() {
            checks.push(map_pipeline(pipeline));
        }
        Ok(checks)
    }

    /// Refuses a pipeline that is not known to have tested commit `head`.
    ///
    /// A merged-results or merge-train pipeline runs on a merge commit GitLab
    /// made, which has the head as a parent.
    async fn check_pipeline_head(
        &self,
        repo: &ForgeRepoRef,
        pipeline: &Value,
        head: &str,
    ) -> Result<()> {
        if let Some(ran) = pipeline["sha"].as_str().filter(|sha| !sha.is_empty()) {
            if ran.eq_ignore_ascii_case(head) {
                return Ok(());
            }
            if runs_on_merge_result(pipeline) {
                let url = format!("{}/repository/commits/{ran}", self.project_url(repo));
                let commit = match self.http.get_json(&url).await {
                    Ok(commit) => commit,
                    Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) => Value::Null,
                    Err(error) => return Err(error),
                };
                if commit["parent_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|parent| parent.eq_ignore_ascii_case(head))
                {
                    return Ok(());
                }
            }
        }
        Err(ForgeError::Conflict(format!(
            "the merge request's pipeline is not known to have run on {head}, so nothing was re-run; read the checks again"
        )))
    }

    /// Retries the head pipeline's failed jobs. The pipeline whose jobs were
    /// read is the one retried, whatever is pushed meanwhile.
    async fn retry_head_pipeline(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: Option<&str>,
    ) -> Result<u32> {
        validate_repo(repo)?;
        let expected = expected_head.map(full_sha).transpose()?;
        let mr = self.fetch_mr(repo, number).await?;
        let sha = text(&mr, "sha");
        if let Some(expected) = &expected {
            check_head(expected, &sha, "re-run")?;
        }
        let pipeline = self.head_pipeline(repo, &mr, &sha).await?;
        let id = pipeline["id"].as_u64().ok_or_else(|| {
            ForgeError::Conflict("the merge request has no pipeline to retry".into())
        })?;
        // The expected SHA is optional, but the current MR is always the
        // authority. A merge train can still name the previous head.
        self.check_pipeline_head(repo, &pipeline, &sha).await?;
        let checks = self.pipeline_checks(repo, &pipeline).await?;
        let failed = finish_checks(repo, number, sha.clone(), checks).failed;
        if failed == 0 {
            return Err(ForgeError::Conflict(
                "there are no failed checks to re-run".into(),
            ));
        }
        // A push while the jobs were read makes them old news, even
        // when no commit was supplied by the caller.
        let mr = self.fetch_mr(repo, number).await?;
        let current = text(&mr, "sha");
        if let Some(expected) = &expected {
            check_head(expected, &current, "re-run")?;
        } else if !current.eq_ignore_ascii_case(&sha) {
            return Err(ForgeError::Conflict(
                "the merge request changed while reading jobs; read the checks again".into(),
            ));
        }
        // Retry re-queues only the pipeline's failed jobs.
        self.http
            .post_json(
                &format!("{}/pipelines/{id}/retry", self.project_url(repo)),
                &json!({}),
            )
            .await?;
        Ok(failed)
    }
}

/// Whether a pipeline runs on the merge of the head into its target (merged
/// results, merge trains), so its `sha` is not the head commit.
fn runs_on_merge_result(pipeline: &Value) -> bool {
    pipeline["ref"].as_str().is_some_and(|name| {
        name.starts_with("refs/merge-requests/")
            && (name.ends_with("/merge") || name.ends_with("/train"))
    })
}

#[async_trait]
impl Forge for GitLabClient {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> ForgeCapabilities {
        crate::capabilities(ForgeKind::GitLab)
    }

    async fn viewer(&self) -> Result<ForgeViewer> {
        let value = self.http.get_json(&format!("{}/user", self.api)).await?;
        let login = text(&value, "username");
        if login.is_empty() {
            return Err(ForgeError::Parse("GitLab returned no username".into()));
        }
        Ok(ForgeViewer {
            login,
            display_name: optional_text(&value, "name"),
            scopes: optional_text(&value, "state")
                .map(|state| vec![state])
                .unwrap_or_default(),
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
        let mut query = vec![
            ("state", "opened".to_owned()),
            ("per_page", "50".to_owned()),
            ("page", page.to_string()),
            ("order_by", "updated_at".to_owned()),
            ("sort", "desc".to_owned()),
        ];
        match filter {
            ForgePrFilter::Open => {}
            ForgePrFilter::Mine => query.push(("scope", "created_by_me".to_owned())),
            ForgePrFilter::ByBranch { branch, owner } => {
                crate::common::refuse_fork_head(repo, None, owner.as_deref())?;
                query.push(("source_branch", branch.clone()));
            }
            ForgePrFilter::ReviewRequested => {
                let viewer = self.viewer().await?;
                let user = self
                    .http
                    .get_json(&format!(
                        "{}/users?username={}",
                        self.api,
                        urlencode(&viewer.login)
                    ))
                    .await?;
                let id = user
                    .as_array()
                    .and_then(|users| users.first())
                    .and_then(|user| user["id"].as_u64())
                    .ok_or_else(|| {
                        ForgeError::NotFound("could not resolve the GitLab viewer id".into())
                    })?;
                query.push(("reviewer_id", id.to_string()));
            }
        }
        let url = format!(
            "{}/merge_requests?{}",
            self.project_url(repo),
            encode_query(&query)
        );
        let value = self.http.get_json(&url).await?;
        let items = value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("GitLab returned no merge request list".into()))?;
        let prs = items
            .iter()
            .filter_map(|item| map_mr_summary(repo, item))
            .collect::<Vec<_>>();
        Ok(PrPage {
            has_more: items.len() == 50,
            prs,
            page,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let value = self.fetch_mr(repo, number).await?;
        let mut pr = map_mr_detail(repo, &value)?;
        let deadline = optional_deadline();
        pr.reviewers = optional_read(deadline, self.reviewers(repo, number, &value))
            .await
            .and_then(Result::ok)
            .unwrap_or_default();
        pr.summary.review = aggregate_review(&pr.reviewers);
        // GitLab omits line counts on the MR, so the detail sums the diff once.
        // An `overflow` answer, or a change GitLab collapsed or left out as too
        // large, means the list is incomplete: a partial sum would be a wrong
        // number, so the counts stay unknown instead.
        if let Some(Ok((_, additions, deletions, files, truncated))) =
            optional_read(deadline, self.change_stats(repo, number)).await
            && !truncated
        {
            pr.additions = additions;
            pr.deletions = deletions;
            pr.line_counts_known = true;
            pr.changed_files = files;
            pr.changed_files_known = true;
        }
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
            "{}/diffs?page={page}&per_page={per_page}",
            self.mr_url(repo, number)
        );
        let value = match self.http.get_json(&url).await {
            Ok(value) => value,
            Err(ForgeError::NotFound(_)) | Err(ForgeError::Http { status: 404, .. }) => {
                // Older GitLab exposes the diff only through `/changes`.
                let changes = self
                    .http
                    .get_json(&format!("{}/changes", self.mr_url(repo, number)))
                    .await?;
                let items = changes["changes"].as_array().cloned().unwrap_or_default();
                let (files, has_more) =
                    crate::diff::paginate(items.iter().map(map_change).collect(), page, per_page);
                return Ok(ForgeDiffPage {
                    repo: repo.clone(),
                    number,
                    files,
                    page,
                    per_page,
                    has_more,
                });
            }
            Err(error) => return Err(error),
        };
        let items = value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("GitLab returned no diff list".into()))?;
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files: items.iter().map(map_change).collect(),
            page,
            per_page,
            has_more: items.len() == per_page as usize,
        })
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let url = format!("{}/discussions?per_page=100", self.mr_url(repo, number));
        let (discussions, _) = self.get_pages(&url, 5).await?;
        let mut comments = Vec::new();
        let mut threads = Vec::new();
        for discussion in &discussions {
            let notes = discussion["notes"].as_array().cloned().unwrap_or_default();
            let inline = notes.iter().any(|note| note.get("position").is_some());
            if inline {
                if let Some(thread) = map_discussion_thread(discussion, &notes) {
                    threads.push(thread);
                }
            } else {
                comments.extend(notes.iter().filter_map(map_note_comment));
            }
        }
        // A failed read is an error, not "nobody approved": the watch would
        // take an old approval for a new one after it.
        let mr = if_readable(self.fetch_mr(repo, number).await)?.unwrap_or(Value::Null);
        let reviews = self.reviewers(repo, number, &mr).await?;
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            has_more: discussions.len() >= 500,
            comments,
            threads,
            reviews,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        validate_repo(repo)?;
        let mr = self.fetch_mr(repo, number).await?;
        let sha = mr["sha"].as_str().unwrap_or_default().to_owned();
        let pipeline = self.head_pipeline(repo, &mr, &sha).await?;
        // The MR may still point at a previous merged-results pipeline.
        // Only publish its jobs if it actually tested this head.
        if !pipeline.is_null() {
            match self.check_pipeline_head(repo, &pipeline, &sha).await {
                Ok(()) => {}
                Err(ForgeError::Conflict(_)) => {
                    return Ok(finish_checks(repo, number, sha, Vec::new()));
                }
                Err(error) => return Err(error),
            }
        }
        let checks = self.pipeline_checks(repo, &pipeline).await?;
        Ok(finish_checks(repo, number, sha, checks))
    }

    async fn watch_signals(&self, repo: &ForgeRepoRef, number: u32) -> Result<PrWatchSignals> {
        validate_repo(repo)?;
        let mr = self
            .http
            .get_json(&format!(
                "{}?include_diverged_commits_count=true",
                self.mr_url(repo, number)
            ))
            .await?;
        if matches!(mr["state"].as_str(), Some("merged" | "closed")) {
            return Ok(PrWatchSignals {
                head_sha: optional_text(&mr, "sha"),
                ended: true,
                ..PrWatchSignals::default()
            });
        }
        Ok(PrWatchSignals {
            head_sha: optional_text(&mr, "sha"),
            rebase_required: optional("rebase", self.rebase_required(repo, &mr).await)?,
            // A blocking manual job is a job like any other, so the check
            // list already names everything that waits.
            approvals: Some(Vec::new()),
            workflows: crate::WorkflowRuns::NotApplicable,
            base_sha: None,
            base_branch: optional_text(&mr, "target_branch"),
            ended: false,
            merge_queue: optional("merge train", self.merge_train_history(repo, number).await)?,
        })
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let url = format!("{}/commits?per_page=100", self.mr_url(repo, number));
        let (values, _) = self.get_pages(&url, 5).await?;
        // GitLab lists the newest commit first; the tab reads oldest first.
        let commits = values
            .iter()
            .rev()
            .filter_map(|value| {
                let sha = optional_text(value, "id")?;
                let (title, body) = split_message(&text(value, "message"));
                Some(ForgeCommit {
                    sha,
                    title: optional_text(value, "title").unwrap_or(title),
                    body,
                    author: text(value, "author_name"),
                    author_login: None,
                    authored_at: parse_optional_datetime(
                        value.get("authored_date"),
                        "authored_date",
                    )
                    .ok()
                    .flatten(),
                    web_url: optional_text(value, "web_url"),
                })
            })
            .collect::<Vec<_>>();
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            truncated: values.len() >= 500,
            commits,
        })
    }

    async fn rerun_failed_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<u32> {
        self.retry_head_pipeline(repo, number, None).await
    }

    async fn rerun_failed_checks_at(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
    ) -> Result<u32> {
        self.retry_head_pipeline(repo, number, Some(expected_head))
            .await
    }

    async fn pr_actions(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePrActions> {
        validate_repo(repo)?;
        let project_url = self.project_url(repo);
        let approvals_url = format!("{}/approvals", self.mr_url(repo, number));
        let user_url = format!("{}/user", self.api);
        let token_url = format!("{}/personal_access_tokens/self", self.api);
        let (mr, project, approvals, viewer, token) = futures::try_join!(
            self.fetch_mr(repo, number),
            self.http.get_json(&project_url),
            async { if_readable(self.http.get_json(&approvals_url).await) },
            async { Ok::<_, ForgeError>(self.http.get_json(&user_url).await.ok()) },
            // Only a personal access token says what it may do.
            async { Ok::<_, ForgeError>(self.http.get_json(&token_url).await.ok()) },
        )?;
        let own = viewer
            .as_ref()
            .and_then(|viewer| viewer["id"].as_u64())
            .is_some_and(|id| mr["author"]["id"].as_u64() == Some(id));
        let lacks_scope = token
            .as_ref()
            .and_then(|token| token["scopes"].as_array())
            .is_some_and(|scopes| !scopes.iter().any(|scope| scope == "api"));
        let account = if lacks_scope {
            Some(ForgeActionBlock::TokenScope)
        } else if project["archived"].as_bool() == Some(true) {
            Some(ForgeActionBlock::NotPermitted)
        } else {
            None
        };
        // A role inherited from a parent group is in neither field; then the
        // forge's own answer decides.
        let role = ["project_access", "group_access"]
            .into_iter()
            .filter_map(|key| project["permissions"][key]["access_level"].as_u64())
            .max();
        let manage = account.or((!own && role.is_some_and(|role| role < DEVELOPER))
            .then_some(ForgeActionBlock::NotPermitted));
        let approvals = approvals.unwrap_or(Value::Null);
        let approve = if approvals["user_has_approved"].as_bool() == Some(true) {
            Some(ForgeActionBlock::AlreadyApproved)
        } else if approvals["user_can_approve"].as_bool() == Some(false) {
            Some(if own {
                ForgeActionBlock::OwnPullRequest
            } else {
                ForgeActionBlock::NotPermitted
            })
        } else {
            None
        };
        let may_not_merge = (mr["user"]["can_merge"].as_bool() == Some(false))
            .then_some(ForgeActionBlock::NotPermitted);
        let source = mr["source_project_id"].as_u64();
        PrFacts {
            repo,
            number,
            state: map_mr_summary(repo, &mr)
                .ok_or_else(|| {
                    ForgeError::Parse("GitLab returned an incomplete merge request".into())
                })?
                .state,
            draft: mr["draft"].as_bool().unwrap_or(false),
            head_sha: optional_text(&mr, "sha"),
            // GitLab names a fork only by id.
            head_repo: (source != mr["target_project_id"].as_u64())
                .then(|| source.map_or_else(|| "unknown".to_owned(), |id| format!("project {id}"))),
            merge_methods: merge_methods(&project),
            merge: account.or(may_not_merge).or(merge_block(&mr)).or(
                // A direct merge would jump the merge train; the header offers
                // to join it.
                (project["merge_trains_enabled"].as_bool() == Some(true))
                    .then_some(ForgeActionBlock::MergeQueue),
            ),
            approve: account.or(approve),
            // The REST API has approvals and no way to request changes.
            request_changes: Some(ForgeActionBlock::Unsupported),
            manage,
            resolve_threads: manage,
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
        let mr = self.fetch_mr(repo, number).await?;
        same_head(mr["sha"].as_str(), head_sha)?;
        let url = self.mr_url(repo, number);
        match action {
            ForgePrAction::Merge { method } => {
                let squash = *method == ForgeMergeMethod::Squash;
                self.http
                    .put_json(
                        &format!("{url}/merge"),
                        &json!({"sha": head_sha, "squash": squash}),
                    )
                    .await
                    .map_err(|error| refused(not_allowed(error)))?;
            }
            ForgePrAction::Review {
                verdict: ForgeReviewVerdict::Approve,
                body,
            } => {
                self.http
                    .post_json(&format!("{url}/approve"), &json!({"sha": head_sha}))
                    .await
                    .map_err(not_allowed)?;
                if !body.trim().is_empty() {
                    return Ok(comment_notice(
                        self.create_comment(repo, number, rein_protocol::trim_message(body))
                            .await,
                    ));
                }
            }
            ForgePrAction::Review {
                verdict: ForgeReviewVerdict::RequestChanges,
                ..
            } => {
                return Err(ForgeError::Unsupported(
                    "GitLab's API cannot request changes; post a comment instead".into(),
                ));
            }
            ForgePrAction::Close => {
                self.http
                    .put_json(&url, &json!({"state_event": "close"}))
                    .await?;
            }
            ForgePrAction::Reopen => {
                self.http
                    .put_json(&url, &json!({"state_event": "reopen"}))
                    .await?;
            }
            ForgePrAction::MarkReady => {
                let title = ready_title(&text(&mr, "title"), DRAFT_MARKERS)?;
                self.http.put_json(&url, &json!({"title": title})).await?;
            }
            ForgePrAction::ResolveThread {
                thread_id,
                resolved,
            } => {
                // The id goes into the path.
                if thread_id.is_empty()
                    || !thread_id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                {
                    return Err(ForgeError::InvalidRequest(format!(
                        "invalid thread id {thread_id:?}"
                    )));
                }
                self.http
                    .put_json(
                        &format!("{url}/discussions/{thread_id}"),
                        &json!({"resolved": resolved}),
                    )
                    .await?;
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
        let Some(thread_id) = thread_id else {
            // A general note is a discussion too; GitLab creates one per note.
            let url = format!("{}/notes", self.mr_url(repo, number));
            let value = self.http.post_json(&url, &json!({"body": body})).await?;
            return Ok(ForgeReviewComment {
                comment_id: value["id"]
                    .as_u64()
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| comment_id.to_owned()),
                thread_id: None,
                author: text(&value["author"], "username"),
                body: text(&value, "body"),
                created_at: parse_datetime(&value["created_at"], "created_at")
                    .unwrap_or_else(|_| chrono::Utc::now()),
                updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
                    .ok()
                    .flatten(),
                web_url: None,
                path: String::new(),
                line: None,
                side: ForgeDiffSide::Unknown,
                in_reply_to: Some(comment_id.to_owned()),
            });
        };
        let url = format!(
            "{}/discussions/{thread_id}/notes",
            self.mr_url(repo, number)
        );
        let value = self.http.post_json(&url, &json!({"body": body})).await?;
        map_note_comment(&value)
            .map(|comment| ForgeReviewComment {
                comment_id: comment.comment_id,
                thread_id: Some(thread_id.to_owned()),
                author: comment.author,
                body: comment.body,
                created_at: comment.created_at,
                updated_at: comment.updated_at,
                web_url: comment.web_url,
                path: String::new(),
                line: None,
                side: ForgeDiffSide::Unknown,
                in_reply_to: Some(comment_id.to_owned()),
            })
            .ok_or_else(|| ForgeError::Parse("GitLab returned no note".into()))
    }

    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment> {
        validate_repo(repo)?;
        let url = format!("{}/notes", self.mr_url(repo, number));
        let value = self.http.post_json(&url, &json!({"body": body})).await?;
        map_note_comment(&value).ok_or_else(|| ForgeError::Parse("GitLab returned no note".into()))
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
        crate::common::refuse_fork_head(repo, request.head_repo.as_ref(), None)?;
        if request.head.trim().is_empty() || request.base.trim().is_empty() {
            return Err(ForgeError::InvalidRequest(
                "opening an MR needs a source and a target branch".into(),
            ));
        }
        let url = format!("{}/merge_requests", self.project_url(repo));
        let title = if request.draft {
            // GitLab marks a draft by the title prefix; its create endpoint
            // has no separate boolean field. A title that already says Draft
            // or WIP is left alone rather than prefixed twice.
            crate::common::draft_title(
                &request.title,
                "Draft: ",
                &["Draft:", "Draft ", "[Draft]", "(Draft)", "WIP:", "[WIP]"],
            )
        } else {
            request.title.clone()
        };
        let value = self
            .http
            .post_json_within(
                &url,
                &json!({
                    "source_branch": request.head,
                    "target_branch": request.base,
                    "title": title,
                    "description": request.body,
                }),
                budget,
            )
            .await?;
        map_mr_detail(repo, &value)
    }

    async fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        filter: ForgeIssueFilter,
        page: u32,
        query: Option<&str>,
    ) -> Result<ForgeIssuePage> {
        crate::issues::gitlab::list(&self.http, &self.api, repo, filter, page, query).await
    }

    async fn get_issue(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeIssue> {
        crate::issues::gitlab::get(&self.http, &self.api, repo, number).await
    }

    async fn list_issue_comments(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        cursor: Option<&str>,
    ) -> Result<ForgeIssueCommentPage> {
        crate::issues::gitlab::comments(&self.http, &self.api, repo, number, cursor).await
    }

    async fn comment_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeIssueComment> {
        crate::issues::gitlab::comment(&self.http, &self.api, repo, number, body).await
    }

    async fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        issue: &rein_protocol::NewIssue,
    ) -> Result<ForgeIssue> {
        crate::issues::gitlab::create(&self.http, &self.api, repo, issue).await
    }

    async fn update_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        update: &ForgeIssueUpdate,
    ) -> Result<ForgeIssue> {
        crate::issues::gitlab::update(&self.http, &self.api, repo, number, update).await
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
}

impl GitLabClient {
    /// Whether GitLab refuses the merge until the branch is rebased.
    ///
    /// GitLab names one blocker at a time, so `need_rebase` can hide behind a
    /// missing approval. The project's merge method and the commit distance
    /// answer it then: only the fast-forward and semi-linear methods need a
    /// branch that contains the newest target commit.
    async fn rebase_required(&self, repo: &ForgeRepoRef, mr: &Value) -> Result<Option<bool>> {
        match mr["detailed_merge_status"].as_str() {
            Some("need_rebase") => return Ok(Some(true)),
            Some("mergeable") => return Ok(Some(false)),
            // Not worked out yet, or a conflict, which is reported as one.
            None
            | Some(
                "unchecked" | "checking" | "preparing" | "approvals_syncing" | "conflict"
                | "cannot_be_merged" | "broken_status",
            ) => return Ok(None),
            Some(_) => {}
        }
        match mr["diverged_commits_count"].as_u64() {
            None => return Ok(None),
            Some(0) => return Ok(Some(false)),
            Some(_) => {}
        }
        let project = self.http.get_json(&self.project_url(repo)).await?;
        Ok(project["merge_method"]
            .as_str()
            .map(|method| matches!(method, "ff" | "rebase_merge")))
    }

    /// The newest time the merge train dropped the MR, from the system note
    /// GitLab leaves: the train itself forgets an MR it removed.
    async fn merge_train_history(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Option<MergeQueueHistory>> {
        let notes = self
            .http
            .get_json(&format!(
                "{}/notes?order_by=created_at&sort=desc&per_page=100",
                self.mr_url(repo, number)
            ))
            .await?;
        let notes = notes
            .as_array()
            .ok_or_else(|| ForgeError::Parse("invalid GitLab note list".into()))?;
        let last_removal = notes
            .iter()
            .filter(|note| note["system"].as_bool() == Some(true))
            .find_map(|note| {
                Some(MergeQueueRemoval {
                    reason: gitlab_train_removal(&text(note, "body"))?,
                    id: note["id"].as_u64()?.to_string(),
                    removed_at: lenient_datetime(note, "created_at")?,
                })
            });
        Ok(Some(MergeQueueHistory { last_removal }))
    }

    async fn reviewers(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        mr: &Value,
    ) -> Result<Vec<ForgeReview>> {
        let mut reviews = Vec::new();
        if let Some(approved) = mr["approved_by"].as_array() {
            for approval in approved {
                reviews.push(ForgeReview {
                    author: text(&approval["user"], "username"),
                    state: ForgeReviewState::Approved,
                    submitted_at: None,
                    body: None,
                });
            }
        }
        // Newer GitLab exposes an approvals endpoint with the same list.
        if reviews.is_empty()
            && let Some(value) = if_readable(
                self.http
                    .get_json(&format!("{}/approvals", self.mr_url(repo, number)))
                    .await,
            )?
            && let Some(approved) = value["approved_by"].as_array()
        {
            for approval in approved {
                reviews.push(ForgeReview {
                    author: text(&approval["user"], "username"),
                    state: ForgeReviewState::Approved,
                    submitted_at: None,
                    body: None,
                });
            }
        }
        if let Some(reviewers) = mr["reviewers"].as_array() {
            for reviewer in reviewers {
                let login = text(reviewer, "username");
                if reviews.iter().any(|review| review.author == login) {
                    continue;
                }
                reviews.push(ForgeReview {
                    author: login,
                    state: ForgeReviewState::Pending,
                    submitted_at: None,
                    body: None,
                });
            }
        }
        Ok(reviews)
    }

    /// The MR's changes, their summed line counts and whether GitLab cut the
    /// list off.
    ///
    /// When `overflow` is true the `changes` array is incomplete, and a change
    /// marked `collapsed` or `too_large` carries an incomplete patch of its
    /// own. Either way the line totals and file count would be partial; the
    /// caller keeps them unknown.
    async fn change_stats(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(Value, u32, u32, u32, bool)> {
        let value = self
            .http
            .get_json(&format!("{}/changes", self.mr_url(repo, number)))
            .await?;
        let changes = value["changes"]
            .as_array()
            .cloned()
            .ok_or_else(|| ForgeError::Parse("GitLab returned no changes collection".into()))?;
        let mut additions = 0;
        let mut deletions = 0;
        for change in &changes {
            let (adds, dels) = count_diff(&text(change, "diff"));
            additions += adds;
            deletions += dels;
        }
        let files = changes.len() as u32;
        let overflow = value["overflow"].as_bool().unwrap_or(false);
        let truncated = overflow || changes.iter().any(change_truncated);
        Ok((value, additions, deletions, files, truncated))
    }
}

/// GitLab answers `401` to a merge or an approval the account may not make.
/// The read right before it proved the token, so it is a permission.
fn not_allowed(error: ForgeError) -> ForgeError {
    match error {
        ForgeError::Unauthorized { forge, message } => ForgeError::Forbidden { forge, message },
        other => other,
    }
}

/// How the project merges, its default first. A squash still lands the way
/// the project's merge method says.
fn merge_methods(project: &Value) -> Vec<ForgeMergeMethod> {
    let plain = match project["merge_method"].as_str() {
        Some("ff") => ForgeMergeMethod::FastForward,
        _ => ForgeMergeMethod::Merge,
    };
    match project["squash_option"].as_str() {
        Some("always") => vec![ForgeMergeMethod::Squash],
        Some("default_on") => vec![ForgeMergeMethod::Squash, plain],
        Some("default_off") => vec![plain, ForgeMergeMethod::Squash],
        _ => vec![plain],
    }
}

/// What GitLab says stands between an open MR and its merge.
fn merge_block(mr: &Value) -> Option<ForgeActionBlock> {
    use ForgeActionBlock::{
        Behind, Checking, Conflicts, Draft, NotApplicable, NotMergeable, RequiredChecks, Rules,
    };
    let Some(status) = mr["detailed_merge_status"].as_str() else {
        // Before GitLab 15.6.
        return match mr["merge_status"].as_str() {
            Some("can_be_merged") => None,
            Some("cannot_be_merged") => Some(Conflicts),
            _ => Some(Checking),
        };
    };
    match status {
        "mergeable" => None,
        "unchecked" | "checking" | "preparing" | "approvals_syncing" => Some(Checking),
        "conflict" => Some(Conflicts),
        "draft_status" => Some(Draft),
        "need_rebase" => Some(Behind),
        "not_open" => Some(NotApplicable),
        "ci_must_pass" | "ci_still_running" | "status_checks_must_pass" => Some(RequiredChecks),
        "not_approved"
        | "requested_changes"
        | "discussions_not_resolved"
        | "blocked_status"
        | "merge_request_blocked"
        | "policies_denied"
        | "security_policy_violations"
        | "jira_association_missing"
        | "locked_paths"
        | "locked_lfs_files"
        | "title_regex"
        | "merge_time" => Some(Rules),
        _ => Some(NotMergeable),
    }
}

fn encode_query(pairs: &[(&str, String)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn urlencode(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
}

pub(crate) fn map_mr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["iid"].as_u64()? as u32;
    let updated_at = parse_datetime(&value["updated_at"], "updated_at").ok()?;
    let draft = value["draft"].as_bool().unwrap_or(false);
    let state = if value["state"].as_str() == Some("merged") {
        ForgePrState::Merged
    } else if value["state"].as_str() == Some("closed") {
        ForgePrState::Closed
    } else if draft {
        ForgePrState::Draft
    } else {
        ForgePrState::Open
    };
    let (merged_at, closed_at) = end_times(
        state,
        lenient_datetime(value, "merged_at"),
        lenient_datetime(value, "closed_at"),
        updated_at,
    );
    Some(ForgePrSummary {
        reviews_incomplete: None,
        repo: repo.clone(),
        number,
        title: text(value, "title"),
        state,
        author: text(&value["author"], "username"),
        head_branch: text(value, "source_branch"),
        base_branch: text(value, "target_branch"),
        head_sha: optional_text(value, "sha"),
        updated_at,
        merged_at,
        closed_at,
        web_url: optional_text(value, "web_url").unwrap_or_default(),
        checks: ForgeChecksState::Unknown,
        review: ForgeReviewState::Pending,
        draft,
    })
}

fn map_mr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_mr_summary(repo, value)
        .ok_or_else(|| ForgeError::Parse("GitLab returned an incomplete merge request".into()))?;
    let labels = value["labels"]
        .as_array()
        .map(|labels| {
            labels
                .iter()
                .filter_map(|label| {
                    let name = label
                        .as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| optional_text(label, "name"))?;
                    let color = optional_text(label, "color")
                        .map(|color| color.trim_start_matches('#').to_owned());
                    Some(ForgeLabel { name, color })
                })
                .collect()
        })
        .unwrap_or_default();
    let mergeable = if value["has_conflicts"].as_bool().unwrap_or(false) {
        ForgeMergeable::Conflicting
    } else {
        match value["detailed_merge_status"].as_str() {
            // A branch that only has to be rebased has no conflict.
            Some("mergeable")
            | Some("ci_still_running")
            | Some("not_approved")
            | Some("need_rebase") => ForgeMergeable::Mergeable,
            Some("conflict") | Some("cannot_be_merged") => ForgeMergeable::Conflicting,
            _ => match value["merge_status"].as_str() {
                Some("can_be_merged") => ForgeMergeable::Mergeable,
                Some("cannot_be_merged") => ForgeMergeable::Conflicting,
                _ => ForgeMergeable::Unknown,
            },
        }
    };
    let changed_files = value["changes_count"]
        .as_str()
        .and_then(|count| count.trim_end_matches('+').parse::<u32>().ok())
        .or_else(|| value["changes_count"].as_u64().map(|count| count as u32))
        .unwrap_or(0);
    Ok(ForgePullRequest {
        summary,
        body: text(value, "description"),
        labels,
        mergeable,
        base_sha: optional_text(&value["diff_refs"], "base_sha"),
        additions: 0,
        deletions: 0,
        // GitLab's merge request object carries no line totals; they only
        // exist per file, so the counts are unknown rather than zero.
        line_counts_known: false,
        changed_files,
        changed_files_known: true,
        commits: 0,
        created_at: parse_datetime(&value["created_at"], "created_at")
            .unwrap_or_else(|_| chrono::Utc::now()),
        reviewers: Vec::new(),
        merge_commit_sha: optional_text(value, "merge_commit_sha"),
    })
}

fn map_change(value: &Value) -> ForgeFileDiff {
    let diff = text(value, "diff");
    let (additions, deletions) = count_diff(&diff);
    let status = if value["new_file"].as_bool().unwrap_or(false) {
        ForgeFileStatus::Added
    } else if value["deleted_file"].as_bool().unwrap_or(false) {
        ForgeFileStatus::Deleted
    } else if value["renamed_file"].as_bool().unwrap_or(false) {
        ForgeFileStatus::Renamed
    } else {
        ForgeFileStatus::Modified
    };
    let path = if value["new_path"]
        .as_str()
        .is_some_and(|path| !path.is_empty())
    {
        text(value, "new_path")
    } else {
        text(value, "old_path")
    };
    ForgeFileDiff {
        path,
        previous_path: optional_text(value, "old_path"),
        status,
        additions,
        deletions,
        binary: diff.is_empty() && !value["new_file"].as_bool().unwrap_or(false),
        truncated: change_truncated(value),
        patch: (!diff.is_empty()).then_some(diff),
    }
}

/// Counts a change's added and removed lines by the first character inside a
/// hunk.
///
/// Only the file header before the first `@@` is a marker; inside a hunk a
/// content line that itself begins `+++` or `---` is still an added or removed
/// line.
fn count_diff(diff: &str) -> (u32, u32) {
    let mut additions = 0;
    let mut deletions = 0;
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (additions, deletions)
}

/// Whether GitLab cut this change's patch short (`collapsed`) or omitted it
/// because it was too large (`too_large`).
fn change_truncated(value: &Value) -> bool {
    value["collapsed"].as_bool().unwrap_or(false) || value["too_large"].as_bool().unwrap_or(false)
}

fn map_note_comment(value: &Value) -> Option<ForgeComment> {
    if value["system"].as_bool().unwrap_or(false) {
        return None;
    }
    Some(ForgeComment {
        comment_id: value["id"].as_u64()?.to_string(),
        author: text(&value["author"], "username"),
        body: text(value, "body"),
        created_at: parse_datetime(&value["created_at"], "created_at").ok()?,
        updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
            .ok()
            .flatten(),
        web_url: None,
    })
}

fn map_discussion_thread(value: &Value, notes: &[Value]) -> Option<ForgeReviewThread> {
    let first = notes.first()?;
    let position = &first["position"];
    let path = if position["new_path"]
        .as_str()
        .is_some_and(|path| !path.is_empty())
    {
        text(position, "new_path")
    } else {
        text(position, "old_path")
    };
    let side = if position["new_line"].as_u64().is_some() {
        ForgeDiffSide::Right
    } else if position["old_line"].as_u64().is_some() {
        ForgeDiffSide::Left
    } else {
        ForgeDiffSide::Unknown
    };
    let line = position["new_line"]
        .as_u64()
        .or_else(|| position["old_line"].as_u64())
        .map(|line| line as u32);
    let resolved = notes
        .iter()
        .any(|note| note["resolved"].as_bool().unwrap_or(false));
    let comments = notes
        .iter()
        .filter_map(|note| {
            map_note_comment(note).map(|comment| ForgeReviewComment {
                comment_id: comment.comment_id,
                thread_id: optional_text(value, "id"),
                author: comment.author,
                body: comment.body,
                created_at: comment.created_at,
                updated_at: comment.updated_at,
                web_url: comment.web_url,
                path: path.clone(),
                line,
                side,
                in_reply_to: None,
            })
        })
        .collect();
    Some(ForgeReviewThread {
        thread_id: optional_text(value, "id")?,
        path,
        line,
        side,
        resolved,
        outdated: false,
        comments,
    })
}

fn map_job(value: &Value) -> ForgeCheck {
    let started_at = parse_optional_datetime(value.get("started_at"), "started_at")
        .ok()
        .flatten();
    let completed_at = parse_optional_datetime(value.get("finished_at"), "finished_at")
        .ok()
        .flatten();
    let allow_failure = value["allow_failure"].as_bool();
    ForgeCheck {
        name: text(value, "name"),
        status: job_status(
            gitlab_check_status(value["status"].as_str().unwrap_or_default()),
            allow_failure == Some(true),
        ),
        details_url: optional_text(value, "web_url"),
        // A job that may not fail is what GitLab gates the merge on.
        required: allow_failure.map(|allowed| !allowed),
        expected: None,
        description: optional_text(value, "failure_reason"),
        duration_ms: value["duration"]
            .as_f64()
            .map(|seconds| (seconds * 1000.0) as u64)
            .or_else(|| duration_ms(started_at.as_ref(), completed_at.as_ref())),
        started_at,
        completed_at,
    }
}

/// A job's status as the pipeline counts it.
///
/// GitLab passes a pipeline "with warnings" when a job that is allowed to fail
/// fails or is cancelled, and a manual job that is allowed to fail (the usual
/// manual deploy) never holds the pipeline up. Both read as neutral, so such a
/// job neither fails the PR nor keeps it pending forever. A blocking manual
/// job (`allow_failure: false`) really does wait for someone, and stays
/// "action required".
fn job_status(status: ForgeCheckStatus, allow_failure: bool) -> ForgeCheckStatus {
    match status {
        ForgeCheckStatus::Failure
        | ForgeCheckStatus::Cancelled
        | ForgeCheckStatus::TimedOut
        | ForgeCheckStatus::ActionRequired
            if allow_failure =>
        {
            ForgeCheckStatus::Neutral
        }
        status => status,
    }
}

fn map_pipeline(value: &Value) -> ForgeCheck {
    ForgeCheck {
        name: "pipeline".into(),
        status: gitlab_check_status(value["status"].as_str().unwrap_or_default()),
        details_url: optional_text(value, "web_url"),
        required: None,
        expected: None,
        description: optional_text(value, "ref"),
        started_at: None,
        completed_at: None,
        duration_ms: value["duration"]
            .as_f64()
            .map(|seconds| (seconds * 1000.0) as u64),
    }
}
