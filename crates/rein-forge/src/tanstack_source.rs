//! TanStack Source client (`source.tanstack.com`, REST at `/api/v1`).
//!
//! TanStack Source is a private beta, so the daemon offers it only when its
//! operator turned it on; this client does not decide that. A personal access
//! token, or the login the `src` CLI stores, goes out as a bearer token.
//!
//! Times are epoch milliseconds. A list row names neither the base branch nor
//! the head commit, so each row shown is read in full. Pull requests share
//! their numbers and their conversation with issues: `/issues/{n}` holds the
//! timeline, `/pulls/{n}/comments` the line threads.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use futures::StreamExt as _;
use rein_protocol::{
    ForgeCapabilities, ForgeCheck, ForgeCheckStatus, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff,
    ForgeFileStatus, ForgeKind, ForgeLabel, ForgeMergeable, ForgeNewPr, ForgePrFilter,
    ForgePrState, ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment,
    ForgeReviewState, ForgeReviewThread,
};
use serde_json::{Value, json};

use crate::common::{
    aggregate_review, duration_ms, end_times, finish_checks, github_check_status, optional_text,
    text, validate_repo,
};
use crate::diff::CachedDiff;
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, encode_path_segment};
use crate::paging::{PageCursors, PageSource, PageStyle, all_pages, with_query};
use crate::remote::{api_base_url, validate_base_url_for};
use crate::{Forge, ForgeViewer, PrPage};

const KIND: ForgeKind = ForgeKind::TanStackSource;
/// Rows in one page Source sends. It takes no page size.
const SOURCE_ROWS: u32 = 100;
/// Rows in one page of this client: each costs a request.
const LIST_ROWS: u32 = 25;
/// Pull requests read at once while filling a list page.
const LIST_READS: usize = 6;

const PAGES: PageStyle = PageStyle {
    forge: "TanStack Source",
    parameter: "cursor",
    next: |value| optional_text(value, "next").filter(|next| !next.is_empty()),
};

/// TanStack Source REST client.
pub struct TanStackSourceClient {
    http: ForgeHttp,
    api: String,
    base_url: String,
    cursors: PageCursors,
    diffs: crate::diff::DiffCache,
}

#[async_trait]
impl PageSource for TanStackSourceClient {
    async fn read_page(&self, url: &str) -> Result<Value> {
        self.http.get_json(url).await
    }
}

impl TanStackSourceClient {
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
            cursors: PageCursors::default(),
            diffs: crate::diff::DiffCache::new(),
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

    /// The conversation shared with issues: comments, reviews and events.
    async fn timeline(&self, repo: &ForgeRepoRef, number: u32) -> Result<(Vec<Value>, bool)> {
        let url = format!("{}/issues/{number}", self.repo_url(repo));
        all_pages(self, &PAGES, "timeline", &url, 10).await
    }

    /// The changed files without their lines.
    async fn files(&self, repo: &ForgeRepoRef, number: u32) -> Result<Files> {
        let value = self
            .http
            .get_json(&format!("{}/files", self.pr_url(repo, number)))
            .await?;
        let rows = value["files"].as_array().ok_or_else(unavailable)?;
        Ok(Files {
            files: rows.iter().filter_map(map_file).collect(),
            truncated: value["truncated"].as_bool() == Some(true),
        })
    }

    /// Reads and parses the whole diff.
    async fn diff(&self, repo: &ForgeRepoRef, number: u32) -> Result<Vec<ForgeFileDiff>> {
        let url = format!("{}/diff", self.pr_url(repo, number));
        let value = match self.http.get_json(&url).await {
            Ok(value) => value,
            Err(ForgeError::TooLarge(_)) => return Ok(self.files(repo, number).await?.files),
            Err(error) => return Err(error),
        };
        let Some(patch) = value["patch"].as_str() else {
            // Without a patch, the list of files may still be known.
            return Ok(self.files(repo, number).await?.files);
        };
        let mut files = crate::diff::parse_unified_diff(patch);
        if value["truncated"].as_bool() == Some(true) {
            // The cut falls inside the last file, and what follows is missing.
            if let Some(last) = files.last_mut() {
                last.truncated = true;
            }
            let shown = files
                .iter()
                .map(|file| file.path.clone())
                .collect::<HashSet<_>>();
            let listed = self.files(repo, number).await?.files;
            files.extend(
                listed
                    .into_iter()
                    .filter(|file| !shown.contains(&file.path)),
            );
        }
        Ok(files)
    }
}

/// The changed files of a pull request.
struct Files {
    files: Vec<ForgeFileDiff>,
    truncated: bool,
}

/// Source answers `null` where it holds no data for the commits right now.
fn unavailable() -> ForgeError {
    ForgeError::NotFound(
        "TanStack Source has no changes to show for this pull request right now".into(),
    )
}

#[async_trait]
impl Forge for TanStackSourceClient {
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
        let value = self.http.get_json(&format!("{}/user", self.api)).await?;
        let login = optional_text(&value, "username")
            .filter(|login| !login.is_empty())
            .ok_or_else(|| {
                ForgeError::Parse("TanStack Source did not name the token's account".into())
            })?;
        Ok(ForgeViewer {
            login,
            display_name: optional_text(&value, "displayName"),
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
        let mut query = vec![("state", "open")];
        match filter {
            ForgePrFilter::Open => {}
            ForgePrFilter::Mine => query.push(("author", "@me")),
            ForgePrFilter::ReviewRequested => query.push(("reviewRequested", "@me")),
            ForgePrFilter::ByBranch { branch, owner } => {
                crate::common::refuse_fork_head(repo, None, owner.as_deref())?;
                query.push(("head", branch.as_str()));
            }
        }
        let url = with_query(&format!("{}/pulls", self.repo_url(repo)), &query);
        let per_source_page = SOURCE_ROWS / LIST_ROWS;
        let source_page = (page - 1) / per_source_page + 1;
        let offset = (((page - 1) % per_source_page) * LIST_ROWS) as usize;
        let list = self
            .cursors
            .page(self, &PAGES, "items", &url, source_page)
            .await?;
        let has_more = list.has_more || list.items.len() > offset + LIST_ROWS as usize;
        let numbers = list
            .items
            .iter()
            .skip(offset)
            .take(LIST_ROWS as usize)
            .filter_map(|item| item["number"].as_u64())
            .collect::<Vec<_>>();
        let details = futures::stream::iter(numbers)
            .map(|number| self.fetch_pr(repo, number as u32))
            .buffered(LIST_READS)
            .collect::<Vec<_>>()
            .await;
        let mut prs = Vec::with_capacity(details.len());
        for detail in details {
            match detail {
                Ok(value) => prs.extend(map_pr_summary(repo, &value)),
                // It was deleted, or made private, since the list was read.
                Err(ForgeError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(PrPage {
            prs,
            page,
            has_more,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let commits = format!("{}/commits", self.pr_url(repo, number));
        let (value, files, commits, timeline) = tokio::join!(
            self.fetch_pr(repo, number),
            self.files(repo, number),
            self.http.get_json(&commits),
            self.timeline(repo, number)
        );
        let value = value?;
        let mut pr = map_pr_detail(repo, &value)?;
        if let Ok(files) = files
            && !files.truncated
        {
            pr.additions = files.files.iter().map(|file| file.additions).sum();
            pr.deletions = files.files.iter().map(|file| file.deletions).sum();
            pr.line_counts_known = true;
            pr.changed_files = files.files.len() as u32;
            pr.changed_files_known = true;
        }
        pr.commits = commits
            .ok()
            .and_then(|value| Some(value["commits"].as_array()?.len() as u32))
            .unwrap_or(0);
        if let Ok((timeline, _)) = timeline {
            pr.reviewers = reviewers(&value, &timeline);
        }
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
        let pr = self.fetch_pr(repo, number).await?;
        let key =
            crate::diff::diff_cache_key(repo, number, &text(&pr, "baseSha"), &text(&pr, "headSha"));
        let files = match key.as_deref().and_then(|key| self.diffs.get(key)) {
            Some(CachedDiff::Parsed(files)) => files,
            // This client keeps the file list under `Parsed` as well.
            Some(CachedDiff::TooLarge) | None => {
                let files = std::sync::Arc::new(self.diff(repo, number).await?);
                if let Some(key) = key {
                    self.diffs
                        .put(key, CachedDiff::Parsed(std::sync::Arc::clone(&files)));
                }
                files
            }
        };
        let (files, has_more) = crate::diff::paginate(files.to_vec(), page, per_page);
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files,
            page,
            per_page,
            has_more,
        })
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let threads = format!("{}/comments", self.pr_url(repo, number));
        let (timeline, threads) =
            tokio::join!(self.timeline(repo, number), self.http.get_json(&threads));
        let (timeline, has_more) = timeline?;
        let threads = threads?;
        let page_url = repo.pr_web_url(number);
        let threads = threads
            .as_array()
            .ok_or_else(|| ForgeError::Parse("TanStack Source returned no threads".into()))?
            .iter()
            .filter_map(|thread| map_thread(thread, &page_url))
            .collect();
        let visible = timeline.iter().filter(|entry| is_visible(entry));
        let (reviews, comments): (Vec<_>, Vec<_>) =
            visible.partition(|entry| entry["review"].is_string());
        let mut comments = comments
            .into_iter()
            // Line comments are in the threads already.
            .filter(|entry| !entry["path"].is_string())
            .filter_map(|entry| map_comment(entry, &page_url))
            .collect::<Vec<_>>();
        comments.sort_by_key(|comment| comment.created_at);
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            comments,
            threads,
            reviews: reviews.into_iter().map(map_review).collect(),
            has_more,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        let sha = optional_text(&pr, "headSha").ok_or_else(|| {
            ForgeError::Parse("TanStack Source has not reported the head commit".into())
        })?;
        let runs = with_query(
            &format!("{}/check-runs", self.repo_url(repo)),
            &[("sha", sha.as_str())],
        );
        let rules = format!("{}/checks", self.pr_url(repo, number));
        let (runs, rules) = tokio::join!(self.http.get_json(&runs), self.http.get_json(&rules));
        let runs = runs?;
        let runs = runs
            .as_array()
            .ok_or_else(|| ForgeError::Parse("TanStack Source returned no check runs".into()))?;
        // Which checks the branch requires is an extra; the runs are not.
        let rules = rules
            .ok()
            .and_then(|value| value["checks"].as_array().cloned());
        Ok(finish_checks(
            repo,
            number,
            sha,
            map_checks(runs, rules.as_deref()),
        ))
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let value = self
            .http
            .get_json(&format!("{}/commits", self.pr_url(repo, number)))
            .await?;
        let web_url = repo.web_url();
        let mut commits = value["commits"]
            .as_array()
            .ok_or_else(unavailable)?
            .iter()
            .filter_map(|commit| map_commit(&web_url, commit))
            .collect::<Vec<_>>();
        commits.sort_by_key(|commit| commit.authored_at);
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            commits,
            truncated: value["commitsTruncated"].as_bool() == Some(true),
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
        let thread = root
            .parse::<u64>()
            .map_err(|_| ForgeError::InvalidRequest(format!("invalid thread id {root:?}")))?;
        let url = format!("{}/comments", self.pr_url(repo, number));
        let value = self
            .http
            .post_json(&url, &json!({"replyTo": thread, "body": body}))
            .await?;
        let posted = self.posted(&value, body, &repo.pr_web_url(number)).await?;
        // The thread's place in the diff is not in the answer, and the client
        // that replied already shows it.
        Ok(ForgeReviewComment {
            comment_id: posted.comment_id,
            thread_id: Some(root.to_owned()),
            author: posted.author,
            body: posted.body,
            created_at: posted.created_at,
            updated_at: posted.updated_at,
            web_url: posted.web_url,
            path: text(&value, "path"),
            line: positive(&value["line"]),
            side: side_of(&value["side"]),
            in_reply_to: Some(comment_id.to_owned()),
        })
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
        self.posted(&value, body, &repo.pr_web_url(number)).await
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
        let mut body = json!({
            "title": request.title,
            "head": request.head,
            "base": request.base,
            "draft": request.draft,
        });
        if !request.body.trim().is_empty() {
            body["body"] = json!(request.body);
        }
        let value = self
            .http
            .post_json_within(&format!("{}/pulls", self.repo_url(repo)), &body, budget)
            .await?;
        // An answer with every field is the pull request itself.
        if let Ok(pr) = map_pr_detail(repo, &value)
            && !pr.summary.base_branch.is_empty()
        {
            return Ok(pr);
        }
        let number = value["number"].as_u64().ok_or_else(|| {
            ForgeError::Parse(
                "TanStack Source opened the pull request but did not say its number; refresh \
                 the list to see it"
                    .into(),
            )
        })?;
        let left = budget.saturating_sub(started.elapsed());
        let detail = tokio::time::timeout(left, self.fetch_pr(repo, number as u32))
            .await
            .map_err(|_| {
                ForgeError::Unanswered("TanStack Source did not answer in time".into())
            })??;
        map_pr_detail(repo, &detail)
    }
}

impl TanStackSourceClient {
    /// The comment a write stored. What the answer leaves out is what was
    /// sent; an answer without an id cannot be shown or answered to.
    async fn posted(&self, value: &Value, body: &str, page_url: &str) -> Result<ForgeComment> {
        let id = value["id"].as_u64().ok_or_else(|| {
            ForgeError::Parse(
                "TanStack Source stored the comment but did not say its id; refresh to see it"
                    .into(),
            )
        })?;
        let author = match optional_text(value, "author") {
            Some(author) => author,
            None => self.viewer().await.map(|me| me.login).unwrap_or_default(),
        };
        Ok(ForgeComment {
            comment_id: id.to_string(),
            author,
            body: optional_text(value, "comment")
                .or_else(|| optional_text(value, "body"))
                .unwrap_or_else(|| body.to_owned()),
            created_at: millis(value, "at").unwrap_or_else(Utc::now),
            updated_at: None,
            web_url: Some(format!("{page_url}#comment-{id}")),
        })
    }
}

fn millis(value: &Value, key: &str) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(value[key].as_i64()?).single()
}

fn positive(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .filter(|line| *line > 0)
        .map(|line| line as u32)
}

fn side_of(value: &Value) -> ForgeDiffSide {
    match value.as_str() {
        Some("old") => ForgeDiffSide::Left,
        Some("new") => ForgeDiffSide::Right,
        _ => ForgeDiffSide::Unknown,
    }
}

/// A head is a branch, `refs/heads/<branch>`, or `owner:branch` for a private
/// pull request. A branch name holds no colon.
fn head_branch(head: &str) -> &str {
    let head = head.strip_prefix("refs/heads/").unwrap_or(head);
    head.split_once(':').map_or(head, |(_, branch)| branch)
}

fn pr_state(value: &Value) -> ForgePrState {
    match value["state"].as_str().unwrap_or_default() {
        "merged" => ForgePrState::Merged,
        "closed" => ForgePrState::Closed,
        _ if value["draft"].as_bool() == Some(true) => ForgePrState::Draft,
        _ => ForgePrState::Open,
    }
}

fn map_pr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["number"].as_u64()? as u32;
    let created_at = millis(value, "createdAt")?;
    let state = pr_state(value);
    let merged_at = millis(value, "mergedAt");
    // Source reports no last change, so this is the latest time it vouches
    // for: the merge, or the creation.
    let updated_at = merged_at.unwrap_or(created_at);
    let (merged_at, closed_at) = end_times(state, merged_at, None, updated_at);
    Some(ForgePrSummary {
        reviews_incomplete: None,
        repo: repo.clone(),
        number,
        title: text(value, "title"),
        state,
        author: text(value, "author"),
        head_branch: head_branch(&text(value, "head")).to_owned(),
        base_branch: text(value, "base"),
        head_sha: optional_text(value, "headSha"),
        updated_at,
        merged_at,
        closed_at,
        web_url: optional_text(value, "htmlUrl").unwrap_or_else(|| repo.pr_web_url(number)),
        checks: ForgeChecksState::Unknown,
        review: ForgeReviewState::Pending,
        draft: value["draft"].as_bool() == Some(true),
    })
}

fn map_pr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_pr_summary(repo, value).ok_or_else(|| {
        ForgeError::Parse("TanStack Source returned an incomplete pull request".into())
    })?;
    let files = value["changedFiles"].as_u64();
    Ok(ForgePullRequest {
        body: text(value, "body"),
        labels: value["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| ForgeLabel {
                name: name.to_owned(),
                color: None,
            })
            .collect(),
        mergeable: match value["mergeable"].as_bool() {
            Some(true) => ForgeMergeable::Mergeable,
            Some(false) => ForgeMergeable::Conflicting,
            // The stored answer is missing or for older commits.
            None => ForgeMergeable::Unknown,
        },
        base_sha: optional_text(value, "baseSha"),
        additions: 0,
        deletions: 0,
        line_counts_known: false,
        changed_files: files.unwrap_or(0) as u32,
        changed_files_known: files.is_some(),
        commits: 0,
        created_at: millis(value, "createdAt").unwrap_or(summary.updated_at),
        reviewers: reviewers(value, &[]),
        merge_commit_sha: optional_text(value, "mergeCommitSha"),
        summary,
    })
}

fn review_state(value: &Value) -> ForgeReviewState {
    match value.as_str() {
        Some("approved") => ForgeReviewState::Approved,
        Some("changes_requested") => ForgeReviewState::ChangesRequested,
        Some("dismissed") => ForgeReviewState::Dismissed,
        _ => ForgeReviewState::Commented,
    }
}

/// Held and hidden comments keep their row without being shown to readers.
fn is_visible(entry: &Value) -> bool {
    entry["id"].is_u64()
        && entry["moderation"]
            .as_str()
            .is_none_or(|moderation| moderation == "visible")
}

fn map_review(entry: &Value) -> ForgeReview {
    ForgeReview {
        author: text(entry, "author"),
        state: review_state(&entry["review"]),
        submitted_at: millis(entry, "at"),
        body: optional_text(entry, "comment").filter(|body| !body.trim().is_empty()),
    }
}

/// Each reviewer once: their newest verdict, or pending when a review was
/// asked for again. A request ends when the person submits one.
fn reviewers(pr: &Value, timeline: &[Value]) -> Vec<ForgeReview> {
    let mut reviewers = pr["reviewRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|login| ForgeReview {
            author: login.to_owned(),
            state: ForgeReviewState::Pending,
            submitted_at: None,
            body: None,
        })
        .collect::<Vec<_>>();
    let mut reviews = timeline
        .iter()
        .filter(|entry| is_visible(entry) && entry["review"].is_string())
        .map(map_review)
        .collect::<Vec<_>>();
    // A remark does not take back an earlier verdict, so verdicts come first.
    reviews.sort_by_key(|review| {
        (
            review.state == ForgeReviewState::Commented,
            std::cmp::Reverse(review.submitted_at),
        )
    });
    for review in reviews {
        if !reviewers.iter().any(|known| known.author == review.author) {
            reviewers.push(review);
        }
    }
    reviewers
}

fn map_comment(entry: &Value, page_url: &str) -> Option<ForgeComment> {
    let id = entry["id"].as_u64()?;
    let created_at = millis(entry, "at")?;
    Some(ForgeComment {
        comment_id: id.to_string(),
        author: text(entry, "author"),
        body: text(entry, "comment"),
        created_at,
        updated_at: millis(entry, "updatedAt").filter(|at| *at > created_at),
        web_url: Some(format!("{page_url}#comment-{id}")),
    })
}

fn map_thread(value: &Value, page_url: &str) -> Option<ForgeReviewThread> {
    let thread_id = value["id"].as_u64()?.to_string();
    let path = optional_text(value, "path").filter(|path| !path.is_empty())?;
    let line = positive(&value["line"]);
    let side = side_of(&value["side"]);
    let mut comments = value["comments"]
        .as_array()?
        .iter()
        .filter_map(|comment| map_comment(comment, page_url))
        .collect::<Vec<_>>();
    comments.sort_by_key(|comment| comment.created_at);
    let root = comments.first()?.comment_id.clone();
    Some(ForgeReviewThread {
        comments: comments
            .into_iter()
            .map(|comment| ForgeReviewComment {
                in_reply_to: (comment.comment_id != root).then(|| root.clone()),
                comment_id: comment.comment_id,
                thread_id: Some(thread_id.clone()),
                author: comment.author,
                body: comment.body,
                created_at: comment.created_at,
                updated_at: comment.updated_at,
                web_url: comment.web_url,
                path: path.clone(),
                line,
                side,
            })
            .collect(),
        thread_id,
        path,
        line,
        side,
        resolved: value["resolved"].as_bool() == Some(true),
        outdated: value["outdated"].as_bool() == Some(true),
    })
}

fn map_run(run: &Value) -> ForgeCheck {
    let started_at = millis(run, "startedAt");
    let completed_at = millis(run, "completedAt");
    let status = match run["conclusion"].as_str() {
        // An outdated run says nothing about this commit.
        Some("stale") => ForgeCheckStatus::Neutral,
        conclusion => match github_check_status(&text(run, "status"), conclusion) {
            // A conclusion this client does not know did not say it passed.
            ForgeCheckStatus::Unknown if conclusion.is_some() => ForgeCheckStatus::Failure,
            status => status,
        },
    };
    ForgeCheck {
        name: text(run, "name"),
        status,
        details_url: optional_text(run, "url"),
        description: optional_text(run, "summary").and_then(|summary| {
            let line = summary.lines().next()?.trim_start_matches('#').trim();
            (!line.is_empty()).then(|| line.to_owned())
        }),
        duration_ms: duration_ms(started_at.as_ref(), completed_at.as_ref()),
        started_at,
        completed_at,
        required: None,
        expected: None,
    }
}

/// Maps the runs of a commit, marks the ones the branch requires, and adds
/// required checks nothing has reported yet.
fn map_checks(runs: &[Value], rules: Option<&[Value]>) -> Vec<ForgeCheck> {
    let mut checks = runs
        .iter()
        // A re-run is listed beside the run it replaced.
        .filter(|run| run["view"].as_str() != Some("superseded"))
        .map(map_run)
        .collect::<Vec<_>>();
    let Some(rules) = rules else {
        return checks;
    };
    for check in &mut checks {
        check.required = Some(false);
    }
    for rule in rules {
        let name = text(rule, "name");
        // A CI job is required as `workflow/job` and reports as `job`.
        let is_required = |check: &ForgeCheck| {
            check.name == name
                || name
                    .strip_suffix(check.name.as_str())
                    .is_some_and(|workflow| workflow.ends_with('/'))
        };
        let mut reported = false;
        for check in checks.iter_mut().filter(|check| is_required(check)) {
            check.required = Some(true);
            reported = true;
        }
        if reported || name.is_empty() {
            continue;
        }
        let state = text(rule, "state");
        let status = match github_check_status(&state, Some(state.as_str())) {
            ForgeCheckStatus::Unknown => ForgeCheckStatus::Queued,
            status => status,
        };
        checks.push(ForgeCheck {
            name,
            status,
            details_url: None,
            description: optional_text(rule, "reason"),
            started_at: None,
            completed_at: None,
            duration_ms: None,
            required: Some(true),
            expected: status.is_pending().then_some(true),
        });
    }
    checks
}

fn map_commit(repo_web_url: &str, value: &Value) -> Option<ForgeCommit> {
    let sha = optional_text(value, "sha")?;
    Some(ForgeCommit {
        title: text(value, "title"),
        // Source lists only the first line of a message.
        body: None,
        author: text(&value["author"], "name"),
        author_login: None,
        authored_at: value["author"]["timestamp"]
            .as_i64()
            .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single()),
        web_url: Some(format!("{repo_web_url}/commit/{sha}")),
        sha,
    })
}

fn map_file(value: &Value) -> Option<ForgeFileDiff> {
    let path = optional_text(value, "path")?;
    let count = |key: &str| value[key].as_u64().unwrap_or(0) as u32;
    Some(ForgeFileDiff {
        previous_path: optional_text(value, "oldPath").filter(|previous| *previous != path),
        path,
        status: match value["status"].as_str() {
            Some("added") => ForgeFileStatus::Added,
            Some("removed" | "deleted") => ForgeFileStatus::Deleted,
            Some("modified") => ForgeFileStatus::Modified,
            Some("renamed") => ForgeFileStatus::Renamed,
            Some("copied") => ForgeFileStatus::Copied,
            _ => ForgeFileStatus::Unknown,
        },
        additions: count("additions"),
        deletions: count("deletions"),
        patch: None,
        binary: value["binary"].as_bool() == Some(true),
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_name_only_their_branch() {
        assert_eq!(head_branch("feature/a"), "feature/a");
        assert_eq!(head_branch("refs/heads/feature/a"), "feature/a");
        assert_eq!(head_branch("ada:feature/a"), "feature/a");
    }

    #[test]
    fn required_checks_are_marked_and_missing_ones_added() {
        let run = |name: &str, view: &str, conclusion: &str| {
            json!({
                "name": name, "view": view, "status": "completed",
                "conclusion": conclusion, "startedAt": 1_000, "completedAt": 3_000,
            })
        };
        let runs = [
            run("test", "superseded", "failure"),
            run("test", "latest", "success"),
            run("lint", "latest", "startup_failure"),
        ];
        let rules = [
            json!({"name": "ci/test", "state": "success"}),
            json!({"name": "deploy", "state": "missing"}),
        ];
        let checks = map_checks(&runs, Some(&rules));
        let seen = checks
            .iter()
            .map(|check| (check.name.as_str(), check.status, check.required))
            .collect::<Vec<_>>();
        assert_eq!(
            seen,
            [
                ("test", ForgeCheckStatus::Success, Some(true)),
                ("lint", ForgeCheckStatus::Failure, Some(false)),
                ("deploy", ForgeCheckStatus::Queued, Some(true)),
            ]
        );
        assert_eq!(checks[0].duration_ms, Some(2_000));
        assert_eq!(checks[2].expected, Some(true));
        // Without the rules, nothing is claimed about them.
        assert_eq!(map_checks(&runs, None)[0].required, None);
    }

    #[test]
    fn a_reviewer_counts_once_with_the_standing_verdict() {
        let entry = |id: u64, author: &str, review: &str, at: i64| json!({"id": id, "author": author, "review": review, "comment": "", "at": at});
        let timeline = [
            entry(1, "ada", "changes_requested", 1_000),
            entry(2, "ada", "approved", 2_000),
            entry(3, "ada", "commented", 3_000),
            entry(4, "grace", "approved", 4_000),
            json!({"event": "head_updated"}),
        ];
        let pr = json!({"reviewRequests": ["grace"]});
        let states = reviewers(&pr, &timeline)
            .into_iter()
            .map(|review| (review.author, review.state))
            .collect::<Vec<_>>();
        assert_eq!(
            states,
            [
                ("grace".to_owned(), ForgeReviewState::Pending),
                ("ada".to_owned(), ForgeReviewState::Approved),
            ]
        );
    }
}
