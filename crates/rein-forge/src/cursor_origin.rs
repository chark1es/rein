//! Cursor Origin client (`origin.cursor.com`), driven through its own CLI.
//!
//! Every other forge takes a bearer token rein can keep. Origin does not: a
//! browser login is bound to a key that stays with the CLI, each request
//! carries a fresh proof signed with it, and a copied token is refused. Origin
//! documents `origin api` for requests made as a signed-in user, so this
//! client runs that command and rein stores no Origin credential at all.
//!
//! `origin api` prints the response body on stdout. A refusal prints the body
//! on stderr followed by `Error: origin api: HTTP <status> …`, and exits with
//! `1`. The login belongs to the computer rather than to rein, so the client
//! checks that it is still the account the person connected before it acts.

use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rein_protocol::{
    ForgeCapabilities, ForgeCheck, ForgeCheckStatus, ForgeChecks, ForgeChecksState, ForgeComment,
    ForgeCommentPage, ForgeCommit, ForgeCommits, ForgeDiffPage, ForgeDiffSide, ForgeFileDiff,
    ForgeFileStatus, ForgeKind, ForgeLabel, ForgeMergeable, ForgeNewPr, ForgePrFilter,
    ForgePrState, ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReview, ForgeReviewComment,
    ForgeReviewState, ForgeReviewThread,
};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Semaphore;

use crate::common::{
    aggregate_review, duration_ms, end_times, finish_checks, github_check_status, lenient_datetime,
    map_commit_gh_like, optional_text, text, validate_repo,
};
use crate::error::{ForgeError, Result};
use crate::http::{MAX_BODY_BYTES, after_sending, encode_path_segment, redact};
use crate::paging::{PageCursors, PageSource, PageStyle, all_pages, with_query};
use crate::{Forge, ForgeViewer, PrPage};

const KIND: ForgeKind = ForgeKind::CursorOrigin;
/// Origin's pages on the web, which is what an account and a repository name.
pub const CURSOR_ORIGIN_BASE_URL: &str = "https://cursor.com/codebase";
/// Commands run at once: each is a process.
const CONCURRENT_COMMANDS: usize = 4;
/// How long a read can reuse the last successful identity check.
const IDENTITY_TTL: Duration = Duration::from_secs(5 * 60);
/// Most of a refusal that is read.
const MAX_ERROR_BYTES: usize = 64 * 1024;

const PAGES: PageStyle = PageStyle {
    forge: "Cursor Origin",
    parameter: "pageToken",
    next: |value| optional_text(value, "nextPageToken").filter(|next| !next.is_empty()),
};

/// Cursor Origin client.
pub struct CursorOriginClient {
    program: String,
    /// The email of the login this account was connected with. `None` only
    /// while the account is being added.
    account: Option<String>,
    identity: Mutex<Option<(String, Instant)>>,
    commands: Semaphore,
    cursors: PageCursors,
}

/// What one command printed.
struct Printed {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[async_trait]
impl PageSource for CursorOriginClient {
    async fn read_page(&self, url: &str) -> Result<Value> {
        self.api("GET", url, None).await
    }
}

impl CursorOriginClient {
    /// Builds a client that acts as `account`, the email of an `origin` login.
    pub fn new(account: Option<&str>) -> Self {
        Self::with_program("origin", account)
    }

    /// [`Self::new`] with another executable, for tests.
    pub fn with_program(program: &str, account: Option<&str>) -> Self {
        Self {
            program: program.to_owned(),
            account: account
                .map(str::trim)
                .filter(|account| !account.is_empty())
                .map(ToOwned::to_owned),
            identity: Mutex::new(None),
            commands: Semaphore::new(CONCURRENT_COMMANDS),
            cursors: PageCursors::default(),
        }
    }

    // Reserve a slot for both the account check and the request so a write
    // never waits in the process queue after confirming the current login.
    async fn slot(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.commands
            .acquire()
            .await
            .map_err(|_| ForgeError::Local("the Cursor Origin client was closed".into()))
    }

    /// Runs the CLI in a reserved slot without a terminal.
    async fn run(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Printed> {
        let mut child = tokio::process::Command::new(&self.program)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("NO_COLOR", "1")
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ForgeError::NotConfigured(
                        "the Origin CLI (`origin`) is not installed on this computer; install it \
                         from cursor.com/docs/origin/cli and run `origin auth login`"
                            .into(),
                    )
                } else {
                    ForgeError::Local(format!("run origin: {error}"))
                }
            })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let write = async {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                // A command that already refused may close its input early;
                // its exit says why.
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            }
        };
        let work = async {
            let ((), stdout, stderr) = tokio::join!(
                write,
                read_up_to(stdout, MAX_BODY_BYTES),
                read_up_to(stderr, MAX_ERROR_BYTES)
            );
            let status = child
                .wait()
                .await
                .map_err(|error| ForgeError::Local(format!("run origin: {error}")))?;
            Ok::<_, ForgeError>((status, stdout?, stderr?))
        };
        let (status, stdout, stderr) =
            tokio::time::timeout(crate::http::DEFAULT_REQUEST_TIMEOUT, work)
                .await
                .map_err(|_| {
                    ForgeError::Network("the Origin CLI did not answer in time".into())
                })??;
        if stdout.len() > MAX_BODY_BYTES {
            return Err(ForgeError::TooLarge(format!(
                "the Cursor Origin response is larger than the {} MiB rein reads",
                MAX_BODY_BYTES / (1024 * 1024)
            )));
        }
        Ok(Printed {
            success: status.success(),
            stdout,
            stderr,
        })
    }

    async fn signed_in(&self) -> Result<String> {
        let _slot = self.slot().await?;
        self.identity_for_read().await
    }

    async fn identity_for_read(&self) -> Result<String> {
        let held = self
            .identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some((email, read_at)) = held
            && read_at.elapsed() < IDENTITY_TTL
        {
            return Ok(email);
        }
        self.current_login().await
    }

    /// Always consult the CLI before a write. If that check fails, discard
    /// the old identity even for subsequent reads.
    async fn current_login(&self) -> Result<String> {
        *self.identity.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let printed = self
            .run(
                &[
                    "auth",
                    "status",
                    "--json",
                    "authenticated,tokenValid,account",
                ],
                None,
            )
            .await?;
        // Signed out, the command exits with 1 and still prints its JSON.
        let status: Value = serde_json::from_slice(&printed.stdout).unwrap_or(Value::Null);
        if !printed.success
            || status["authenticated"].as_bool() != Some(true)
            || status
                .get("tokenValid")
                .is_some_and(|valid| valid.as_bool() != Some(true))
        {
            return Err(signed_out());
        }
        let email = optional_text(&status["account"], "email")
            .map(|email| email.trim().to_owned())
            .filter(|email| !email.is_empty())
            .ok_or_else(|| ForgeError::Unauthorized {
                forge: KIND,
                message: "the Origin CLI did not say which account it is signed in as; check `origin auth status`".into(),
            })?;
        *self.identity.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((email.clone(), Instant::now()));
        Ok(email)
    }

    /// A client awaiting account setup may read but cannot write.
    async fn check_account(&self, method: &str) -> Result<()> {
        let Some(account) = &self.account else {
            return if method == "GET" {
                Ok(())
            } else {
                Err(ForgeError::NotConfigured(
                    "connect the Origin CLI before making changes".into(),
                ))
            };
        };
        let now = if method == "GET" {
            self.identity_for_read().await?
        } else {
            self.current_login().await?
        };
        if now.eq_ignore_ascii_case(account) {
            return Ok(());
        }
        Err(ForgeError::Unauthorized {
            forge: KIND,
            message: format!(
                "the Origin CLI is now signed in as {now}, not {account}: run `origin auth \
                 login` as {account}, or remove this account and connect {now}"
            ),
        })
    }

    /// Sends one request. `path` starts after `/v1/origin`.
    async fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut args = vec!["api", path, "--method", method];
        let input = match body {
            Some(body) => {
                args.extend(["--header", "Content-Type: application/json", "--input", "-"]);
                Some(serde_json::to_vec(body).map_err(|error| {
                    ForgeError::InvalidRequest(format!("could not encode the request: {error}"))
                })?)
            }
            None => None,
        };
        let _slot = self.slot().await?;
        self.check_account(method).await?;
        // A write the CLI did not confirm may have gone through.
        let unconfirmed = |error| after_sending(method != "GET", error);
        let printed = self.run(&args, input).await.map_err(unconfirmed)?;
        if !printed.success {
            let error = refusal(&String::from_utf8_lossy(&printed.stderr));
            if matches!(error, ForgeError::Unauthorized { .. }) {
                // The next request asks again who is signed in.
                *self.identity.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
            return Err(unconfirmed(error));
        }
        if printed.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&printed.stdout).map_err(|error| {
            unconfirmed(ForgeError::Parse(format!(
                "the Origin CLI printed a non-JSON body: {error}"
            )))
        })
    }

    async fn fetch_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.api("GET", &pr_path(repo, number), None).await
    }

    async fn rows(&self, path: &str, key: &str, max_pages: usize) -> Result<(Vec<Value>, bool)> {
        let path = with_query(path, &[("pageSize", "100")]);
        all_pages(self, &PAGES, key, &path, max_pages).await
    }

    /// Whether the change conflicts with its base. Other blockers, such as a
    /// missing approval, are not conflicts.
    async fn mergeable(&self, repo: &ForgeRepoRef, number: u32) -> ForgeMergeable {
        let path = format!("{}/mergeability", pr_path(repo, number));
        let Ok(value) = self.api("GET", &path, None).await else {
            return ForgeMergeable::Unknown;
        };
        if value["verdict"].as_str() == Some("mergeable") {
            return ForgeMergeable::Mergeable;
        }
        let blockers = value["blockers"].as_array().map(Vec::as_slice);
        let kinds = blockers
            .unwrap_or_default()
            .iter()
            .map(|blocker| blocker["kind"].as_str())
            .collect::<Vec<_>>();
        if kinds.contains(&Some("merge_conflict")) {
            ForgeMergeable::Conflicting
        } else if kinds.is_empty()
            || kinds
                .iter()
                .any(|kind| matches!(kind, None | Some("conflict_check_pending")))
        {
            // A blocker newer than this client comes without a kind.
            ForgeMergeable::Unknown
        } else {
            ForgeMergeable::Mergeable
        }
    }

    /// The name an actor goes by.
    ///
    /// The connected account is known only by its email, so its own words keep
    /// that name whatever handle its profile shows: a watch must recognise
    /// them. Everyone else goes by handle, then name, then email.
    fn actor(&self, actor: &Value) -> String {
        let user = &actor["user"];
        let email = optional_text(user, "email").filter(|email| !email.is_empty());
        if let (Some(email), Some(account)) = (&email, &self.account)
            && email.eq_ignore_ascii_case(account)
        {
            return account.clone();
        }
        optional_text(user, "handle")
            .or_else(|| optional_text(user, "displayName"))
            .or(email)
            .or_else(|| optional_text(&actor["app"], "displayName"))
            .or_else(|| optional_text(&actor["serviceAccount"], "displayName"))
            .or_else(|| optional_text(&actor["serviceAccount"], "id"))
            .unwrap_or_default()
    }

    fn map_pr_summary(&self, repo: &ForgeRepoRef, value: &Value) -> Option<ForgePrSummary> {
        let number = integer(&value["number"])? as u32;
        let updated_at = lenient_datetime(value, "updatedAt")
            .or_else(|| lenient_datetime(value, "createdAt"))?;
        let state = pr_state(value);
        let (merged_at, closed_at) = end_times(
            state,
            lenient_datetime(value, "mergedAt"),
            lenient_datetime(value, "closedAt"),
            updated_at,
        );
        Some(ForgePrSummary {
            reviews_incomplete: None,
            repo: repo.clone(),
            number,
            title: text(value, "title"),
            state,
            author: self.actor(&value["author"]),
            head_branch: branch_name(&value["head"]),
            base_branch: branch_name(&value["base"]),
            head_sha: optional_text(&value["head"], "sha").filter(|sha| !sha.is_empty()),
            updated_at,
            merged_at,
            closed_at,
            web_url: optional_text(value, "webUrl")
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| repo.pr_web_url(number)),
            checks: ForgeChecksState::Unknown,
            review: ForgeReviewState::Pending,
            draft: value["draft"].as_bool() == Some(true),
        })
    }

    fn map_pr_detail(&self, repo: &ForgeRepoRef, value: &Value) -> Result<ForgePullRequest> {
        let summary = self.map_pr_summary(repo, value).ok_or_else(|| {
            ForgeError::Parse("Cursor Origin returned an incomplete pull request".into())
        })?;
        let count = |key: &str| integer(&value[key]).map(|count| count as u32);
        let lines = count("additions").zip(count("deletions"));
        let files = count("changedFiles");
        Ok(ForgePullRequest {
            body: text(value, "body"),
            labels: value["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| {
                    Some(ForgeLabel {
                        name: optional_text(label, "name")?,
                        color: optional_text(label, "color"),
                    })
                })
                .collect(),
            mergeable: ForgeMergeable::Unknown,
            base_sha: optional_text(&value["base"], "sha").filter(|sha| !sha.is_empty()),
            additions: lines.map_or(0, |(additions, _)| additions),
            deletions: lines.map_or(0, |(_, deletions)| deletions),
            line_counts_known: lines.is_some(),
            changed_files: files.unwrap_or(0),
            changed_files_known: files.is_some(),
            commits: 0,
            created_at: lenient_datetime(value, "createdAt").unwrap_or(summary.updated_at),
            reviewers: Vec::new(),
            merge_commit_sha: optional_text(value, "mergeCommitSha").filter(|sha| !sha.is_empty()),
            summary,
        })
    }

    fn map_review(&self, value: &Value) -> ForgeReview {
        ForgeReview {
            author: self.actor(&value["author"]),
            state: if value["dismissal"].is_object() {
                ForgeReviewState::Dismissed
            } else {
                match value["verdict"].as_str() {
                    Some("approve") => ForgeReviewState::Approved,
                    Some("request_changes") => ForgeReviewState::ChangesRequested,
                    _ => ForgeReviewState::Commented,
                }
            },
            submitted_at: lenient_datetime(value, "submittedAt"),
            body: optional_text(value, "body").filter(|body| !body.trim().is_empty()),
        }
    }

    fn map_comment(&self, value: &Value, page_url: &str) -> Option<ForgeComment> {
        let created_at = lenient_datetime(value, "createdAt")?;
        Some(ForgeComment {
            comment_id: optional_text(value, "id")?,
            author: self.actor(&value["author"]),
            body: text(value, "body"),
            created_at,
            updated_at: lenient_datetime(value, "updatedAt").filter(|at| *at > created_at),
            // Origin documents no address for a single comment.
            web_url: Some(page_url.to_owned()),
        })
    }

    /// Splits the flat comment list by thread. A thread without a path is the
    /// general discussion.
    fn conversation(
        &self,
        values: &[Value],
        head_sha: &str,
        page_url: &str,
    ) -> (Vec<ForgeComment>, Vec<ForgeReviewThread>) {
        let mut comments = Vec::new();
        let mut threads: Vec<ForgeReviewThread> = Vec::new();
        for value in values {
            let Some(comment) = self.map_comment(value, page_url) else {
                continue;
            };
            let anchor = &value["thread"];
            let (Some(thread_id), Some(path)) = (
                optional_text(anchor, "id"),
                optional_text(anchor, "path").filter(|path| !path.is_empty()),
            ) else {
                comments.push(comment);
                continue;
            };
            let index = threads
                .iter()
                .position(|thread| thread.thread_id == thread_id)
                .unwrap_or_else(|| {
                    let version = text(&anchor["version"], "headSha");
                    threads.push(ForgeReviewThread {
                        thread_id,
                        path,
                        line: thread_line(anchor),
                        side: thread_side(anchor),
                        resolved: anchor["resolvedAt"]
                            .as_str()
                            .is_some_and(|resolved| !resolved.is_empty()),
                        // Origin keeps an anchor on the version it was left
                        // on, so its line belongs to older code after a push.
                        outdated: !version.is_empty()
                            && !head_sha.is_empty()
                            && version != head_sha,
                        comments: Vec::new(),
                    });
                    threads.len() - 1
                });
            let thread = &mut threads[index];
            let root = thread.comments.first().map(|root| root.comment_id.clone());
            let entry = review_comment(comment, thread, root);
            thread.comments.push(entry);
        }
        (comments, threads)
    }
}

#[async_trait]
impl Forge for CursorOriginClient {
    fn kind(&self) -> ForgeKind {
        KIND
    }

    fn base_url(&self) -> &str {
        CURSOR_ORIGIN_BASE_URL
    }

    fn capabilities(&self) -> ForgeCapabilities {
        crate::capabilities(KIND)
    }

    async fn viewer(&self) -> Result<ForgeViewer> {
        Ok(ForgeViewer {
            login: self.signed_in().await?,
            display_name: None,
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
        let list = format!("{}/pulls", repo_path(repo));
        let common = [("state", "open"), ("sortBy", "updated"), ("pageSize", "50")];
        let path = match filter {
            ForgePrFilter::Open => with_query(&list, &common),
            ForgePrFilter::Mine => {
                let me = self.signed_in().await?;
                with_query(&with_query(&list, &common), &[("author", me.as_str())])
            }
            ForgePrFilter::ByBranch { branch, owner } => {
                crate::common::refuse_fork_head(repo, None, owner.as_deref())?;
                with_query(&with_query(&list, &common), &[("head", branch.as_str())])
            }
            // Only the search knows who was asked for a review. Origin calls
            // it a preview, and refuses accounts it is not on for.
            ForgePrFilter::ReviewRequested => {
                let repository = repo.full_name();
                with_query(
                    "/search/pulls",
                    &[
                        ("q", "is:open review-requested:@me"),
                        ("repo", repository.as_str()),
                        ("sort", "updated"),
                        ("pageSize", "50"),
                    ],
                )
            }
        };
        let list = self
            .cursors
            .page(self, &PAGES, "pullRequests", &path, page)
            .await?;
        Ok(PrPage {
            prs: list
                .items
                .iter()
                .filter_map(|item| self.map_pr_summary(repo, item))
                .collect(),
            page,
            has_more: list.has_more,
        })
    }

    async fn get_pr(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let value = self.fetch_pr(repo, number).await?;
        let mut pr = self.map_pr_detail(repo, &value)?;
        let open = matches!(pr.summary.state, ForgePrState::Open | ForgePrState::Draft);
        let base = pr_path(repo, number);
        let (reviews, commits) = (format!("{base}/reviews"), format!("{base}/commits"));
        let (reviews, commits, mergeable) = tokio::join!(
            self.rows(&reviews, "reviews", 3),
            self.rows(&commits, "commits", 5),
            async {
                if open {
                    self.mergeable(repo, number).await
                } else {
                    ForgeMergeable::Unknown
                }
            }
        );
        if let Ok((reviews, _)) = reviews {
            pr.reviewers = latest_reviews(reviews.iter().map(|review| self.map_review(review)));
        }
        pr.summary.review = aggregate_review(&pr.reviewers);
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
        validate_repo(repo)?;
        let per_page = per_page.clamp(1, 100);
        let page = page.max(1);
        let size = per_page.to_string();
        let path = with_query(
            &format!("{}/files", pr_path(repo, number)),
            &[("pageSize", size.as_str())],
        );
        let list = self
            .cursors
            .page(self, &PAGES, "files", &path, page)
            .await?;
        Ok(ForgeDiffPage {
            repo: repo.clone(),
            number,
            files: list.items.iter().filter_map(map_file).collect(),
            page,
            per_page,
            has_more: list.has_more,
        })
    }

    async fn list_comments(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommentPage> {
        validate_repo(repo)?;
        let base = pr_path(repo, number);
        let (comments, reviews) = (format!("{base}/comments"), format!("{base}/reviews"));
        let (pr, comments, reviews) = tokio::join!(
            self.fetch_pr(repo, number),
            self.rows(&comments, "comments", 10),
            self.rows(&reviews, "reviews", 5)
        );
        let head_sha = text(&pr?["head"], "sha");
        let ((comments, more_comments), (reviews, more_reviews)) = (comments?, reviews?);
        let (comments, threads) = self.conversation(&comments, &head_sha, &repo.pr_web_url(number));
        Ok(ForgeCommentPage {
            repo: repo.clone(),
            number,
            comments,
            threads,
            reviews: reviews
                .iter()
                .map(|review| self.map_review(review))
                .collect(),
            has_more: more_comments || more_reviews,
        })
    }

    async fn list_checks(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeChecks> {
        validate_repo(repo)?;
        let pr = self.fetch_pr(repo, number).await?;
        let sha = optional_text(&pr["head"], "sha")
            .filter(|sha| !sha.is_empty())
            .ok_or_else(|| ForgeError::Parse("the pull request has no head commit".into()))?;
        let path = format!(
            "{}/commits/{}/check-runs",
            repo_path(repo),
            encode_path_segment(&sha)
        );
        let (runs, truncated) = self.rows(&path, "checkRuns", 5).await?;
        if truncated {
            return Err(ForgeError::Parse(
                "incomplete Cursor Origin check list".into(),
            ));
        }
        Ok(finish_checks(
            repo,
            number,
            sha,
            runs.iter().map(map_run).collect(),
        ))
    }

    async fn list_commits(&self, repo: &ForgeRepoRef, number: u32) -> Result<ForgeCommits> {
        validate_repo(repo)?;
        let path = format!("{}/commits", pr_path(repo, number));
        let (rows, truncated) = self.rows(&path, "commits", 5).await?;
        let mut commits = rows.iter().filter_map(map_commit).collect::<Vec<_>>();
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
        let thread_id = thread_id.ok_or_else(|| {
            ForgeError::InvalidRequest("a reply on Cursor Origin needs its thread".into())
        })?;
        let path = format!("{}/comments", pr_path(repo, number));
        let value = self
            .api(
                "POST",
                &path,
                Some(&json!({"body": body, "threadId": thread_id})),
            )
            .await?;
        let comment = self
            .map_comment(&value, &repo.pr_web_url(number))
            .ok_or_else(|| ForgeError::Parse("Cursor Origin returned no comment".into()))?;
        let anchor = &value["thread"];
        let thread = ForgeReviewThread {
            thread_id: thread_id.to_owned(),
            path: text(anchor, "path"),
            line: thread_line(anchor),
            side: thread_side(anchor),
            resolved: false,
            outdated: false,
            comments: Vec::new(),
        };
        Ok(review_comment(
            comment,
            &thread,
            Some(comment_id.to_owned()),
        ))
    }

    async fn create_comment(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment> {
        validate_repo(repo)?;
        let path = format!("{}/comments", pr_path(repo, number));
        let value = self
            .api("POST", &path, Some(&json!({"body": body})))
            .await?;
        self.map_comment(&value, &repo.pr_web_url(number))
            .ok_or_else(|| ForgeError::Parse("Cursor Origin returned no comment".into()))
    }

    async fn open_pr(&self, repo: &ForgeRepoRef, request: &ForgeNewPr) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        crate::common::refuse_fork_head(repo, request.head_repo.as_ref(), None)?;
        if request.head.trim().is_empty() || request.base.trim().is_empty() {
            return Err(ForgeError::InvalidRequest(
                "opening a pull request needs a source and a target branch".into(),
            ));
        }
        let value = self
            .api(
                "POST",
                &format!("{}/pulls", repo_path(repo)),
                Some(&json!({
                    "title": request.title,
                    "body": request.body,
                    "head": request.head,
                    "base": request.base,
                    "draft": request.draft,
                })),
            )
            .await?;
        self.map_pr_detail(repo, &value)
    }

    async fn open_pr_within(
        &self,
        repo: &ForgeRepoRef,
        request: &ForgeNewPr,
        budget: Duration,
    ) -> Result<ForgePullRequest> {
        tokio::time::timeout(budget, self.open_pr(repo, request))
            .await
            .map_err(|_| ForgeError::Unanswered("the Origin CLI did not answer in time".into()))?
    }
}

/// Reads a pipe to its end, keeping one byte more than `limit` so the caller
/// can tell a full answer from a cut one.
async fn read_up_to(pipe: Option<impl AsyncRead + Unpin>, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        let failed = |error: std::io::Error| ForgeError::Local(format!("read origin: {error}"));
        (&mut pipe)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(failed)?;
        // A full pipe would leave the command waiting instead of exiting.
        tokio::io::copy(&mut pipe, &mut tokio::io::sink())
            .await
            .map_err(failed)?;
    }
    Ok(bytes)
}

fn signed_out() -> ForgeError {
    ForgeError::Unauthorized {
        forge: KIND,
        message: "the Origin CLI is not signed in; run `origin auth login` on this computer".into(),
    }
}

/// Reads what `origin api` printed about a refused request.
fn refusal(stderr: &str) -> ForgeError {
    let error = stderr
        .lines()
        .find_map(|line| line.trim().strip_prefix("Error: "))
        .unwrap_or_default();
    let status = error
        .strip_prefix("origin api: HTTP ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|status| status.parse::<u16>().ok());
    // The response body comes before the error line.
    let body = stderr
        .split_once("Error: origin api: HTTP ")
        .map(|(body, _)| body.trim())
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
        .and_then(|body| optional_text(&body, "message"))
        .filter(|message| !message.trim().is_empty());
    let message = redact(&body.unwrap_or_else(|| {
        if error.is_empty() {
            "the Origin CLI failed without saying why".to_owned()
        } else {
            error.to_owned()
        }
    }));
    let Some(status) = status else {
        // The CLI names this command whenever the login is what is wrong.
        return if stderr.contains("origin auth login") {
            ForgeError::Unauthorized {
                forge: KIND,
                message: format!("{message} Run `origin auth login` on this computer"),
            }
        } else {
            ForgeError::Local(message)
        };
    };
    match status {
        401 => ForgeError::Unauthorized {
            forge: KIND,
            message: format!("{message}; run `origin auth login` on this computer"),
        },
        403 => ForgeError::Forbidden {
            forge: KIND,
            message,
        },
        404 => ForgeError::NotFound(message),
        400 => ForgeError::InvalidRequest(message),
        409 | 412 | 422 => ForgeError::Conflict(message),
        // The budget is counted by the minute, and the CLI prints no headers.
        429 => ForgeError::RateLimited {
            forge: KIND,
            retry_after_secs: Some(60),
            retry_at: None,
            message,
        },
        500.. => ForgeError::Network(format!("Cursor Origin returned HTTP {status}: {message}")),
        _ => ForgeError::Http { status, message },
    }
}

fn repo_path(repo: &ForgeRepoRef) -> String {
    format!(
        "/repos/{}/{}",
        encode_path_segment(&repo.owner),
        encode_path_segment(&repo.repo)
    )
}

fn pr_path(repo: &ForgeRepoRef, number: u32) -> String {
    format!("{}/pulls/{number}", repo_path(repo))
}

/// An integer, which Origin writes as a string when it has 64 bits.
fn integer(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn branch_name(side: &Value) -> String {
    let name = text(side, "ref");
    name.strip_prefix("refs/heads/")
        .map(ToOwned::to_owned)
        .unwrap_or(name)
}

fn pr_state(value: &Value) -> ForgePrState {
    // A merged pull request is `closed` with `merged` set.
    if value["merged"].as_bool() == Some(true) {
        ForgePrState::Merged
    } else if value["state"].as_str() == Some("closed") {
        ForgePrState::Closed
    } else if value["draft"].as_bool() == Some(true) {
        ForgePrState::Draft
    } else {
        ForgePrState::Open
    }
}

/// Each reviewer once, with the verdict that stands: a remark after an
/// approval does not take it back. Reviews come oldest first.
fn latest_reviews(reviews: impl Iterator<Item = ForgeReview>) -> Vec<ForgeReview> {
    let mut latest: Vec<ForgeReview> = Vec::new();
    for review in reviews {
        match latest.iter_mut().find(|held| held.author == review.author) {
            Some(held) => {
                if review.state != ForgeReviewState::Commented {
                    *held = review;
                }
            }
            None => latest.push(review),
        }
    }
    latest
}

fn thread_line(anchor: &Value) -> Option<u32> {
    integer(&anchor["endLine"])
        .filter(|line| *line > 0)
        .or_else(|| integer(&anchor["startLine"]).filter(|line| *line > 0))
        .map(|line| line as u32)
}

fn thread_side(anchor: &Value) -> ForgeDiffSide {
    match anchor["side"].as_str() {
        Some("left") => ForgeDiffSide::Left,
        Some("right") => ForgeDiffSide::Right,
        _ => ForgeDiffSide::Unknown,
    }
}

fn review_comment(
    comment: ForgeComment,
    thread: &ForgeReviewThread,
    in_reply_to: Option<String>,
) -> ForgeReviewComment {
    ForgeReviewComment {
        comment_id: comment.comment_id,
        thread_id: Some(thread.thread_id.clone()),
        author: comment.author,
        body: comment.body,
        created_at: comment.created_at,
        updated_at: comment.updated_at,
        web_url: comment.web_url,
        path: thread.path.clone(),
        line: thread.line,
        side: thread.side,
        in_reply_to,
    }
}

fn map_run(run: &Value) -> ForgeCheck {
    let started_at = lenient_datetime(run, "startedAt");
    let completed_at = lenient_datetime(run, "completedAt");
    let status = match run["status"].as_str().unwrap_or_default() {
        // Asked for again: its conclusion is the replaced attempt's.
        "rerequested" => ForgeCheckStatus::Queued,
        // Still running, but known not to pass.
        "failing" => ForgeCheckStatus::Failure,
        "completed" if run["conclusion"].as_str() == Some("stale") => ForgeCheckStatus::Neutral,
        "completed" => github_check_status("completed", run["conclusion"].as_str()),
        status => github_check_status(status, None),
    };
    ForgeCheck {
        name: text(run, "name"),
        status,
        details_url: optional_text(run, "detailsUrl").filter(|url| !url.is_empty()),
        description: optional_text(&run["output"], "title").filter(|title| !title.is_empty()),
        duration_ms: duration_ms(started_at.as_ref(), completed_at.as_ref()),
        started_at,
        completed_at,
        required: None,
        expected: None,
    }
}

fn map_commit(value: &Value) -> Option<ForgeCommit> {
    let mut commit = map_commit_gh_like(value)?;
    commit.web_url = optional_text(value, "webUrl").filter(|url| !url.is_empty());
    Some(commit)
}

fn map_file(value: &Value) -> Option<ForgeFileDiff> {
    let path = optional_text(value, "filename")?;
    let count = |key: &str| integer(&value[key]).unwrap_or(0) as u32;
    Some(ForgeFileDiff {
        previous_path: optional_text(value, "previousFilename")
            .filter(|previous| !previous.is_empty() && *previous != path),
        path,
        status: match value["status"].as_str() {
            Some("added") => ForgeFileStatus::Added,
            Some("removed") => ForgeFileStatus::Deleted,
            Some("modified") => ForgeFileStatus::Modified,
            Some("renamed") => ForgeFileStatus::Renamed,
            Some("copied") => ForgeFileStatus::Copied,
            _ => ForgeFileStatus::Unknown,
        },
        additions: count("additions"),
        deletions: count("deletions"),
        // Empty for a binary file, and for a patch over 1 MiB. Origin does
        // not say which files are binary, so neither does this.
        patch: optional_text(value, "patch").filter(|patch| !patch.is_empty()),
        binary: false,
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_keep_origins_words_and_status() {
        let not_found = refusal(
            "{\n  \"code\": 5,\n  \"message\": \"resource not found\",\n  \"details\": []\n}\n\
             Error: origin api: HTTP 404 Not Found\n",
        );
        assert!(
            matches!(&not_found, ForgeError::NotFound(message) if message == "resource not found"),
            "{not_found:?}"
        );
        assert!(matches!(
            refusal("Error: origin api: HTTP 429 Too Many Requests\n"),
            ForgeError::RateLimited { .. }
        ));
        assert!(matches!(
            refusal("Error: origin api: HTTP 503 Service Unavailable\n"),
            ForgeError::Network(_)
        ));
        assert!(matches!(
            refusal("Error: This login's key is gone or damaged.\nRun `origin auth login` to sign in again.\n"),
            ForgeError::Unauthorized { message, .. } if message.starts_with("This login's key")
        ));
        assert!(matches!(
            refusal("Error: Could not resolve host\n"),
            ForgeError::Local(message) if message == "Could not resolve host"
        ));
    }

    #[test]
    fn a_rerequested_run_is_pending_whatever_it_said_before() {
        let status = |status: &str, conclusion: Value| {
            map_run(&json!({"name": "test", "status": status, "conclusion": conclusion})).status
        };
        assert_eq!(
            status("rerequested", json!("success")),
            ForgeCheckStatus::Queued
        );
        assert_eq!(status("failing", Value::Null), ForgeCheckStatus::Failure);
        assert_eq!(
            status("completed", json!("timed_out")),
            ForgeCheckStatus::TimedOut
        );
        assert_eq!(
            status("in_progress", Value::Null),
            ForgeCheckStatus::InProgress
        );
    }

    #[test]
    fn the_connected_account_keeps_one_name() {
        let client = CursorOriginClient::new(Some("ada@acme.dev"));
        let user = |email: &str| json!({"user": {"id": "user_1", "email": email, "handle": "ada"}});
        assert_eq!(client.actor(&user("Ada@acme.dev")), "ada@acme.dev");
        assert_eq!(client.actor(&user("grace@acme.dev")), "ada");
        assert_eq!(client.actor(&user("")), "ada");
        assert_eq!(
            client.actor(&json!({"serviceAccount": {"id": "sa_1", "displayName": "Bugbot"}})),
            "Bugbot"
        );
    }

    #[test]
    fn a_remark_does_not_take_back_a_verdict() {
        let client = CursorOriginClient::new(None);
        let review = |handle: &str, verdict: &str| {
            client.map_review(&json!({
                "author": {"user": {"handle": handle}},
                "verdict": verdict,
                "submittedAt": "2026-08-01T00:00:00Z",
            }))
        };
        let latest = latest_reviews(
            [
                review("ada", "request_changes"),
                review("ada", "approve"),
                review("ada", "comment"),
            ]
            .into_iter(),
        );
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].state, ForgeReviewState::Approved);
    }
}
