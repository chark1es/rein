//! GitCafe client (`git.cafe`, REST at `/api`).
//!
//! GitCafe has no self-hosted installs: production and staging are its only
//! hosts. A personal access token, or the login the `cafe` CLI stores, goes
//! out as a bearer token. Filters name people by actor id rather than handle,
//! writes that depend on what was read carry the pull request's `version`, and
//! a diff is read in two steps: the changed paths, then their hunks.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::{
    ForgeCapabilities, ForgeCheck, ForgeCheckStatus, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff,
    ForgeFileStatus, ForgeKind, ForgeLabel, ForgeMergeable, ForgeNewPr, ForgePrFilter,
    ForgePrState, ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment,
    ForgeReviewState, ForgeReviewThread,
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::common::{
    aggregate_review, end_times, finish_checks, github_check_status, lenient_datetime,
    optional_text, split_message, text, validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, encode_path_segment};
use crate::paging::{PageCursors, PageSource, PageStyle, all_pages, with_query};
use crate::remote::{api_base_url, validate_base_url_for};
use crate::{Forge, ForgeViewer, PrPage};

const KIND: ForgeKind = ForgeKind::GitCafe;
/// Rows per page of everything read in full.
const PAGE_ROWS: &str = "100";
/// Paths one hunk read may name, and so the largest diff page.
const DIFF_FILES: u32 = 64;
/// The most of an open's budget kept for reading back a pull request whose
/// draft step failed.
const DRAFT_READ_RESERVE: std::time::Duration = std::time::Duration::from_secs(5);

const PAGES: PageStyle = PageStyle {
    forge: "GitCafe",
    parameter: "after",
    next: |value| optional_text(value, "next").filter(|next| !next.is_empty()),
};

/// The account a token acts for.
#[derive(Clone)]
struct Principal {
    actor_id: String,
    handle: String,
    display_name: Option<String>,
}

/// GitCafe REST client.
pub struct GitCafeClient {
    http: ForgeHttp,
    api: String,
    base_url: String,
    principal: OnceCell<Principal>,
    cursors: PageCursors,
}

#[async_trait]
impl PageSource for GitCafeClient {
    async fn read_page(&self, url: &str) -> Result<Value> {
        self.http.get_json(url).await
    }
}

impl GitCafeClient {
    /// Builds a client for one account.
    pub fn new(base_url: &str, token: &str, requests_per_minute: u32) -> Result<Self> {
        let base_url = validate_base_url_for(KIND, base_url)?;
        let token = token.trim();
        let auth = (!token.is_empty())
            .then(|| crate::http::auth_header("authorization", &format!("Bearer {token}")))
            .flatten();
        let http = ForgeHttp::new(
            KIND,
            &base_url,
            auth,
            "application/json",
            requests_per_minute,
        )?;
        Ok(Self {
            http,
            api: api_base_url(KIND, &base_url),
            base_url,
            principal: OnceCell::new(),
            cursors: PageCursors::default(),
        })
    }

    fn repo_url(&self, repo: &ForgeRepoRef) -> String {
        format!(
            "{}/repos/{}/{}",
            self.api,
            encode_path_segment(&repo.owner),
            encode_path_segment(&repo.repo)
        )
    }

    fn pr_url(&self, repo: &ForgeRepoRef, number: u32) -> String {
        format!("{}/pulls/{number}", self.repo_url(repo))
    }

    async fn fetch_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.http.get_json(&self.pr_url(repo, number)).await
    }

    async fn principal(&self) -> Result<Principal> {
        self.principal
            .get_or_try_init(|| async {
                let value = self
                    .http
                    .get_json(&format!("{}/auth/principal", self.api))
                    .await?;
                match (
                    optional_text(&value, "actorId"),
                    optional_text(&value, "handle"),
                ) {
                    (Some(actor_id), Some(handle)) => Ok(Principal {
                        actor_id,
                        handle,
                        display_name: optional_text(&value, "displayName"),
                    }),
                    _ => Err(ForgeError::Parse(
                        "GitCafe did not say which account the token belongs to".into(),
                    )),
                }
            })
            .await
            .cloned()
    }

    async fn rows(&self, url: &str, max_pages: usize) -> Result<(Vec<Value>, bool)> {
        let url = with_query(url, &[("limit", PAGE_ROWS)]);
        all_pages(self, &PAGES, "items", &url, max_pages).await
    }

    /// Submitted reviews. They need their own permission, which a token that
    /// only reads pull requests lacks; it then reads the rest without them.
    async fn review_rows(&self, repo: &ForgeRepoRef, number: u32) -> Result<(Vec<Value>, bool)> {
        match self
            .rows(&format!("{}/reviews", self.pr_url(repo, number)), 5)
            .await
        {
            Err(ForgeError::Forbidden { .. }) => Ok((Vec::new(), false)),
            result => result,
        }
    }

    /// Posts a comment and maps the answer.
    async fn post_comment(&self, url: &str, body: &str, page_url: &str) -> Result<Remark> {
        let value = self.http.post_json(url, &json!({"body": body})).await?;
        map_remark(&value, page_url)
            .ok_or_else(|| ForgeError::Parse("GitCafe returned no comment".into()))
    }
}

#[async_trait]
impl Forge for GitCafeClient {
    fn kind(&self) -> ForgeKind {
        KIND
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> ForgeCapabilities {
        crate::capabilities(KIND)
    }

    async fn viewer(&self) -> Result<ForgeViewer> {
        let principal = self.principal().await?;
        Ok(ForgeViewer {
            login: principal.handle,
            display_name: principal.display_name,
            // GitCafe has no way to read a token's permissions back.
            scopes: Vec::new(),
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
        let mut query: Vec<(&str, String)> = vec![
            ("state", "open".into()),
            ("sort", "newest".into()),
            ("limit", "50".into()),
        ];
        // Every filter takes a JSON list.
        match filter {
            ForgePrFilter::Open => {}
            ForgePrFilter::Mine => {
                let me = self.principal().await?.actor_id;
                query.push(("authors", json!([me]).to_string()));
            }
            ForgePrFilter::ReviewRequested => {
                let me = self.principal().await?.actor_id;
                query.push(("reviewers", json!([me]).to_string()));
            }
            ForgePrFilter::ByBranch { branch, owner } => {
                crate::common::refuse_fork_head(repo, None, owner.as_deref())?;
                query.push(("sourceBranches", json!([branch]).to_string()));
            }
        }
        let query = query
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>();
        let url = with_query(&format!("{}/pulls/", self.repo_url(repo)), &query);
        let list = self.cursors.page(self, &PAGES, "items", &url, page).await?;
        Ok(PrPage {
            prs: list
                .items
                .iter()
                .filter_map(|item| map_pr_summary(repo, item))
                .collect(),
            page,
            has_more: list.has_more,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let pr_url = self.pr_url(repo, number);
        let value = self.fetch_pr(repo, number).await?;
        let mut pr = map_pr_detail(repo, &value)?;
        // A single pull request names neither its labels nor its reviewers.
        let (status, labels, reviewers, commits) = (
            format!("{pr_url}/status"),
            format!("{pr_url}/labels"),
            format!("{pr_url}/reviewers"),
            format!("{pr_url}/commits"),
        );
        let (status, labels, reviewers, commits) = tokio::join!(
            self.http.get_json(&status),
            self.rows(&labels, 2),
            self.rows(&reviewers, 2),
            self.rows(&commits, 5)
        );
        pr.mergeable = match status
            .as_ref()
            .ok()
            .and_then(|status| status["merge"]["conflicts"].as_str())
        {
            Some("conflicting") => ForgeMergeable::Conflicting,
            Some("none") => ForgeMergeable::Mergeable,
            _ => ForgeMergeable::Unknown,
        };
        pr.labels = labels
            .map(|(rows, _)| rows.iter().filter_map(map_label).collect())
            .unwrap_or_default();
        pr.reviewers = reviewers
            .map(|(rows, _)| rows.iter().map(map_reviewer).collect())
            .unwrap_or_default();
        pr.summary.review = aggregate_review(&pr.reviewers);
        pr.commits = commits.map_or(0, |(rows, _)| rows.len() as u32);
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
        let per_page = per_page.clamp(1, DIFF_FILES);
        let page = page.max(1);
        let pr_url = self.pr_url(repo, number);
        // The version pins every page to the same commits: a push between two
        // reads is refused instead of mixing them.
        let version = self.fetch_pr(repo, number).await?["version"]
            .as_u64()
            .ok_or_else(|| ForgeError::Parse("the pull request has no version".into()))?;
        let (pinned, limit) = (version.to_string(), per_page.to_string());
        let url = with_query(
            &format!("{pr_url}/changes"),
            &[
                ("expectedVersion", pinned.as_str()),
                ("limit", limit.as_str()),
            ],
        );
        let list = self.cursors.page(self, &PAGES, "items", &url, page).await?;
        let paths = list
            .items
            .iter()
            .filter(|file| !is_true(file, "binary") && !is_true(file, "tooLarge"))
            .filter_map(|file| file["path"].as_str())
            .collect::<Vec<_>>();
        let hunks = if paths.is_empty() {
            Value::Null
        } else {
            self.http
                .post_json(
                    &format!("{pr_url}/diff-files"),
                    &json!({"paths": paths, "expectedVersion": version}),
                )
                .await?
        };
        let read = hunks["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| Some((file["path"].as_str()?, file)))
            .collect::<HashMap<_, _>>();
        let files = list
            .items
            .iter()
            .filter_map(|file| {
                let detail = file["path"].as_str().and_then(|path| read.get(path));
                map_file(detail.copied().unwrap_or(file))
            })
            .collect();
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files,
            page,
            per_page,
            has_more: list.has_more,
        })
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let comments = format!("{}/comments/", self.pr_url(repo, number));
        let (comments, reviews) =
            tokio::join!(self.rows(&comments, 10), self.review_rows(repo, number));
        let ((comments, more_comments), (reviews, more_reviews)) = (comments?, reviews?);
        let (comments, threads) = conversation(&comments, &repo.pr_web_url(number));
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            comments,
            threads,
            reviews: reviews.iter().map(map_review).collect(),
            has_more: more_comments || more_reviews,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        let sha = optional_text(&pr, "headOid")
            .ok_or_else(|| ForgeError::Parse("GitCafe has not reported the head commit".into()))?;
        let url = with_query(
            &format!(
                "{}/commits/{}/checks",
                self.repo_url(repo),
                encode_path_segment(&sha)
            ),
            &[("limit", PAGE_ROWS)],
        );
        let status = format!("{}/status", self.pr_url(repo, number));
        let (first, status) = tokio::join!(self.http.get_json(&url), self.http.get_json(&status));
        let first = first?;
        let (runs, truncated) = if (PAGES.next)(&first).is_some() {
            all_pages(self, &PAGES, "items", &url, 5).await?
        } else {
            let runs = first["items"]
                .as_array()
                .cloned()
                .ok_or_else(|| ForgeError::Parse("GitCafe returned no list of checks".into()))?;
            (runs, false)
        };
        if truncated {
            return Err(ForgeError::Parse("incomplete GitCafe check list".into()));
        }
        // Checks that have not started are listed apart, on the first page.
        let unstarted = first["unstarted"].as_array().cloned().unwrap_or_default();
        let mut checks = newest_runs(&runs)
            .into_iter()
            .chain(&unstarted)
            .map(map_check)
            .collect::<Vec<_>>();
        let contexts = status.ok();
        for check in &mut checks {
            check.required = contexts
                .as_ref()
                .and_then(|status| status["checks"]["contexts"].as_array())
                .and_then(|contexts| {
                    contexts
                        .iter()
                        .find(|context| context["context"].as_str() == Some(check.name.as_str()))
                })
                .and_then(|context| context["required"].as_bool());
        }
        Ok(finish_checks(repo, number, sha, checks))
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let (rows, truncated) = self
            .rows(&format!("{}/commits", self.pr_url(repo, number)), 5)
            .await?;
        let web_url = repo.web_url();
        let mut commits = rows
            .iter()
            .filter_map(|commit| map_commit(&web_url, commit))
            .collect::<Vec<_>>();
        // GitCafe does not promise an order; the tab reads oldest first.
        commits.sort_by_key(|commit| commit.authored_at);
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            commits,
            truncated,
        })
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
        let root = thread_id.unwrap_or(comment_id);
        let url = format!(
            "{}/comments/{}/replies",
            self.pr_url(repo, number),
            slug_id(root)?
        );
        let mut reply = self
            .post_comment(&url, body, &repo.pr_web_url(number))
            .await?
            .into_review_comment();
        reply.in_reply_to = Some(comment_id.to_owned());
        Ok(reply)
    }

    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment> {
        validate_repo(repo)?;
        let url = format!("{}/comments/", self.pr_url(repo, number));
        Ok(self
            .post_comment(&url, body, &repo.pr_web_url(number))
            .await?
            .comment)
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
                "opening a pull request needs a source and a target branch".into(),
            ));
        }
        let started = std::time::Instant::now();
        let left = || budget.saturating_sub(started.elapsed());
        // The head is named by its repository's id.
        let repo_url = self.repo_url(repo);
        let repository = tokio::time::timeout(budget, self.http.get_json(&repo_url))
            .await
            .map_err(|_| ForgeError::Network("GitCafe did not answer in time".into()))??;
        let id = optional_text(&repository, "id")
            .ok_or_else(|| ForgeError::Parse("GitCafe returned a repository without id".into()))?;
        let mut body = json!({
            "repo": id,
            "source": request.head,
            "target": request.base,
            "title": request.title,
        });
        if !request.body.trim().is_empty() {
            body["description"] = json!(request.body);
        }
        let mut value = self
            .http
            .post_json_within(&format!("{repo_url}/pulls/"), &body, left())
            .await?;
        if request.draft {
            // A pull request is opened ready for review and made a draft
            // after. If the second step fails the request exists all the same,
            // so it is returned as it is instead of failing the whole open:
            // its `draft` says what the caller got.
            let number = value["number"].as_u64().unwrap_or_default();
            let pull_url = format!("{repo_url}/pulls/{number}");
            let reserve = (left() / 4).min(DRAFT_READ_RESERVE);
            let drafted = self
                .http
                .post_json_within(
                    &format!("{pull_url}/draft"),
                    &json!({"expectedVersion": value["version"]}),
                    left().saturating_sub(reserve),
                )
                .await;
            match drafted {
                Ok(_) => value["draft"] = json!(true),
                Err(error) => {
                    tracing::warn!(%error, number, "GitCafe opened the pull request but did not confirm it as a draft");
                    // Only the answer may be lost, so ask what it is now.
                    // Without that, what the open returned stands.
                    let read = self.http.get_json_fresh(&pull_url);
                    if let Ok(Ok(current)) = tokio::time::timeout(left(), read).await {
                        if let Ok(pr) = map_pr_detail(repo, &current) {
                            return Ok(pr);
                        }
                    }
                }
            }
        }
        map_pr_detail(repo, &value)
    }
}

fn is_true(value: &Value, key: &str) -> bool {
    value[key].as_bool() == Some(true)
}

/// Checks an opaque id before it goes into a path.
fn slug_id(id: &str) -> Result<&str> {
    let valid = !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    valid
        .then_some(id)
        .ok_or_else(|| ForgeError::InvalidRequest(format!("invalid comment id {id:?}")))
}

/// An actor's handle. Someone synced from GitHub who linked a GitCafe profile
/// goes by that profile, so their own words are recognised as theirs.
fn actor_login(actor: &Value) -> String {
    match actor["kind"].as_str() {
        Some("github") => {
            optional_text(&actor["linkedProfile"], "handle").unwrap_or_else(|| text(actor, "login"))
        }
        _ => text(actor, "handle"),
    }
}

fn verdict(value: &Value) -> ForgeReviewState {
    match value.as_str() {
        Some("approve") => ForgeReviewState::Approved,
        Some("request_changes") => ForgeReviewState::ChangesRequested,
        Some("dismissed") => ForgeReviewState::Dismissed,
        Some("comment") => ForgeReviewState::Commented,
        _ => ForgeReviewState::Pending,
    }
}

fn pr_state(value: &Value) -> ForgePrState {
    match value["state"].as_str().unwrap_or_default() {
        "merged" => ForgePrState::Merged,
        // GitHub merged a synced pull request before the sync said so.
        "open" if value["providerMerge"].is_object() => ForgePrState::Merged,
        "closed" => ForgePrState::Closed,
        _ if is_true(value, "draft") => ForgePrState::Draft,
        _ => ForgePrState::Open,
    }
}

fn map_label(value: &Value) -> Option<ForgeLabel> {
    Some(ForgeLabel {
        name: optional_text(value, "name")?,
        color: optional_text(value, "color").map(|color| color.trim_start_matches('#').to_owned()),
    })
}

fn map_reviewer(value: &Value) -> ForgeReview {
    let latest = &value["latestReview"];
    ForgeReview {
        author: actor_login(&value["actor"]),
        state: if latest["dismissedAt"].is_string() {
            ForgeReviewState::Dismissed
        } else {
            verdict(&latest["verdict"])
        },
        submitted_at: None,
        body: None,
    }
}

fn map_review(value: &Value) -> ForgeReview {
    ForgeReview {
        author: actor_login(&value["author"]),
        state: if value["dismissedAt"].is_string() {
            ForgeReviewState::Dismissed
        } else {
            verdict(&value["verdict"])
        },
        submitted_at: lenient_datetime(value, "createdAt"),
        body: optional_text(value, "body").filter(|body| !body.trim().is_empty()),
    }
}

fn map_pr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["number"].as_u64()? as u32;
    let updated_at = lenient_datetime(value, "updatedAt")?;
    let state = pr_state(value);
    let merged_at = lenient_datetime(value, "mergedAt")
        .or_else(|| lenient_datetime(&value["providerMerge"], "mergedAt"));
    let (merged_at, closed_at) = end_times(
        state,
        merged_at,
        lenient_datetime(value, "closedAt"),
        updated_at,
    );
    let verdicts = value["reviewVerdicts"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| ForgeReview {
            author: String::new(),
            state: verdict(&item["verdict"]),
            submitted_at: None,
            body: None,
        })
        .collect::<Vec<_>>();
    Some(ForgePrSummary {
        reviews_incomplete: None,
        repo: repo.clone(),
        number,
        title: text(value, "title"),
        state,
        author: actor_login(&value["author"]),
        head_branch: text(value, "sourceBranch"),
        base_branch: text(value, "targetBranch"),
        head_sha: optional_text(value, "headOid"),
        updated_at,
        merged_at,
        closed_at,
        web_url: repo.pr_web_url(number),
        checks: ForgeChecksState::Unknown,
        review: aggregate_review(&verdicts),
        draft: is_true(value, "draft"),
    })
}

fn map_pr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_pr_summary(repo, value)
        .ok_or_else(|| ForgeError::Parse("GitCafe returned an incomplete pull request".into()))?;
    let count = |key: &str| value[key].as_u64().map(|count| count as u32);
    let lines = count("additions").zip(count("deletions"));
    let files = count("changedFiles");
    Ok(ForgePullRequest {
        body: text(value, "description"),
        labels: Vec::new(),
        mergeable: ForgeMergeable::Unknown,
        base_sha: optional_text(value, "observedBaseOid"),
        additions: lines.map_or(0, |(additions, _)| additions),
        deletions: lines.map_or(0, |(_, deletions)| deletions),
        line_counts_known: lines.is_some(),
        changed_files: files.unwrap_or(0),
        changed_files_known: files.is_some(),
        commits: 0,
        created_at: lenient_datetime(value, "createdAt").unwrap_or(summary.updated_at),
        reviewers: Vec::new(),
        merge_commit_sha: optional_text(value, "mergeResultOid")
            .or_else(|| optional_text(&value["providerMerge"], "mergeCommitOid")),
        summary,
    })
}

/// One comment with the anchor and thread GitCafe gives it.
struct Remark {
    comment: ForgeComment,
    thread_id: String,
    path: Option<String>,
    line: Option<u32>,
    side: ForgeDiffSide,
    resolved: bool,
    outdated: bool,
}

impl Remark {
    fn into_review_comment(self) -> ForgeReviewComment {
        let is_root = self.comment.comment_id == self.thread_id;
        ForgeReviewComment {
            in_reply_to: (!is_root).then(|| self.thread_id.clone()),
            thread_id: Some(self.thread_id),
            comment_id: self.comment.comment_id,
            author: self.comment.author,
            body: self.comment.body,
            created_at: self.comment.created_at,
            updated_at: self.comment.updated_at,
            web_url: self.comment.web_url,
            path: self.path.unwrap_or_default(),
            line: self.line,
            side: self.side,
        }
    }
}

fn map_remark(value: &Value, page_url: &str) -> Option<Remark> {
    let comment_id = optional_text(value, "id")?;
    let created_at = lenient_datetime(value, "createdAt")?;
    let line = value["line"]
        .as_u64()
        .filter(|line| *line > 0)
        .map(|line| line as u32);
    let provider = &value["providerAnchor"];
    Some(Remark {
        thread_id: optional_text(value, "threadId").unwrap_or_else(|| comment_id.clone()),
        path: optional_text(value, "path").filter(|path| !path.is_empty()),
        line,
        side: match value["side"].as_str() {
            Some("left") => ForgeDiffSide::Left,
            Some("right") => ForgeDiffSide::Right,
            _ => ForgeDiffSide::Unknown,
        },
        resolved: value["resolvedAt"].is_string(),
        // GitCafe says a line is gone only for comments synced from GitHub.
        outdated: provider["originalLine"].is_u64() && provider["line"].is_null(),
        comment: ForgeComment {
            author: actor_login(&value["author"]),
            body: text(value, "body"),
            created_at,
            updated_at: lenient_datetime(value, "updatedAt").filter(|at| *at > created_at),
            // The web has no address for a single comment that is documented.
            web_url: Some(page_url.to_owned()),
            comment_id,
        },
    })
}

/// Splits comments into general ones and inline threads, leaving out deleted
/// and hidden ones.
fn conversation(values: &[Value], page_url: &str) -> (Vec<ForgeComment>, Vec<ForgeReviewThread>) {
    let mut remarks = values
        .iter()
        .filter(|value| !value["deletedAt"].is_string() && !value["hiddenAt"].is_string())
        .filter_map(|value| map_remark(value, page_url))
        .collect::<Vec<_>>();
    remarks.sort_by_key(|remark| remark.comment.created_at);
    let mut comments = Vec::new();
    let mut threads: Vec<ForgeReviewThread> = Vec::new();
    for remark in remarks {
        let Some(path) = remark.path.clone() else {
            comments.push(remark.comment);
            continue;
        };
        let is_root = remark.comment.comment_id == remark.thread_id;
        let index = threads
            .iter()
            .position(|thread| thread.thread_id == remark.thread_id)
            .unwrap_or_else(|| {
                threads.push(ForgeReviewThread {
                    thread_id: remark.thread_id.clone(),
                    path,
                    line: remark.line,
                    side: remark.side,
                    resolved: false,
                    outdated: false,
                    comments: Vec::new(),
                });
                threads.len() - 1
            });
        let thread = &mut threads[index];
        if is_root {
            // The root comment carries the thread's state.
            thread.resolved = remark.resolved;
            thread.outdated = remark.outdated;
        }
        thread.comments.push(remark.into_review_comment());
    }
    (comments, threads)
}

/// Drops the runs a re-run replaced.
///
/// GitCafe lists every run of a commit, and a numeric id grows with each. Two
/// reporters may share a check name, so a run replaces only one of the same
/// reporter. Runs whose order is unknown are all kept, so no failure hides.
fn newest_runs(runs: &[Value]) -> Vec<&Value> {
    let mut kept: Vec<&Value> = Vec::new();
    let mut newest: HashMap<(String, String, String), (usize, u128)> = HashMap::new();
    for run in runs {
        let order = run["id"].as_str().and_then(|id| id.parse::<u128>().ok());
        let Some(order) = order else {
            kept.push(run);
            continue;
        };
        let key = (
            text(run, "provider"),
            text(run, "githubApp"),
            text(run, "name"),
        );
        match newest.get(&key).copied() {
            None => {
                newest.insert(key, (kept.len(), order));
                kept.push(run);
            }
            Some((index, held)) if order > held => {
                newest.insert(key, (index, order));
                kept[index] = run;
            }
            Some(_) => {}
        }
    }
    kept
}

fn map_check(value: &Value) -> ForgeCheck {
    let status = github_check_status(&text(value, "status"), value["conclusion"].as_str());
    ForgeCheck {
        name: text(value, "name"),
        // A conclusion this client does not know is a finished run that is
        // not known to have passed.
        status: if status == ForgeCheckStatus::Unknown && value["conclusion"].is_string() {
            ForgeCheckStatus::Failure
        } else {
            status
        },
        details_url: optional_text(value, "detailsUrl"),
        description: optional_text(value, "summary"),
        started_at: None,
        completed_at: None,
        duration_ms: None,
        required: None,
        expected: None,
    }
}

fn map_commit(repo_web_url: &str, value: &Value) -> Option<ForgeCommit> {
    let sha = optional_text(value, "oid")?;
    let message = optional_text(value, "message").unwrap_or_else(|| text(value, "summary"));
    let (title, body) = split_message(&message);
    let seconds = value["author"]["timestamp"]
        .as_i64()
        .or_else(|| value["time"].as_i64());
    Some(ForgeCommit {
        title,
        body,
        author: text(&value["author"], "name"),
        author_login: None,
        authored_at: seconds.and_then(|seconds| -> Option<DateTime<Utc>> {
            Utc.timestamp_opt(seconds, 0).single()
        }),
        web_url: Some(format!("{repo_web_url}/commit/{sha}")),
        sha,
    })
}

/// One changed file, with its hunks written as a unified patch.
fn map_file(value: &Value) -> Option<ForgeFileDiff> {
    let path = optional_text(value, "path")?;
    let binary = is_true(value, "binary");
    let mut patch = String::new();
    for hunk in value["hunks"].as_array().into_iter().flatten() {
        let number = |key: &str| hunk[key].as_u64().unwrap_or(0);
        patch.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            number("oldStart"),
            number("oldLines"),
            number("newStart"),
            number("newLines")
        ));
        for line in hunk["lines"].as_array().into_iter().flatten() {
            let origin = line["origin"].as_str().unwrap_or(" ");
            if !matches!(origin, " " | "+" | "-") {
                continue;
            }
            let content = line["content"].as_str().unwrap_or_default();
            patch.push_str(origin);
            patch.push_str(content.strip_suffix('\n').unwrap_or(content));
            patch.push('\n');
            // Only a file's last line can come without its newline.
            if !content.ends_with('\n') {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
    }
    let count = |key: &str| value[key].as_u64().unwrap_or(0) as u32;
    Some(ForgeFileDiff {
        previous_path: optional_text(value, "oldPath").filter(|previous| *previous != path),
        path,
        status: match value["status"].as_str() {
            Some("added") => ForgeFileStatus::Added,
            Some("deleted") => ForgeFileStatus::Deleted,
            Some("modified") => ForgeFileStatus::Modified,
            Some("renamed") => ForgeFileStatus::Renamed,
            Some("copied") => ForgeFileStatus::Copied,
            Some("typeChanged") => ForgeFileStatus::Changed,
            _ => ForgeFileStatus::Unknown,
        },
        additions: count("additions"),
        deletions: count("deletions"),
        // `None` for a binary file, a pure rename, and a file GitCafe finds
        // too large to send.
        patch: (!patch.is_empty()).then_some(patch),
        binary,
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_become_a_patch() {
        let file = map_file(&json!({
            "path": "src/new.rs", "oldPath": "src/old.rs", "status": "renamed",
            "additions": 1, "deletions": 1,
            "hunks": [{
                "oldStart": 1, "oldLines": 2, "newStart": 1, "newLines": 2,
                "lines": [
                    {"origin": " ", "content": "keep\n"},
                    {"origin": "-", "content": "old\n"},
                    {"origin": "+", "content": "new"},
                ],
            }],
        }))
        .unwrap();
        assert_eq!(file.previous_path.as_deref(), Some("src/old.rs"));
        assert_eq!(
            file.patch.as_deref(),
            Some("@@ -1,2 +1,2 @@\n keep\n-old\n+new\n\\ No newline at end of file\n")
        );
        let large = map_file(&json!({"path": "big.txt", "status": "modified", "tooLarge": true}));
        assert_eq!(large.unwrap().patch, None);
    }

    #[test]
    fn a_rerun_replaces_only_its_own_run() {
        let run = |id: &str, provider: &str, conclusion: &str| {
            json!({
                "id": id, "provider": provider, "name": "test",
                "status": "completed", "conclusion": conclusion,
            })
        };
        let runs = [
            run("10", "gitcafe", "failure"),
            run("11", "gitcafe", "success"),
            run("9", "github", "failure"),
            run("status:1", "external", "failure"),
        ];
        let states = newest_runs(&runs)
            .into_iter()
            .map(|run| (text(run, "id"), map_check(run).status))
            .collect::<Vec<_>>();
        assert_eq!(
            states,
            [
                ("11".to_owned(), ForgeCheckStatus::Success),
                ("9".to_owned(), ForgeCheckStatus::Failure),
                ("status:1".to_owned(), ForgeCheckStatus::Failure),
            ]
        );
    }

    #[test]
    fn a_linked_github_author_goes_by_their_gitcafe_handle() {
        let synced = json!({"kind": "github", "login": "octo", "linkedProfile": null});
        let linked = json!({"kind": "github", "login": "octo", "linkedProfile": {"handle": "ada"}});
        assert_eq!(actor_login(&synced), "octo");
        assert_eq!(actor_login(&linked), "ada");
        assert_eq!(actor_login(&json!({"kind": "unavailable"})), "");
    }

    #[test]
    fn comment_ids_never_leave_their_path_segment() {
        assert_eq!(slug_id("cmt_01-Z").unwrap(), "cmt_01-Z");
        for id in ["", "../merge", "a/b", "a?b"] {
            assert!(slug_id(id).is_err(), "{id}");
        }
    }
}
