//! Gitea and Forgejo client (Gitea-compatible API v1).
//!
//! Forgejo is API-compatible with Gitea for everything the PR view needs; the
//! kind passed at construction only changes the label and the capability row.
//! Two differences are handled explicitly:
//!
//! - the API has no review threads, so each inline comment is a thread of its
//!   own, resolved when the server names who resolved it;
//! - there is no nested reply endpoint, so a reply is posted as a general
//!   comment and the capability matrix says `nested_replies: false`.
//!
//! Diffs are requested as a raw unified patch and parsed locally, which works
//! on every Gitea 1.18+ and Forgejo version without depending on a newer JSON
//! files endpoint.

use async_trait::async_trait;
use rein_protocol::{
    ForgeActionBlock, ForgeCapabilities, ForgeCheck, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff,
    ForgeFileStatus, ForgeIssue, ForgeIssueComment, ForgeIssueCommentPage, ForgeIssueFilter,
    ForgeIssuePage, ForgeIssueUpdate, ForgeKind, ForgeLabel, ForgeMergeMethod, ForgeMergeable,
    ForgeNewPr, ForgePrAction, ForgePrActions, ForgePrFilter, ForgePrNotice, ForgePrState,
    ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment,
    ForgeReviewState, ForgeReviewThread, ForgeReviewVerdict,
};

use serde_json::{Value, json};

use crate::actions::{PrFacts, approved_head, ready_title, refused, same_head};
use crate::common::{
    RequiredSyntax, aggregate_review, duration_ms, end_times, finish_checks, fork_name,
    gitea_check_status, if_readable, latest_verdicts, lenient_datetime, map_commit_gh_like,
    mark_required, optional_deadline, optional_read, optional_text, parse_datetime,
    parse_optional_datetime, text, validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{ForgeHttp, header_u64, next_link};
use crate::remote::{api_base_url, validate_base_url};
use crate::{Forge, ForgeViewer, PrPage};

mod pr_actions;
mod pr_review;

/// Status pages read per commit when the server states no total (50 rows
/// each). Without a total, more pages than this is an error.
const STATUS_PAGES_UNCOUNTED: u32 = 6;

/// The longest status history read when the server states its total
/// (`x-total-count`). The list is every post (pending, then the result, per
/// job and per attempt), so a large matrix with re-runs passes a few hundred
/// rows; a longer history is an error rather than a guess.
const STATUS_ROWS_MAX: u64 = 5_000;

/// The merge styles rein offers: the repository's switch, Gitea's name and
/// the method.
const MERGE_STYLES: [(&str, &str, ForgeMergeMethod); 5] = [
    ("allow_merge_commits", "merge", ForgeMergeMethod::Merge),
    ("allow_squash_merge", "squash", ForgeMergeMethod::Squash),
    ("allow_rebase", "rebase", ForgeMergeMethod::Rebase),
    (
        "allow_rebase_explicit",
        "rebase-merge",
        ForgeMergeMethod::RebaseMerge,
    ),
    (
        "allow_fast_forward_only_merge",
        "fast-forward-only",
        ForgeMergeMethod::FastForward,
    ),
];

/// Gitea/Forgejo REST v1 client.
pub struct GiteaClient {
    kind: ForgeKind,
    http: ForgeHttp,
    api: String,
    base_url: String,
    /// Parsed PR diffs, per head and base commit.
    diffs: crate::diff::DiffCache,
}

impl GiteaClient {
    /// Builds a client for one account.
    pub fn new(
        kind: ForgeKind,
        base_url: &str,
        token: &str,
        requests_per_minute: u32,
    ) -> Result<Self> {
        debug_assert!(matches!(kind, ForgeKind::Gitea | ForgeKind::Forgejo));
        let base_url = validate_base_url(base_url)?;
        let api = api_base_url(kind, &base_url);
        let auth = if token.trim().is_empty() {
            None
        } else {
            crate::http::auth_header("authorization", &format!("token {}", token.trim()))
        };
        let http = ForgeHttp::new(
            kind,
            &base_url,
            auth,
            "application/json",
            requests_per_minute,
        )?;
        Ok(Self {
            kind,
            http,
            api,
            base_url,
            diffs: crate::diff::DiffCache::new(),
        })
    }

    fn repo_url(&self, repo: &ForgeRepoRef) -> String {
        format!(
            "{}/repos/{}/{}",
            self.api,
            urlencode(&repo.owner),
            urlencode(&repo.repo)
        )
    }

    fn pr_url(&self, repo: &ForgeRepoRef, number: u32) -> String {
        format!("{}/pulls/{number}", self.repo_url(repo))
    }

    /// Every row of a paged list, up to `max_pages` pages.
    ///
    /// The server may serve fewer rows per page than `limit=50` asks for
    /// (`MAX_RESPONSE_ITEMS`), so whether another page exists comes from its
    /// `Link` and `x-total-count` headers, or else from page one's size,
    /// never from "fewer than 50". A page after the first that fails is an
    /// error: a list cut short must not look complete.
    async fn get_all(&self, url: &str, max_pages: usize) -> Result<Vec<Value>> {
        self.get_all_paged(url, max_pages)
            .await
            .map(|(values, _)| values)
    }

    /// [`Self::get_all`] and whether the server had more after the last
    /// page read: a capped page size reaches `max_pages` before the list
    /// ends, and the caller must say the list is cut rather than guess
    /// from a row count.
    async fn get_all_paged(&self, url: &str, max_pages: usize) -> Result<(Vec<Value>, bool)> {
        let mut values = Vec::new();
        let mut page_size = None;
        for page in 1..=max_pages {
            let separator = if url.contains('?') { '&' } else { '?' };
            let current = format!("{url}{separator}limit=50&page={page}");
            let response = self
                .http
                .request(reqwest::Method::GET, &current, None, false)
                .await?;
            let headers = response.headers.clone();
            let value = match self.http.json(response) {
                // On page one these say that there is no such list for this
                // token, later that the list was not read in full.
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) if page > 1 => {
                    return Err(ForgeError::Parse("missing later Gitea page".into()));
                }
                result => result?,
            };
            let array = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("Gitea returned no list".into()))?;
            let count = array.len();
            values.extend(array.iter().cloned());
            let size = *page_size.get_or_insert(count);
            if !page_has_more(&headers, page as u32, count, Some(size), 50) {
                return Ok((values, false));
            }
        }
        // The last page read said another one exists.
        Ok((values, true))
    }

    /// One page of a PR list and whether the server has another.
    async fn list_page(&self, url: &str, page: u32) -> Result<(Vec<Value>, bool)> {
        let response = self
            .http
            .request(reqwest::Method::GET, url, None, true)
            .await?;
        let headers = response.headers.clone();
        let value = self.http.json(response)?;
        let items = value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("Gitea returned no PR list".into()))?
            .clone();
        let has_more = page_has_more(&headers, page, items.len(), None, 50);
        Ok((items, has_more))
    }

    async fn fetch_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.http.get_json(&self.pr_url(repo, number)).await
    }

    /// Every status posted on a commit, newest pages included, or an error
    /// when any page fails.
    async fn status_history(&self, repo: &ForgeRepoRef, sha: &str) -> Result<Vec<Value>> {
        let incomplete = || ForgeError::Parse("incomplete Gitea status history".into());
        let mut values = Vec::new();
        let mut total = None;
        let mut max_pages = STATUS_PAGES_UNCOUNTED;
        let mut page = 1;
        while page <= max_pages {
            let url = format!(
                "{}/commits/{sha}/statuses?limit=50&page={page}",
                self.repo_url(repo)
            );
            let response = self
                .http
                .request(reqwest::Method::GET, &url, None, false)
                .await?;
            let headers = response.headers.clone();
            let value = self.http.json(response)?;
            let rows = value
                .as_array()
                .ok_or_else(|| ForgeError::Parse("the status list is not an array".into()))?;
            values.extend(rows.iter().cloned());
            if let Some(count) = header_u64(&headers, "x-total-count") {
                // A total that changes between pages is a moving list.
                if *total.get_or_insert(count) != count || values.len() as u64 > count {
                    return Err(incomplete());
                }
                if page == 1 {
                    if count > STATUS_ROWS_MAX {
                        return Err(ForgeError::Parse(format!(
                            "the Gitea status history has {count} rows, more than rein reads"
                        )));
                    }
                    // Gitea may clamp the requested limit, so the page size
                    // is what page one held.
                    let per_page = (rows.len() as u64).max(1);
                    max_pages =
                        u32::try_from(count.div_ceil(per_page).max(1)).map_err(|_| incomplete())?;
                }
            }
            // Count actual rows, and without a total keep going until the
            // first empty page.
            if next_link(&headers).is_none()
                && total.map_or(rows.is_empty(), |count| values.len() as u64 == count)
            {
                return Ok(values);
            }
            if rows.is_empty() {
                break;
            }
            page += 1;
        }
        Err(incomplete())
    }

    /// One rule source. Only a missing branch or rule (404) or a token
    /// without access to it (403) means "no rule"; any other failure aborts
    /// the check read so a required check cannot disappear for one poll.
    async fn rule_read(&self, url: &str) -> Result<Option<Value>> {
        match self.http.get_json(url).await {
            Ok(value) => Ok(Some(value)),
            Err(ForgeError::Forbidden { .. } | ForgeError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The status-check patterns the base branch requires, `None` when no
    /// rule enables status checks or the token cannot see the rule, or an
    /// error when a rule source failed or answered something malformed.
    /// Unknown is better than a guess in either direction, and a temporary
    /// failure is never "no rule".
    ///
    /// The branch itself carries the rule's contexts and is readable with
    /// read access; the protection rule needs repository admin, so it is only
    /// asked when the branch answer predates those fields.
    async fn required_contexts(
        &self,
        repo: &ForgeRepoRef,
        base_ref: &str,
    ) -> Result<Option<Vec<String>>> {
        let base = self.repo_url(repo);
        let branch = urlencode(base_ref);
        let from_branch = self
            .rule_read(&format!("{base}/branches/{branch}"))
            .await?
            .filter(|value| value.get("enable_status_check").is_some());
        let value = match from_branch {
            Some(value) => value,
            None => match self
                .rule_read(&format!("{base}/branch_protections/{branch}"))
                .await?
            {
                Some(value) => value,
                None => return Ok(None),
            },
        };
        let malformed = || ForgeError::Parse("invalid Gitea required status checks".into());
        if !value["enable_status_check"]
            .as_bool()
            .ok_or_else(malformed)?
        {
            return Ok(None);
        }
        let contexts = match &value["status_check_contexts"] {
            // A rule with no patterns; see docs/forges.md.
            Value::Null => return Ok(None),
            Value::Array(contexts) => contexts,
            _ => return Err(malformed()),
        };
        contexts
            .iter()
            .map(|context| context.as_str().map(str::to_owned).ok_or_else(malformed))
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
}

#[async_trait]
impl Forge for GiteaClient {
    fn kind(&self) -> ForgeKind {
        self.kind
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> ForgeCapabilities {
        crate::capabilities(self.kind)
    }

    async fn viewer(&self) -> Result<ForgeViewer> {
        let value = self.http.get_json(&format!("{}/user", self.api)).await?;
        let login = text(&value, "login");
        if login.is_empty() {
            return Err(ForgeError::Parse("Gitea returned no login".into()));
        }
        Ok(ForgeViewer {
            login,
            display_name: optional_text(&value, "full_name"),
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
        let viewer = match filter {
            ForgePrFilter::Mine | ForgePrFilter::ReviewRequested => Some(self.viewer().await?),
            _ => None,
        };
        let mut url = format!(
            "{}/pulls?state=open&limit=50&page={page}",
            self.repo_url(repo)
        );
        // Gitea has no head filter; `ByBranch` is applied after each page is
        // read, by branch name and, for a request from a fork, the head
        // repository's owner.
        if matches!(filter, ForgePrFilter::Open) {
            let (items, has_more) = self.list_page(&url, page).await?;
            let prs = items
                .iter()
                .filter_map(|item| map_pr_summary(repo, item))
                .collect::<Vec<_>>();
            return Ok(PrPage {
                has_more,
                prs,
                page,
            });
        }

        let mut matches = Vec::new();
        let mut current_page = page;
        let mut has_more = false;
        for _ in 0..4 {
            url = format!(
                "{}/pulls?state=open&limit=50&page={current_page}",
                self.repo_url(repo)
            );
            let (items, more) = self.list_page(&url, current_page).await?;
            has_more = more;
            for item in &items {
                let Some(pr) = map_pr_summary(repo, item) else {
                    continue;
                };
                let keep = match filter {
                    ForgePrFilter::Mine => viewer
                        .as_ref()
                        .is_some_and(|viewer| pr.author == viewer.login),
                    ForgePrFilter::ReviewRequested => viewer.as_ref().is_some_and(|viewer| {
                        item["requested_reviewers"]
                            .as_array()
                            .is_some_and(|reviewers| {
                                reviewers
                                    .iter()
                                    .any(|reviewer| text(reviewer, "login") == viewer.login)
                            })
                    }),
                    ForgePrFilter::ByBranch { branch, owner } => {
                        pr.head_branch == *branch
                            && owner
                                .as_deref()
                                .is_none_or(|owner| head_owner(item).eq_ignore_ascii_case(owner))
                    }
                    ForgePrFilter::Open => true,
                };
                if keep {
                    matches.push(pr);
                    if matches.len() >= 50 {
                        break;
                    }
                }
            }
            if matches.len() >= 50 || !has_more {
                break;
            }
            current_page += 1;
        }
        Ok(PrPage {
            prs: matches,
            page,
            has_more,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let value = self.fetch_pr(repo, number).await?;
        let mut pr = map_pr_detail(repo, &value)?;
        let url = format!("{}/reviews", self.pr_url(repo, number));
        let reviews = optional_read(optional_deadline(), self.get_all(&url, 3)).await;
        if let Some(Ok(reviews)) = reviews {
            pr.reviewers = latest_verdicts(reviews.iter().filter_map(map_review).collect());
            pr.summary.review = aggregate_review(&pr.reviewers);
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
        let pr = self.fetch_pr(repo, number).await?;
        let key = crate::diff::diff_cache_key(
            repo,
            number,
            &text(&pr["base"], "sha"),
            &text(&pr["head"], "sha"),
        );
        let page_of = |files: &[ForgeFileDiff]| {
            let (files, has_more) = crate::diff::paginate(files.to_vec(), page, per_page);
            ForgeDiffPage {
                repo: repo.clone(),
                number,
                files,
                page,
                per_page,
                has_more,
            }
        };
        match key.as_deref().and_then(|key| self.diffs.get(key)) {
            Some(crate::diff::CachedDiff::Parsed(files)) => return Ok(page_of(&files)),
            Some(crate::diff::CachedDiff::TooLarge) => {
                return self.files_fallback(repo, number, page, per_page).await;
            }
            None => {}
        }
        let url = format!("{}.diff", self.pr_url(repo, number));
        match self.http.get_text(&url).await {
            Ok((body, content_type)) => {
                if content_type
                    .as_deref()
                    .is_some_and(|value| value.contains("json"))
                {
                    return self.files_fallback(repo, number, page, per_page).await;
                }
                let parsed = std::sync::Arc::new(crate::diff::parse_unified_diff(&body));
                drop(body);
                if let Some(key) = key {
                    self.diffs.put(
                        key,
                        crate::diff::CachedDiff::Parsed(std::sync::Arc::clone(&parsed)),
                    );
                }
                Ok(page_of(&parsed))
            }
            // A patch past the body cap is listed file by file instead, and
            // later pages of the same commits skip the download.
            Err(ForgeError::TooLarge(_)) => {
                if let Some(key) = key {
                    self.diffs.put(key, crate::diff::CachedDiff::TooLarge);
                }
                self.files_fallback(repo, number, page, per_page).await
            }
            Err(ForgeError::NotFound(_)) | Err(ForgeError::Http { status: 404, .. }) => {
                self.files_fallback(repo, number, page, per_page).await
            }
            Err(error) => Err(error),
        }
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let (comments, comments_more) = self
            .get_all_paged(
                &format!("{}/issues/{number}/comments", self.repo_url(repo)),
                5,
            )
            .await?;
        let comments = comments.iter().filter_map(map_comment).collect::<Vec<_>>();
        // Read once: the reviews and their comment threads come from the
        // same list. A failed read is an error, not an empty list: the watch
        // would take every old comment for a new one after it.
        let review_values = if_readable(
            self.get_all(&format!("{}/reviews", self.pr_url(repo, number)), 3)
                .await,
        )?
        .unwrap_or_default();
        let reviews = review_values
            .iter()
            .filter_map(map_review)
            .collect::<Vec<_>>();

        let mut threads = Vec::new();
        for review in &review_values {
            let Some(review_id) = review["id"].as_u64() else {
                continue;
            };
            let url = format!("{}/reviews/{review_id}/comments", self.pr_url(repo, number));
            let values = if_readable(self.get_all(&url, 2).await)?.unwrap_or_default();
            threads.extend(values.iter().filter_map(map_review_comment));
        }
        if threads.is_empty() {
            let url = format!("{}/comments", self.pr_url(repo, number));
            let values = if_readable(self.get_all(&url, 3).await)?.unwrap_or_default();
            threads.extend(
                values
                    .iter()
                    .filter_map(map_review_comment)
                    .filter(|thread| !thread.path.is_empty()),
            );
        }
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            has_more: comments_more,
            comments,
            threads,
            reviews,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        let sha = pr["head"]["sha"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| ForgeError::Parse("the PR has no head SHA".into()))?;
        // The status list is the history of every post, so it is read in
        // full and folded to the newest row per context. A failed page fails
        // the read rather than passing on what the first page held.
        let history = self.status_history(repo, &sha).await?;
        let mut checks = latest_per_context(history)
            .iter()
            .map(map_status)
            .collect::<Vec<_>>();
        if checks.is_empty() {
            // An old server that lists nothing here still answers the
            // combined status, which is already one row per context.
            let combined = match self
                .http
                .get_json(&format!("{}/commits/{sha}/status", self.repo_url(repo)))
                .await
            {
                Ok(value) => value,
                Err(ForgeError::NotFound(_)) => Value::Null,
                Err(error) => return Err(error),
            };
            // Gitea sends `"statuses": null` for a commit with none; any
            // other non-list is half an answer, not an empty one.
            match &combined["statuses"] {
                Value::Array(statuses) => {
                    checks = latest_per_context(statuses.clone())
                        .iter()
                        .map(map_status)
                        .collect();
                }
                Value::Null => {}
                _ => {
                    return Err(ForgeError::Parse(
                        "the combined status has no status list".into(),
                    ));
                }
            }
        }
        let required = match pr["base"]["ref"].as_str() {
            Some(base_ref) => self.required_contexts(repo, base_ref).await?,
            None => None,
        };
        if let Some(required) = required {
            mark_required(&mut checks, &required, RequiredSyntax::Glob);
        }
        Ok(finish_checks(repo, number, sha, checks))
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let url = format!(
            "{}/commits?limit=50&verification=false&files=false",
            self.pr_url(repo, number)
        );
        let (values, more) = self.get_all_paged(&url, 10).await?;
        let mut commits: Vec<ForgeCommit> = values.iter().filter_map(map_commit_gh_like).collect();
        // Gitea answers newest first; the tab reads oldest first.
        commits.reverse();
        Ok(ForgeCommits {
            repo: repo.clone(),
            number,
            // The server's own continuation signal: a capped page size means
            // ten pages can end long before 500 rows.
            truncated: more,
            commits,
        })
    }

    async fn pr_actions(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePrActions> {
        validate_repo(repo)?;
        let repo_url = self.repo_url(repo);
        let reviews_url = format!("{}/reviews", self.pr_url(repo, number));
        let user_url = format!("{}/user", self.api);
        let (pr, repository, reviews, viewer) = futures::try_join!(
            self.fetch_pr(repo, number),
            self.http.get_json(&repo_url),
            async { if_readable(self.get_all(&reviews_url, 3).await) },
            async { Ok::<_, ForgeError>(self.http.get_json(&user_url).await.ok()) },
        )?;
        let branch = self
            .rule_read(&format!(
                "{repo_url}/branches/{}",
                urlencode(&text(&pr["base"], "ref"))
            ))
            .await?
            .unwrap_or(Value::Null);
        let login = viewer.and_then(|viewer| optional_text(&viewer, "login"));
        let own = login
            .as_deref()
            .is_some_and(|login| login.eq_ignore_ascii_case(&text(&pr["user"], "login")));
        let push = !repository["permissions"].is_object()
            || ["push", "admin"]
                .iter()
                .any(|role| repository["permissions"][role].as_bool() == Some(true));
        let archived = repository["archived"].as_bool() == Some(true);
        let unless =
            |allowed: bool| (archived || !allowed).then_some(ForgeActionBlock::NotPermitted);
        let mut merge_methods: Vec<_> = MERGE_STYLES
            .iter()
            // The newer switches are missing on a server without the style.
            .filter(|(key, ..)| repository[key].as_bool() == Some(true))
            .collect();
        let default = repository["default_merge_style"].as_str();
        merge_methods.sort_by_key(|(_, name, _)| Some(*name) != default);
        let review = unless(true).or(own.then_some(ForgeActionBlock::OwnPullRequest));
        let head_sha = optional_text(&pr["head"], "sha").unwrap_or_default();
        let reviews = reviews.unwrap_or_default();
        PrFacts {
            repo,
            number,
            state: map_pr_summary(repo, &pr)
                .ok_or_else(|| ForgeError::Parse("Gitea returned an incomplete PR".into()))?
                .state,
            draft: pr["draft"].as_bool().unwrap_or(false),
            head_repo: fork_name(repo, &pr["head"]["repo"]),
            merge_methods: merge_methods
                .into_iter()
                .map(|(.., method)| *method)
                .collect(),
            merge: unless(push && branch["user_can_merge"].as_bool() != Some(false)).or(
                // False for conflicts and while the server still checks.
                (pr["mergeable"].as_bool() == Some(false))
                    .then_some(ForgeActionBlock::NotMergeable),
            ),
            approve: review.or(approved_head(&reviews, login.as_deref(), &head_sha)
                .then_some(ForgeActionBlock::AlreadyApproved)),
            request_changes: review,
            manage: unless(own || push),
            resolve_threads: Some(ForgeActionBlock::Unsupported),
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
        let url = self.pr_url(repo, number);
        match action {
            ForgePrAction::Merge { method } => {
                let style = MERGE_STYLES
                    .iter()
                    .find(|(.., known)| known == method)
                    .map_or("merge", |(_, name, _)| *name);
                self.http
                    .post_json(
                        &format!("{url}/merge"),
                        &json!({"Do": style, "head_commit_id": head_sha}),
                    )
                    .await
                    .map_err(refused)?;
            }
            ForgePrAction::Review { verdict, body } => {
                let event = match verdict {
                    ForgeReviewVerdict::Approve => "APPROVED",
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
                let title = ready_title(&text(&pr, "title"), &["WIP:", "[WIP]"])?;
                self.http.patch_json(&url, &json!({"title": title})).await?;
            }
            ForgePrAction::ResolveThread { .. } => {
                return Err(ForgeError::Unsupported(format!(
                    "{}'s API cannot resolve review threads; resolve it on the forge",
                    self.kind.display_name()
                )));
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
        // Gitea and Forgejo expose no nested reply endpoint. Posting the body
        // as a general comment is the documented degraded behaviour; the
        // comment still appears in the conversation and can be handed on.
        let url = format!("{}/issues/{number}/comments", self.repo_url(repo));
        let value = self.http.post_json(&url, &json!({"body": body})).await?;
        Ok(ForgeReviewComment {
            comment_id: value["id"]
                .as_u64()
                .map(|id| id.to_string())
                .unwrap_or_else(|| comment_id.to_owned()),
            thread_id: thread_id.map(ToOwned::to_owned),
            author: text(&value["user"], "login"),
            body: text(&value, "body"),
            created_at: parse_datetime(&value["created_at"], "created_at")
                .unwrap_or_else(|_| chrono::Utc::now()),
            updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
                .ok()
                .flatten(),
            web_url: optional_text(&value, "html_url"),
            path: String::new(),
            line: None,
            side: ForgeDiffSide::Unknown,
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
        map_comment(&value).ok_or_else(|| ForgeError::Parse("Gitea returned no comment".into()))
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
        let url = format!("{}/pulls", self.repo_url(repo));
        // Gitea's `CreatePullRequestOption` has no draft field. A pull request
        // is a draft when its title starts with `WIP:` or `[WIP]`, so the flag
        // travels in the title exactly as it does for GitLab.
        let title = if request.draft {
            crate::common::draft_title(&request.title, "WIP: ", &["WIP:", "[WIP]"])
        } else {
            request.title.clone()
        };
        let head = crate::common::fork_head(repo, &request.head, request.head_repo.as_ref())?;
        let value = self
            .http
            .post_json_within(
                &url,
                &json!({
                    "title": title,
                    "body": request.body,
                    "head": head,
                    "base": request.base,
                }),
                budget,
            )
            .await?;
        map_pr_detail(repo, &value)
    }

    async fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        filter: ForgeIssueFilter,
        page: u32,
        query: Option<&str>,
    ) -> Result<ForgeIssuePage> {
        crate::issues::gitea::list(&self.http, &self.api, repo, filter, page, query).await
    }

    async fn get_issue(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeIssue> {
        crate::issues::gitea::get(&self.http, &self.api, repo, number).await
    }

    async fn list_issue_comments(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        cursor: Option<&str>,
    ) -> Result<ForgeIssueCommentPage> {
        crate::issues::gitea::comments(&self.http, &self.api, repo, number, cursor).await
    }

    async fn comment_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeIssueComment> {
        crate::issues::gitea::comment(&self.http, &self.api, repo, number, body).await
    }

    async fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        issue: &rein_protocol::NewIssue,
    ) -> Result<ForgeIssue> {
        crate::issues::gitea::create(&self.http, &self.api, repo, issue).await
    }

    async fn update_issue(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        update: &ForgeIssueUpdate,
    ) -> Result<ForgeIssue> {
        crate::issues::gitea::update(&self.http, &self.api, repo, number, update).await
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
}

impl GiteaClient {
    async fn files_fallback(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: u32,
    ) -> Result<ForgeDiffPage> {
        // The server pages the list; it may hand back fewer rows than asked
        // for (`MAX_RESPONSE_ITEMS`), so its headers say whether more exist.
        let url = format!(
            "{}/files?limit={per_page}&page={page}",
            self.pr_url(repo, number)
        );
        let response = self
            .http
            .request(reqwest::Method::GET, &url, None, false)
            .await?;
        let headers = response.headers.clone();
        let value = self.http.json(response)?;
        let items = value
            .as_array()
            .ok_or_else(|| ForgeError::Parse("Gitea returned no diff files".into()))?;
        let files = items.iter().map(map_file).collect::<Vec<_>>();
        let has_more = page_has_more(&headers, page, files.len(), None, per_page as usize);
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files,
            page,
            per_page,
            has_more,
        })
    }
}

/// Whether a Gitea list has a page after `page`.
///
/// The `Link` header is the server's own answer, and a `Link` without
/// `rel="next"` is the last page. Without one, `x-total-count` is compared
/// with the rows read so far: `page_size` is the server's real page size when
/// known (page one's row count); otherwise this page's count stands in for
/// it, which can ask for one empty page but never stops early. Without either
/// header (a server older than both), only a page as full as `requested` may
/// have more.
fn page_has_more(
    headers: &reqwest::header::HeaderMap,
    page: u32,
    returned: usize,
    page_size: Option<usize>,
    requested: usize,
) -> bool {
    if next_link(headers).is_some() {
        return true;
    }
    if headers.contains_key(reqwest::header::LINK) {
        return false;
    }
    if returned == 0 {
        return false;
    }
    if let Some(total) = header_u64(headers, "x-total-count") {
        let seen = match page_size {
            Some(size) => u64::from(page - 1) * size as u64 + returned as u64,
            None => u64::from(page) * returned as u64,
        };
        return seen < total;
    }
    returned >= requested
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
}

/// The owner of the repository a pull request's head branch lives in:
/// `head.repo.owner.login`, else the owner part of `head.repo.full_name`.
/// Empty when the head repository is gone (a deleted fork).
fn head_owner(value: &Value) -> String {
    let repo = &value["head"]["repo"];
    let login = text(&repo["owner"], "login");
    if !login.is_empty() {
        return login;
    }
    text(repo, "full_name")
        .split_once('/')
        .map(|(owner, _)| owner.to_owned())
        .unwrap_or_default()
}

pub(crate) fn map_pr_summary(repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
    let number = value["number"].as_u64()? as u32;
    let updated_at = parse_datetime(&value["updated_at"], "updated_at").ok()?;
    let draft = value["draft"].as_bool().unwrap_or(false);
    let state = if value["merged_at"].as_str().is_some()
        || value["merged"].as_bool().unwrap_or(false)
        || value["state"].as_str() == Some("merged")
    {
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
        author: text(&value["user"], "login"),
        head_branch: text(&value["head"], "ref"),
        base_branch: text(&value["base"], "ref"),
        head_sha: optional_text(&value["head"], "sha"),
        updated_at,
        merged_at,
        closed_at,
        web_url: optional_text(value, "html_url").unwrap_or_default(),
        checks: ForgeChecksState::Unknown,
        review: ForgeReviewState::Pending,
        draft,
    })
}

fn map_pr_detail(repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
    let summary = map_pr_summary(repo, value)
        .ok_or_else(|| ForgeError::Parse("Gitea returned an incomplete PR".into()))?;
    let labels = value["labels"]
        .as_array()
        .map(|labels| {
            labels
                .iter()
                .map(|label| ForgeLabel {
                    name: text(label, "name"),
                    color: optional_text(label, "color")
                        .map(|color| color.trim_start_matches('#').to_owned()),
                })
                .collect()
        })
        .unwrap_or_default();
    let mergeable = match value["mergeable"].as_bool() {
        Some(true) => ForgeMergeable::Mergeable,
        // Also false for a draft and while the server still checks, so it
        // does not say there are conflicts.
        Some(false) | None => ForgeMergeable::Unknown,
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
        commits: 0,
        created_at: parse_datetime(&value["created_at"], "created_at")
            .unwrap_or_else(|_| chrono::Utc::now()),
        reviewers: Vec::new(),
        merge_commit_sha: optional_text(value, "merge_commit_sha"),
    })
}

fn map_file(value: &Value) -> ForgeFileDiff {
    let status = match value["status"].as_str().unwrap_or_default() {
        "added" => ForgeFileStatus::Added,
        "removed" | "deleted" => ForgeFileStatus::Deleted,
        "renamed" => ForgeFileStatus::Renamed,
        "changed" => ForgeFileStatus::Changed,
        _ => ForgeFileStatus::Modified,
    };
    let patch = optional_text(value, "patch");
    let additions = value["additions"].as_u64().unwrap_or(0) as u32;
    let deletions = value["deletions"].as_u64().unwrap_or(0) as u32;
    ForgeFileDiff {
        path: optional_text(value, "filename")
            .or_else(|| optional_text(value, "new_path"))
            .unwrap_or_default(),
        previous_path: optional_text(value, "previous_filename")
            .or_else(|| optional_text(value, "old_path")),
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

fn map_review(value: &Value) -> Option<ForgeReview> {
    let state = match value["state"].as_str().unwrap_or_default() {
        // A dismissed review keeps the state it was submitted with.
        _ if value["dismissed"].as_bool() == Some(true) => ForgeReviewState::Dismissed,
        "APPROVED" => ForgeReviewState::Approved,
        "REQUEST_CHANGES" => ForgeReviewState::ChangesRequested,
        "COMMENT" => ForgeReviewState::Commented,
        "DISMISSED" => ForgeReviewState::Dismissed,
        "PENDING" => return None,
        _ => ForgeReviewState::Pending,
    };
    Some(ForgeReview {
        author: text(&value["user"], "login"),
        state,
        submitted_at: parse_optional_datetime(value.get("submitted_at"), "submitted_at")
            .ok()
            .flatten(),
        body: optional_text(value, "body").filter(|body| !body.is_empty()),
    })
}

/// One inline comment as its own thread. A review can comment on many files,
/// and the API does not say which comments answer each other.
fn map_review_comment(value: &Value) -> Option<ForgeReviewThread> {
    let comment_id = value["id"].as_u64()?.to_string();
    let path = text(value, "path");
    // `position` is the line in the new file and `original_position` the line
    // in the old one; the side the comment is not on reads 0.
    let line_at = |key: &str| {
        value[key]
            .as_u64()
            .and_then(|line| u32::try_from(line).ok())
            .filter(|line| *line > 0)
    };
    let (line, side) = match (line_at("position"), line_at("original_position")) {
        (Some(line), _) => (Some(line), ForgeDiffSide::Right),
        (None, Some(line)) => (Some(line), ForgeDiffSide::Left),
        (None, None) => (None, ForgeDiffSide::Unknown),
    };
    let comment = ForgeReviewComment {
        comment_id: comment_id.clone(),
        thread_id: Some(comment_id.clone()),
        author: text(&value["user"], "login"),
        body: text(value, "body"),
        created_at: parse_datetime(&value["created_at"], "created_at").ok()?,
        updated_at: parse_optional_datetime(value.get("updated_at"), "updated_at")
            .ok()
            .flatten(),
        web_url: optional_text(value, "html_url"),
        path: path.clone(),
        line,
        side,
        in_reply_to: None,
    };
    Some(ForgeReviewThread {
        thread_id: comment_id,
        path,
        line,
        side,
        resolved: value["resolver"].is_object(),
        outdated: false,
        comments: vec![comment],
    })
}

/// Keeps the newest row of each status context.
///
/// Gitea's status list is a history: Actions posts `pending` and then
/// `success` for one context, and a re-run posts again. Counting every row
/// would leave a passed context pending (or a re-run that passed failing)
/// forever. The newest is the latest `updated_at`, then the highest id.
fn latest_per_context(rows: Vec<Value>) -> Vec<Value> {
    let rank = |row: &Value| {
        (
            lenient_datetime(row, "updated_at").or_else(|| lenient_datetime(row, "created_at")),
            row["id"].as_u64().unwrap_or(0),
        )
    };
    let mut latest: Vec<Value> = Vec::new();
    for row in rows {
        let context = text(&row, "context");
        match latest
            .iter_mut()
            .find(|kept| text(kept, "context") == context)
        {
            Some(kept) => {
                if rank(&row) > rank(kept) {
                    *kept = row;
                }
            }
            None => latest.push(row),
        }
    }
    latest
}

fn map_status(value: &Value) -> ForgeCheck {
    let created_at = parse_optional_datetime(value.get("created_at"), "created_at")
        .ok()
        .flatten();
    let updated_at = parse_optional_datetime(value.get("updated_at"), "updated_at")
        .ok()
        .flatten();
    ForgeCheck {
        name: text(value, "context"),
        status: gitea_check_status(value["status"].as_str().unwrap_or_default()),
        details_url: optional_text(value, "target_url"),
        required: None,
        expected: None,
        description: optional_text(value, "description"),
        duration_ms: duration_ms(created_at.as_ref(), updated_at.as_ref()),
        started_at: created_at,
        completed_at: updated_at,
    }
}
