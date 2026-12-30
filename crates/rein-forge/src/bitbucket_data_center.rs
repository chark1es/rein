//! Bitbucket Data Center client (`/rest/api/latest` on a company's own host).
//!
//! It shares a name with Bitbucket Cloud and nothing else: projects instead of
//! workspaces, `start`/`nextPageStart` paging, times in milliseconds, comments
//! read from a pull request's activities, and an HTTP access token sent as a
//! bearer token. An account therefore belongs to one or the other.
//!
//! The server may be mounted below a path (`https://example.com/bitbucket`),
//! which stays in the account's base URL. The REST API has no "who am I"
//! route; the server names the token's account in the `X-AUSERNAME` header.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::{
    ForgeCapabilities, ForgeCheck, ForgeCheckStatus, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff,
    ForgeFileStatus, ForgeKind, ForgeMergeable, ForgeNewPr, ForgePrFilter, ForgePrState,
    ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment,
    ForgeReviewState, ForgeReviewThread,
};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::common::{
    aggregate_review, bitbucket_check_status, end_times, finish_checks, optional_text,
    split_message, text, validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, encode_path_segment};
use crate::paging::{PageCursors, PageSource, PageStyle, all_pages, with_query};
use crate::remote::{api_base_url, percent_decode, validate_base_url_for};
use crate::{Forge, ForgeViewer, PrPage};

const KIND: ForgeKind = ForgeKind::BitbucketDataCenter;
/// Pull requests per list page.
const LIST_ROWS: &str = "50";
/// Rows per page of everything read in full.
const PAGE_ROWS: &str = "100";
/// The first release with draft pull requests.
const DRAFTS_SINCE: (u32, u32) = (8, 18);

const PAGES: PageStyle = PageStyle {
    forge: "Bitbucket Data Center",
    parameter: "start",
    next: |value| {
        if value["isLastPage"].as_bool() == Some(true) {
            return None;
        }
        value["nextPageStart"]
            .as_u64()
            .map(|start| start.to_string())
    },
};

/// Bitbucket Data Center REST client.
pub struct BitbucketDataCenterClient {
    http: ForgeHttp,
    api: String,
    base_url: String,
    viewer: OnceCell<String>,
    cursors: PageCursors,
    diffs: crate::diff::DiffCache,
}

#[async_trait]
impl PageSource for BitbucketDataCenterClient {
    async fn read_page(&self, url: &str) -> Result<Value> {
        self.http.get_json(url).await.map_err(explain)
    }
}

impl BitbucketDataCenterClient {
    /// Builds a client for one server and HTTP access token.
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
            // Every route answers JSON except the raw patch, which is text.
            "application/json, text/plain;q=0.5",
            requests_per_minute,
        )?;
        Ok(Self {
            http,
            api: api_base_url(KIND, &base_url),
            base_url,
            viewer: OnceCell::new(),
            cursors: PageCursors::default(),
            diffs: crate::diff::DiffCache::new(),
        })
    }

    fn repo_url(&self, repo: &ForgeRepoRef) -> String {
        format!(
            "{}/projects/{}/repos/{}",
            self.api,
            encode_path_segment(&repo.owner),
            encode_path_segment(&repo.repo)
        )
    }

    fn pr_url(&self, repo: &ForgeRepoRef, number: u32) -> String {
        format!("{}/pull-requests/{number}", self.repo_url(repo))
    }

    async fn fetch_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.read_page(&self.pr_url(repo, number)).await
    }

    /// The name of the account the token belongs to.
    ///
    /// `application-properties` also answers signed-out readers, so a reply
    /// without the header is a token the server did not accept.
    async fn account_name(&self) -> Result<String> {
        self.viewer
            .get_or_try_init(|| async {
                let url = format!("{}/application-properties", self.api);
                let response = self.http.request(Method::GET, &url, None, false).await?;
                if !response.status.is_success() {
                    return Err(explain(self.http.status_error(&response)));
                }
                response
                    .headers
                    .get("x-ausername")
                    .and_then(|value| value.to_str().ok())
                    .and_then(percent_decode)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| ForgeError::Unauthorized {
                        forge: KIND,
                        message: "the server did not say which account the HTTP access token \
                                  belongs to; check the token and the server URL"
                            .into(),
                    })
            })
            .await
            .cloned()
    }

    /// Whether the server is too old for draft pull requests, which it would
    /// open as ready for review.
    async fn refuse_draft_on_old_server(&self) -> Result<()> {
        let value = self
            .read_page(&format!("{}/application-properties", self.api))
            .await?;
        let version = text(&value, "version");
        let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
        match (parts.next().flatten(), parts.next().flatten()) {
            (Some(major), Some(minor)) if (major, minor) >= DRAFTS_SINCE => Ok(()),
            _ => Err(ForgeError::Unsupported(format!(
                "Bitbucket Data Center has draft pull requests since {}.{}; this server runs \
                 {version}, so open it ready for review",
                DRAFTS_SINCE.0, DRAFTS_SINCE.1
            ))),
        }
    }

    /// `(files, added, deleted)`, or `None` on a server without the summary.
    async fn diff_stats(&self, repo: &ForgeRepoRef, number: u32) -> Option<(u32, u32, u32)> {
        // The trailing slash asks for the whole pull request, not one path.
        let url = format!("{}/diff-stats-summary/", self.pr_url(repo, number));
        let value = self.read_page(&url).await.ok()?;
        let count = |key: &str| value[key].as_u64().map(|count| count as u32);
        Some((
            count("filesChanged")?,
            count("totalInsertions")?,
            count("totalDeletions")?,
        ))
    }

    async fn mergeable(&self, repo: &ForgeRepoRef, number: u32) -> ForgeMergeable {
        let url = format!("{}/merge", self.pr_url(repo, number));
        let Ok(value) = self.read_page(&url).await else {
            return ForgeMergeable::Unknown;
        };
        match value["conflicted"].as_bool() {
            Some(true) => ForgeMergeable::Conflicting,
            Some(false) if value["outcome"].as_str() != Some("UNKNOWN") => {
                ForgeMergeable::Mergeable
            }
            _ => ForgeMergeable::Unknown,
        }
    }

    async fn commit_rows(&self, repo: &ForgeRepoRef, number: u32) -> Result<(Vec<Value>, bool)> {
        let url = with_query(
            &format!("{}/commits", self.pr_url(repo, number)),
            &[("limit", PAGE_ROWS)],
        );
        all_pages(self, &PAGES, "values", &url, 5).await
    }

    /// One page of changed files without their lines, for a patch too large
    /// to read.
    async fn changes_page(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: u32,
    ) -> Result<ForgeDiffPage> {
        let limit = per_page.to_string();
        let url = with_query(
            &format!("{}/changes", self.pr_url(repo, number)),
            &[("limit", limit.as_str())],
        );
        let list = self
            .cursors
            .page(self, &PAGES, "values", &url, page)
            .await?;
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files: list.items.iter().filter_map(map_change).collect(),
            page,
            per_page,
            has_more: list.has_more,
        })
    }

    async fn post_comment(&self, repo: &ForgeRepoRef, number: u32, body: Value) -> Result<Value> {
        let url = format!("{}/comments", self.pr_url(repo, number));
        self.http.post_json(&url, &body).await.map_err(explain)
    }
}

#[async_trait]
impl Forge for BitbucketDataCenterClient {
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
        let login = self.account_name().await?;
        // The header holds only the login; the name is a courtesy.
        let users = with_query(
            &format!("{}/users", self.api),
            &[("filter", login.as_str()), ("limit", PAGE_ROWS)],
        );
        let display_name = self.read_page(&users).await.ok().and_then(|value| {
            value["values"]
                .as_array()?
                .iter()
                .find(|user| user["name"].as_str() == Some(login.as_str()))
                .and_then(|user| optional_text(user, "displayName"))
        });
        Ok(ForgeViewer {
            login,
            display_name,
            scopes: Vec::new(),
        })
    }

    /// Only a repository's clone links name the SSH host, which can differ
    /// from the web host.
    async fn ssh_host(&self) -> Result<Option<String>> {
        let url = with_query(&format!("{}/repos", self.api), &[("limit", "1")]);
        let value = self.read_page(&url).await?;
        Ok(value["values"][0]["links"]["clone"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|link| link["name"].as_str() == Some("ssh"))
            .and_then(|link| link["href"].as_str())
            .and_then(crate::remote::parse_remote)
            .map(|remote| remote.host))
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
            ("state", "OPEN".into()),
            ("order", "NEWEST".into()),
            ("limit", LIST_ROWS.into()),
        ];
        match filter {
            ForgePrFilter::Open => {}
            ForgePrFilter::Mine => {
                query.push(("role.1", "AUTHOR".into()));
                query.push(("username.1", self.account_name().await?));
            }
            ForgePrFilter::ReviewRequested => {
                query.push(("role.1", "REVIEWER".into()));
                query.push(("username.1", self.account_name().await?));
            }
            ForgePrFilter::ByBranch { branch, owner } => {
                crate::common::refuse_fork_head(repo, None, owner.as_deref())?;
                query.push(("direction", "OUTGOING".into()));
                query.push(("at", branch_ref(branch)));
            }
        }
        let query = query
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>();
        let url = with_query(&format!("{}/pull-requests", self.repo_url(repo)), &query);
        let list = self
            .cursors
            .page(self, &PAGES, "values", &url, page)
            .await?;
        let prs = list
            .items
            .iter()
            // Outgoing requests can target another repository.
            .filter(|item| {
                !matches!(filter, ForgePrFilter::ByBranch { .. })
                    || is_repo(repo, &item["toRef"]["repository"])
            })
            .filter_map(|item| map_pr_summary(repo, item))
            .collect();
        Ok(PrPage {
            prs,
            page,
            has_more: list.has_more,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let value = self.fetch_pr(repo, number).await?;
        let mut pr = map_pr_detail(repo, &value)?;
        let open = matches!(pr.summary.state, ForgePrState::Open | ForgePrState::Draft);
        let (stats, commits, mergeable) = tokio::join!(
            self.diff_stats(repo, number),
            self.commit_rows(repo, number),
            async {
                if open {
                    self.mergeable(repo, number).await
                } else {
                    ForgeMergeable::Unknown
                }
            }
        );
        if let Some((files, additions, deletions)) = stats {
            pr.changed_files = files;
            pr.changed_files_known = true;
            pr.additions = additions;
            pr.deletions = deletions;
            pr.line_counts_known = true;
        }
        pr.commits = commits.map_or(0, |(rows, _)| rows.len() as u32);
        pr.mergeable = mergeable;
        Ok(pr)
    }

    async fn get_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: u32,
    ) -> Result<ForgeDiffPage> {
        use crate::diff::CachedDiff;

        validate_repo(repo)?;
        let per_page = per_page.clamp(1, 100);
        let page = page.max(1);
        let pr = self.fetch_pr(repo, number).await?;
        let key = crate::diff::diff_cache_key(
            repo,
            number,
            &text(&pr["toRef"], "latestCommit"),
            &text(&pr["fromRef"], "latestCommit"),
        );
        let cached = key.as_deref().and_then(|key| self.diffs.get(key));
        let parsed = match cached {
            Some(CachedDiff::Parsed(files)) => files,
            Some(CachedDiff::TooLarge) => {
                return self.changes_page(repo, number, page, per_page).await;
            }
            None => {
                let url = with_query(
                    &format!("{}.diff", self.pr_url(repo, number)),
                    &[("contextLines", "3")],
                );
                let patch = match self.http.get_text(&url).await {
                    Ok((patch, _)) => patch,
                    Err(ForgeError::TooLarge(_)) => {
                        if let Some(key) = key {
                            self.diffs.put(key, CachedDiff::TooLarge);
                        }
                        return self.changes_page(repo, number, page, per_page).await;
                    }
                    Err(error) => return Err(explain(error)),
                };
                let files = std::sync::Arc::new(crate::diff::parse_unified_diff(
                    &with_git_prefixes(&patch),
                ));
                if let Some(key) = key {
                    self.diffs
                        .put(key, CachedDiff::Parsed(std::sync::Arc::clone(&files)));
                }
                files
            }
        };
        let (files, has_more) = crate::diff::paginate(parsed.to_vec(), page, per_page);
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
        let url = with_query(
            &format!("{}/activities", self.pr_url(repo, number)),
            &[("limit", PAGE_ROWS)],
        );
        let (activities, has_more) = all_pages(self, &PAGES, "values", &url, 10).await?;
        let page_url = repo.pr_web_url(number);
        let (comments, threads) = conversation(&activities, &page_url);
        let pr = self.fetch_pr(repo, number).await?;
        let mut reviews = map_reviewers(&pr);
        for review in &mut reviews {
            review.submitted_at = verdict_time(&activities, review);
        }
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
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        let sha = optional_text(&pr["fromRef"], "latestCommit")
            .ok_or_else(|| ForgeError::Parse("the pull request has no source commit".into()))?;
        let url = with_query(
            &format!(
                "{}/rest/build-status/latest/commits/{}",
                self.base_url,
                encode_path_segment(&sha)
            ),
            &[("limit", PAGE_ROWS)],
        );
        let (builds, truncated) = all_pages(self, &PAGES, "values", &url, 5).await?;
        if truncated {
            return Err(ForgeError::Parse("incomplete Bitbucket build list".into()));
        }
        Ok(finish_checks(
            repo,
            number,
            sha,
            builds.iter().map(map_build).collect(),
        ))
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let (rows, truncated) = self.commit_rows(repo, number).await?;
        let web_url = repo.web_url();
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            // Bitbucket lists the newest first.
            commits: rows
                .iter()
                .rev()
                .filter_map(|commit| map_commit(&web_url, commit))
                .collect(),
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
        let parent = comment_id.parse::<u64>().map_err(|_| {
            ForgeError::InvalidRequest(format!("invalid comment id {comment_id:?}"))
        })?;
        let value = self
            .post_comment(
                repo,
                number,
                json!({"text": body, "parent": {"id": parent}}),
            )
            .await?;
        let comment = map_comment(&value, &repo.pr_web_url(number))
            .ok_or_else(|| ForgeError::Parse("Bitbucket returned no comment".into()))?;
        let (path, line, side) = anchor_of(&value["anchor"]);
        Ok(review_comment(
            comment,
            thread_id,
            Some(comment_id.to_owned()),
            &path,
            line,
            side,
        ))
    }

    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment> {
        validate_repo(repo)?;
        let value = self
            .post_comment(repo, number, json!({"text": body}))
            .await?;
        map_comment(&value, &repo.pr_web_url(number))
            .ok_or_else(|| ForgeError::Parse("Bitbucket returned no comment".into()))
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
        let side = |branch: &str| {
            json!({
                "id": branch_ref(branch),
                "repository": {"slug": repo.repo, "project": {"key": repo.owner}},
            })
        };
        let mut body = json!({
            "title": request.title,
            "description": request.body,
            "fromRef": side(&request.head),
            "toRef": side(&request.base),
        });
        if request.draft {
            tokio::time::timeout(budget, self.refuse_draft_on_old_server())
                .await
                .map_err(|_| ForgeError::Network("the server did not answer in time".into()))??;
            body["draft"] = json!(true);
        }
        let value = self
            .http
            .post_json_within(
                &format!("{}/pull-requests", self.repo_url(repo)),
                &body,
                budget.saturating_sub(started.elapsed()),
            )
            .await
            .map_err(explain)?;
        map_pr_detail(repo, &value)
    }
}

fn branch_ref(branch: &str) -> String {
    if branch.starts_with("refs/") {
        branch.to_owned()
    } else {
        format!("refs/heads/{branch}")
    }
}

fn is_repo(repo: &ForgeRepoRef, value: &Value) -> bool {
    text(&value["project"], "key").eq_ignore_ascii_case(&repo.owner)
        && text(value, "slug").eq_ignore_ascii_case(&repo.repo)
}

/// Rewrites a refusal in the words Bitbucket wrote for people.
///
/// The body is `{"errors": [{message, exceptionName, vetoes}]}`, which reaches
/// here as the list's JSON. A `401` can also mean the token is fine and its
/// account lacks a permission; only the exception's name tells them apart.
fn explain(error: ForgeError) -> ForgeError {
    let raw = match &error {
        ForgeError::Unauthorized { message, .. }
        | ForgeError::Forbidden { message, .. }
        | ForgeError::NotFound(message)
        | ForgeError::Conflict(message)
        | ForgeError::InvalidRequest(message)
        | ForgeError::Http { message, .. } => message,
        _ => return error,
    };
    let Ok(Value::Array(errors)) = serde_json::from_str::<Value>(raw) else {
        return error;
    };
    let mut messages: Vec<String> = Vec::new();
    for entry in &errors {
        // A refused merge or request names every check that refused it.
        let mut reasons = entry["vetoes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|veto| {
                optional_text(veto, "detailedMessage")
                    .or_else(|| optional_text(veto, "summaryMessage"))
            })
            .collect::<Vec<_>>();
        if reasons.is_empty() {
            reasons.extend(optional_text(entry, "message"));
        }
        for reason in reasons {
            if !messages.contains(&reason) {
                messages.push(reason);
            }
        }
    }
    let message = if messages.is_empty() {
        "Bitbucket refused the request".to_owned()
    } else {
        messages.join(" ")
    };
    let lacks_permission = errors
        .iter()
        .any(|entry| text(entry, "exceptionName").ends_with(".AuthorisationException"));
    match error {
        ForgeError::Unauthorized { forge, .. } if lacks_permission => {
            ForgeError::Forbidden { forge, message }
        }
        ForgeError::Unauthorized { forge, .. } => ForgeError::Unauthorized { forge, message },
        ForgeError::Forbidden { forge, .. } => ForgeError::Forbidden { forge, message },
        ForgeError::NotFound(_) => ForgeError::NotFound(message),
        ForgeError::Conflict(_) => ForgeError::Conflict(message),
        ForgeError::InvalidRequest(_) => ForgeError::InvalidRequest(message),
        ForgeError::Http { status, .. } => ForgeError::Http { status, message },
        other => other,
    }
}

fn millis(value: &Value, key: &str) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(value[key].as_i64()?).single()
}

fn user_name(user: &Value) -> String {
    optional_text(user, "name")
        .or_else(|| optional_text(user, "displayName"))
        .unwrap_or_default()
}

fn pr_state(value: &Value) -> ForgePrState {
    match value["state"].as_str().unwrap_or_default() {
        "MERGED" => ForgePrState::Merged,
        "DECLINED" => ForgePrState::Closed,
        _ if value["draft"].as_bool() == Some(true) => ForgePrState::Draft,
        _ => ForgePrState::Open,
    }
}

fn map_reviewers(pr: &Value) -> Vec<ForgeReview> {
    pr["reviewers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reviewer| ForgeReview {
            author: user_name(&reviewer["user"]),
            state: match reviewer["status"].as_str() {
                Some("APPROVED") => ForgeReviewState::Approved,
                Some("NEEDS_WORK") => ForgeReviewState::ChangesRequested,
                _ => ForgeReviewState::Pending,
            },
            submitted_at: None,
            body: None,
        })
        .collect()
}

/// When a reviewer gave the verdict they hold now. Activities come newest
/// first.
fn verdict_time(activities: &[Value], review: &ForgeReview) -> Option<DateTime<Utc>> {
    let action = match review.state {
        ForgeReviewState::Approved => "APPROVED",
        ForgeReviewState::ChangesRequested => "REVIEWED",
        _ => return None,
    };
    activities
        .iter()
        .find(|activity| {
            activity["action"].as_str() == Some(action)
                && user_name(&activity["user"]) == review.author
        })
        .and_then(|activity| millis(activity, "createdDate"))
}

fn map_pr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["id"].as_u64()? as u32;
    let updated_at = millis(value, "updatedDate")?;
    let state = pr_state(value);
    let ended_at = millis(value, "closedDate");
    let merged_at = ended_at.filter(|_| state == ForgePrState::Merged);
    let (merged_at, closed_at) = end_times(state, merged_at, ended_at, updated_at);
    Some(ForgePrSummary {
        reviews_incomplete: None,
        repo: repo.clone(),
        number,
        title: text(value, "title"),
        state,
        author: user_name(&value["author"]["user"]),
        head_branch: text(&value["fromRef"], "displayId"),
        base_branch: text(&value["toRef"], "displayId"),
        head_sha: optional_text(&value["fromRef"], "latestCommit"),
        updated_at,
        merged_at,
        closed_at,
        web_url: optional_text(&value["links"]["self"][0], "href")
            .unwrap_or_else(|| repo.pr_web_url(number)),
        checks: ForgeChecksState::Unknown,
        review: aggregate_review(&map_reviewers(value)),
        draft: value["draft"].as_bool() == Some(true),
    })
}

fn map_pr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_pr_summary(repo, value)
        .ok_or_else(|| ForgeError::Parse("Bitbucket returned an incomplete pull request".into()))?;
    let created_at = millis(value, "createdDate").unwrap_or(summary.updated_at);
    Ok(ForgePullRequest {
        body: text(value, "description"),
        // Pull requests have no labels on Data Center.
        labels: Vec::new(),
        mergeable: ForgeMergeable::Unknown,
        base_sha: optional_text(&value["toRef"], "latestCommit"),
        additions: 0,
        deletions: 0,
        changed_files: 0,
        changed_files_known: false,
        line_counts_known: false,
        commits: 0,
        created_at,
        reviewers: map_reviewers(value),
        merge_commit_sha: optional_text(&value["properties"]["mergeCommit"], "id"),
        summary,
    })
}

fn map_comment(value: &Value, page_url: &str) -> Option<ForgeComment> {
    let id = value["id"].as_u64()?;
    let created_at = millis(value, "createdDate")?;
    Some(ForgeComment {
        comment_id: id.to_string(),
        author: user_name(&value["author"]),
        body: text(value, "text"),
        created_at,
        updated_at: millis(value, "updatedDate").filter(|updated| *updated > created_at),
        web_url: Some(format!("{page_url}/overview?commentId={id}")),
    })
}

fn anchor_of(anchor: &Value) -> (String, Option<u32>, ForgeDiffSide) {
    let line = anchor["line"]
        .as_u64()
        .filter(|line| *line > 0)
        .map(|line| line as u32);
    let side = match (line, anchor["fileType"].as_str()) {
        (Some(_), Some("FROM")) => ForgeDiffSide::Left,
        (Some(_), _) => ForgeDiffSide::Right,
        // A comment on the whole file sits on neither side.
        (None, _) => ForgeDiffSide::Unknown,
    };
    (text(anchor, "path"), line, side)
}

fn review_comment(
    comment: ForgeComment,
    thread_id: Option<&str>,
    in_reply_to: Option<String>,
    path: &str,
    line: Option<u32>,
    side: ForgeDiffSide,
) -> ForgeReviewComment {
    ForgeReviewComment {
        comment_id: comment.comment_id,
        thread_id: thread_id.map(ToOwned::to_owned),
        author: comment.author,
        body: comment.body,
        created_at: comment.created_at,
        updated_at: comment.updated_at,
        web_url: comment.web_url,
        path: path.to_owned(),
        line,
        side,
        in_reply_to,
    }
}

/// A comment and everything below it, with the id each one answers.
fn flatten<'a>(
    root: &'a Value,
    parent: Option<String>,
    out: &mut Vec<(&'a Value, Option<String>)>,
) {
    let id = root["id"].as_u64().map(|id| id.to_string());
    out.push((root, parent));
    for reply in root["comments"].as_array().into_iter().flatten() {
        flatten(reply, id.clone(), out);
    }
}

/// Splits the activities into general comments and inline threads.
///
/// A comment is listed once for every time it was edited or answered, always
/// in its current form, so only the first sight of each counts. A task is a
/// comment that blocks the merge, and is resolved by its own state.
fn conversation(
    activities: &[Value],
    page_url: &str,
) -> (Vec<ForgeComment>, Vec<ForgeReviewThread>) {
    let mut comments = Vec::new();
    let mut threads = Vec::new();
    let mut seen = HashSet::new();
    let mut deleted = HashSet::new();
    for activity in activities {
        let root = &activity["comment"];
        let Some(id) = root["id"].as_u64() else {
            continue;
        };
        if activity["commentAction"].as_str() == Some("DELETED") {
            deleted.insert(id);
        }
        if deleted.contains(&id) || !seen.insert(id) {
            continue;
        }
        let mut entries = Vec::new();
        flatten(root, None, &mut entries);
        let mut entries = entries
            .into_iter()
            .filter_map(|(value, parent)| Some((map_comment(value, page_url)?, parent)))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(comment, _)| comment.created_at);
        // Older servers put the anchor only on the activity.
        let anchor = if root["anchor"].is_object() {
            &root["anchor"]
        } else {
            &activity["commentAnchor"]
        };
        if !anchor.is_object() {
            comments.extend(entries.into_iter().map(|(comment, _)| comment));
            continue;
        }
        let (path, line, side) = anchor_of(anchor);
        let thread_id = id.to_string();
        threads.push(ForgeReviewThread {
            resolved: if root["severity"].as_str() == Some("BLOCKER") {
                root["state"].as_str() == Some("RESOLVED")
            } else {
                root["threadResolved"].as_bool() == Some(true)
            },
            outdated: anchor["orphaned"].as_bool() == Some(true),
            comments: entries
                .into_iter()
                .map(|(comment, parent)| {
                    review_comment(comment, Some(&thread_id), parent, &path, line, side)
                })
                .collect(),
            thread_id,
            path,
            line,
            side,
        });
    }
    comments.sort_by_key(|comment: &ForgeComment| comment.created_at);
    threads.sort_by_key(|thread: &ForgeReviewThread| {
        thread.comments.first().map(|comment| comment.created_at)
    });
    (comments, threads)
}

fn map_build(value: &Value) -> ForgeCheck {
    let state = text(value, "state");
    ForgeCheck {
        name: optional_text(value, "name")
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| text(value, "key")),
        status: if state == "CANCELLED" {
            ForgeCheckStatus::Cancelled
        } else {
            bitbucket_check_status(&state)
        },
        details_url: optional_text(value, "url"),
        description: optional_text(value, "description"),
        // `dateAdded` is when the state was reported: neither end of the run.
        started_at: None,
        completed_at: None,
        duration_ms: None,
        required: None,
        expected: None,
    }
}

fn map_commit(repo_web_url: &str, value: &Value) -> Option<ForgeCommit> {
    let sha = optional_text(value, "id")?;
    let (title, body) = split_message(&text(value, "message"));
    let author = &value["author"];
    Some(ForgeCommit {
        title,
        body,
        author: optional_text(author, "displayName").unwrap_or_else(|| text(author, "name")),
        // The author is an account, with a slug, only when its email is known.
        author_login: optional_text(author, "slug").and_then(|_| optional_text(author, "name")),
        authored_at: millis(value, "authorTimestamp"),
        web_url: Some(format!("{repo_web_url}/commits/{sha}")),
        sha,
    })
}

fn map_change(value: &Value) -> Option<ForgeFileDiff> {
    let path_of = |value: &Value| {
        Some(
            value["components"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("/"),
        )
        .filter(|path| !path.is_empty())
    };
    let path = path_of(&value["path"])?;
    let status = match value["type"].as_str().unwrap_or_default() {
        "ADD" => ForgeFileStatus::Added,
        "DELETE" => ForgeFileStatus::Deleted,
        "MOVE" => ForgeFileStatus::Renamed,
        "COPY" => ForgeFileStatus::Copied,
        "MODIFY" => ForgeFileStatus::Modified,
        _ => ForgeFileStatus::Unknown,
    };
    Some(ForgeFileDiff {
        previous_path: path_of(&value["srcPath"]).filter(|previous| *previous != path),
        path,
        status,
        additions: 0,
        deletions: 0,
        patch: None,
        binary: false,
        truncated: false,
    })
}

/// The old and new line counts of a hunk header.
fn hunk_lines(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.strip_prefix("@@ ")?.split(' ');
    let count = |range: Option<&str>, sign: char| {
        let range = range?.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((_, count)) => count.parse().ok(),
            None => Some(1),
        }
    };
    Some((count(parts.next(), '-')?, count(parts.next(), '+')?))
}

/// Writes Git's `a/` and `b/` where Bitbucket writes `src://` and `dst://`.
///
/// Only headers change: a removed line `-- src://x` looks like one, so the
/// lines of each hunk are counted off.
fn with_git_prefixes(patch: &str) -> String {
    let named = |line: &str, index: usize| line[..index].ends_with([' ', '"']);
    let mut out = String::with_capacity(patch.len());
    let (mut old, mut new) = (0u32, 0u32);
    for line in patch.split_inclusive('\n') {
        if old > 0 || new > 0 {
            if !line.starts_with(['+', '\\']) {
                old = old.saturating_sub(1);
            }
            if !line.starts_with(['-', '\\']) {
                new = new.saturating_sub(1);
            }
            out.push_str(line);
            continue;
        }
        if let Some(lines) = hunk_lines(line) {
            (old, new) = lines;
            out.push_str(line);
            continue;
        }
        let is_header = ["diff --git ", "--- ", "+++ ", "Binary files "]
            .iter()
            .any(|header| line.starts_with(header));
        if !is_header {
            out.push_str(line);
            continue;
        }
        let mut line = line.to_owned();
        let destination = line
            .rmatch_indices("dst://")
            .map(|(index, _)| index)
            .find(|index| named(&line, *index));
        if let Some(index) = destination {
            line.replace_range(index..index + "dst://".len(), "b/");
        }
        let source = line
            .match_indices("src://")
            .map(|(index, _)| index)
            .find(|index| named(&line, *index));
        if let Some(index) = source {
            line.replace_range(index..index + "src://".len(), "a/");
        }
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_headers_get_git_prefixes_and_lines_stay() {
        let patch = "diff --git src://web/a b.ts dst://web/a b.ts\n\
                     --- src://web/a b.ts\n\
                     +++ dst://web/a b.ts\n\
                     @@ -1,2 +1,2 @@\n \
                     keep\n\
                     --- src://not-a-header\n\
                     +++ dst://not-a-header\n\
                     diff --git src://two dst://two\n";
        assert_eq!(
            with_git_prefixes(patch),
            "diff --git a/web/a b.ts b/web/a b.ts\n\
             --- a/web/a b.ts\n\
             +++ b/web/a b.ts\n\
             @@ -1,2 +1,2 @@\n \
             keep\n\
             --- src://not-a-header\n\
             +++ dst://not-a-header\n\
             diff --git a/two b/two\n"
        );
    }

    #[test]
    fn a_refused_permission_is_not_a_rejected_token() {
        let refused = |exception: &str| {
            explain(ForgeError::Unauthorized {
                forge: KIND,
                message: json!([{
                    "message": "You are not permitted to access this resource",
                    "exceptionName": exception,
                }])
                .to_string(),
            })
        };
        assert!(matches!(
            refused("com.atlassian.bitbucket.AuthorisationException"),
            ForgeError::Forbidden { message, .. } if message.starts_with("You are not permitted")
        ));
        assert!(matches!(
            refused("com.atlassian.bitbucket.auth.IncorrectPasswordAuthenticationException"),
            ForgeError::Unauthorized { .. }
        ));
        // A proxy's plain text stays as it is.
        assert!(matches!(
            explain(ForgeError::NotFound("nothing here".into())),
            ForgeError::NotFound(message) if message == "nothing here"
        ));
    }

    #[test]
    fn activities_become_threads_and_comments_once_each() {
        let user = json!({"name": "ada", "displayName": "Ada"});
        let comment = |id: u64, at: i64, extra: Value| {
            let mut value = json!({
                "id": id, "text": format!("c{id}"), "author": user,
                "createdDate": at, "updatedDate": at,
            });
            for (key, field) in extra.as_object().unwrap() {
                value[key] = field.clone();
            }
            value
        };
        let inline = comment(
            1,
            1_000,
            json!({
                "threadResolved": true,
                "anchor": {"path": "a.rs", "line": 4, "fileType": "FROM", "orphaned": true},
                "comments": [comment(2, 2_000, json!({}))],
            }),
        );
        let activities = vec![
            json!({"action": "COMMENTED", "commentAction": "REPLIED", "comment": inline}),
            json!({"action": "COMMENTED", "commentAction": "ADDED", "comment": inline}),
            json!({"action": "COMMENTED", "commentAction": "DELETED", "comment": comment(3, 3_000, json!({}))}),
            json!({"action": "COMMENTED", "commentAction": "ADDED", "comment": comment(3, 3_000, json!({}))}),
            json!({"action": "COMMENTED", "commentAction": "ADDED", "comment": comment(4, 4_000, json!({}))}),
            json!({
                "action": "COMMENTED", "commentAction": "ADDED",
                "comment": comment(5, 5_000, json!({"severity": "BLOCKER", "state": "OPEN", "threadResolved": true})),
                "commentAnchor": {"path": "b.rs"},
            }),
            json!({"action": "APPROVED", "user": user, "createdDate": 6_000}),
        ];
        let (comments, threads) = conversation(&activities, "https://git.example/pr/7");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].comment_id, "4");
        assert_eq!(
            comments[0].web_url.as_deref(),
            Some("https://git.example/pr/7/overview?commentId=4")
        );
        assert_eq!(threads.len(), 2);
        assert!(threads[0].resolved && threads[0].outdated);
        assert_eq!(threads[0].side, ForgeDiffSide::Left);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(threads[0].comments[1].in_reply_to.as_deref(), Some("1"));
        // An open task is unresolved whatever its thread says, and a comment
        // on a whole file has no line.
        assert!(!threads[1].resolved);
        assert_eq!(
            (threads[1].line, threads[1].side),
            (None, ForgeDiffSide::Unknown)
        );
    }
}
