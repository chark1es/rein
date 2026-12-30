//! GitHub pull request writes and Actions logs.
//!
//! Every write starts from a fresh read of the pull request, so a stale
//! expected head is refused before anything is sent. The commit also goes
//! along with the write (`sha` on a merge, `commit_id` on a review), which
//! covers a push that lands between that read and the write.

use std::time::Duration;

use rein_protocol::{ForgeDiffSide, ForgePullRequest, ForgeRepoRef};
use reqwest::Method;
use serde_json::{Value, json};

use super::{CheckSource, GitHubClient, graphql_rate_limit, map_pr_detail};
use crate::common::{github_check_status, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::pulls::{
    CiJob, CiJobs, CiLog, MergeMethod, MergeOutcome, MergeRequest, NewReview, PrEdit,
    ReviewVerdict, SubmittedReview, check_head, full_sha,
};

/// How often a merge re-reads a pull request GitHub is still computing the
/// merge state of, and the pause between reads.
const MERGE_STATE_READS: usize = 4;
const MERGE_STATE_PAUSE: Duration = Duration::from_secs(1);

impl GitHubClient {
    fn pull_url(&self, repo: &ForgeRepoRef, number: u32) -> String {
        format!("{}/pulls/{number}", self.repo_url(repo))
    }

    /// The pull request as GitHub has it now, never from the ETag cache.
    async fn fresh_pull(&self, repo: &ForgeRepoRef, number: u32) -> Result<Value> {
        self.http.get_json_fresh(&self.pull_url(repo, number)).await
    }

    pub(super) async fn edit_pull(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        edit: &PrEdit,
    ) -> Result<ForgePullRequest> {
        validate_repo(repo)?;
        let mut body = serde_json::Map::new();
        if let Some(title) = &edit.title {
            if title.trim().is_empty() {
                return Err(ForgeError::InvalidRequest(
                    "a pull request's title cannot be empty".into(),
                ));
            }
            body.insert("title".into(), json!(title));
        }
        if let Some(description) = &edit.body {
            body.insert("body".into(), json!(description));
        }
        if body.is_empty() {
            return Err(ForgeError::InvalidRequest(
                "name a new title or description".into(),
            ));
        }
        let value = self
            .http
            .patch_json(&self.pull_url(repo, number), &Value::Object(body))
            .await?;
        map_pr_detail(repo, &value)
    }

    /// Resolves or reopens a review thread, and says whether that changed it.
    ///
    /// A thread id is global on GitHub, so it is checked against the named
    /// pull request first: an id from another repository changes nothing.
    pub(super) async fn resolve_thread(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool> {
        validate_repo(repo)?;
        let read = self
            .graphql_data(
                r#"
query($owner: String!, $repo: String!, $number: Int!, $thread: ID!) {
  repository(owner: $owner, name: $repo) { pullRequest(number: $number) { id } }
  node(id: $thread) {
    ... on PullRequestReviewThread { isResolved pullRequest { id } }
  }
}"#,
                json!({
                    "owner": repo.owner,
                    "repo": repo.repo,
                    "number": number,
                    "thread": thread_id,
                }),
            )
            .await?;
        let pull = read["repository"]["pullRequest"]["id"].as_str();
        let thread = &read["node"];
        if pull.is_none() || thread["pullRequest"]["id"].as_str() != pull {
            return Err(ForgeError::NotFound(format!(
                "{}#{number} has no review thread {thread_id}",
                repo.full_name()
            )));
        }
        if thread["isResolved"].as_bool() == Some(resolved) {
            return Ok(false);
        }
        let (query, field) = if resolved {
            (
                "mutation($thread: ID!) { resolveReviewThread(input: {threadId: $thread}) { thread { isResolved } } }",
                "resolveReviewThread",
            )
        } else {
            (
                "mutation($thread: ID!) { unresolveReviewThread(input: {threadId: $thread}) { thread { isResolved } } }",
                "unresolveReviewThread",
            )
        };
        let written = self
            .graphql_data(query, json!({"thread": thread_id}))
            .await?;
        if written[field]["thread"]["isResolved"].as_bool() != Some(resolved) {
            return Err(ForgeError::Parse(
                "GitHub did not confirm the review thread's new state".into(),
            ));
        }
        Ok(true)
    }

    /// Runs one GraphQL operation and returns its `data`. Any error in the
    /// answer fails the call, so a partial answer is never read as a whole.
    async fn graphql_data(&self, query: &str, variables: Value) -> Result<Value> {
        let mut value = self
            .http
            .post_json(
                &self.graphql,
                &json!({"query": query, "variables": variables}),
            )
            .await?;
        if let Some(error) = graphql_rate_limit(&value) {
            return Err(error);
        }
        // Fixed messages, as for the rate limit: GitHub's own text is not
        // echoed.
        if let Some(errors) = value["errors"].as_array().filter(|list| !list.is_empty()) {
            let any = |kinds: &[&str]| {
                errors.iter().any(|error| {
                    error["type"]
                        .as_str()
                        .is_some_and(|kind| kinds.contains(&kind))
                })
            };
            return Err(if any(&["NOT_FOUND"]) {
                ForgeError::NotFound(
                    "GitHub found no such pull request or review thread for this account".into(),
                )
            } else if any(&["FORBIDDEN", "INSUFFICIENT_SCOPES"]) {
                ForgeError::Forbidden {
                    forge: self.http.forge(),
                    message: "it may not change this review thread".into(),
                }
            } else {
                ForgeError::Conflict("GitHub refused the review thread request".into())
            });
        }
        Ok(value["data"].take())
    }

    pub(super) async fn post_review(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        review: &NewReview,
    ) -> Result<SubmittedReview> {
        validate_repo(repo)?;
        let event = match review.verdict {
            ReviewVerdict::Comment => "COMMENT",
            ReviewVerdict::Approve => "APPROVE",
            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        };
        if review.verdict == ReviewVerdict::Approve && review.expected_head.is_none() {
            return Err(ForgeError::InvalidRequest(
                "an approval must name the head commit that was reviewed".into(),
            ));
        }
        let pull = self.fresh_pull(repo, number).await?;
        let head = head_of(&pull)?;
        if let Some(expected) = &review.expected_head {
            check_head(expected, &head, "submitted")?;
        }
        let comments: Vec<Value> = review
            .comments
            .iter()
            .map(|comment| {
                let side = match comment.side {
                    ForgeDiffSide::Left => "LEFT",
                    _ => "RIGHT",
                };
                let mut row = json!({
                    "path": comment.path,
                    "line": comment.line,
                    "side": side,
                    "body": comment.body,
                });
                if let Some(start) = comment.start_line {
                    row["start_line"] = json!(start);
                    row["start_side"] = json!(side);
                }
                row
            })
            .collect();
        let mut body = json!({"commit_id": head, "event": event, "comments": comments});
        if !review.body.trim().is_empty() {
            body["body"] = json!(review.body);
        }
        let url = format!("{}/reviews", self.pull_url(repo, number));
        // GitHub can accept the review before the response is lost. A
        // second submission could publish every line comment twice.
        let uncertain = || {
            ForgeError::Unanswered(
                "GitHub did not confirm the review. Read the pull request before submitting again."
                    .into(),
            )
        };
        let response = self
            .http
            .request(Method::POST, &url, Some(&body), false)
            .await
            .map_err(|err| match err {
                ForgeError::Unanswered(_) => uncertain(),
                other => other,
            })?;
        if response.status.is_server_error() {
            return Err(uncertain());
        }
        if !response.status.is_success() {
            return Err(self.http.validation_error(&response));
        }
        let value = self.http.json(response).map_err(|_| uncertain())?;
        Ok(SubmittedReview {
            review_id: value["id"]
                .as_u64()
                .map(|id| id.to_string())
                .ok_or_else(uncertain)?,
            head_sha: head,
            web_url: optional_text(&value, "html_url"),
        })
    }

    pub(super) async fn merge_pull(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        merge: &MergeRequest,
    ) -> Result<MergeOutcome> {
        validate_repo(repo)?;
        let expected = full_sha(&merge.expected_head)?;
        self.check_mergeable(repo, number, &expected).await?;
        self.require_reviews(repo, number).await?;
        let method = match merge.method {
            Some(method) => method,
            None => self.only_merge_method(repo).await?,
        };
        let mut body = json!({"sha": expected, "merge_method": method.slug()});
        if let Some(title) = &merge.title {
            body["commit_title"] = json!(title);
        }
        if let Some(message) = &merge.message {
            body["commit_message"] = json!(message);
        }
        let url = format!("{}/merge", self.pull_url(repo, number));
        let answer = match self
            .http
            .request(Method::PUT, &url, Some(&body), false)
            .await
        {
            Ok(response) => self.http.json(response),
            Err(error) => Err(error),
        };
        match answer {
            Ok(value) if value["merged"].as_bool() == Some(true) => Ok(MergeOutcome {
                merge_sha: optional_text(&value, "sha"),
                method,
            }),
            Ok(_) => Err(ForgeError::Conflict(
                "GitHub did not merge the pull request".into(),
            )),
            // 405: not allowed as asked. 409: the head or base moved.
            Err(
                ForgeError::Http {
                    status: 405,
                    message,
                }
                | ForgeError::Conflict(message),
            ) => Err(ForgeError::Conflict(format!(
                "GitHub refused the merge, so nothing was merged: {message}"
            ))),
            // A lost answer does not say whether GitHub merged. Look, so the
            // caller is not told to retry a merge that happened.
            Err(ForgeError::Unanswered(message)) => {
                let pull = self.fresh_pull(repo, number).await.unwrap_or_default();
                if pull["merged"].as_bool() == Some(true)
                    && head_of(&pull).is_ok_and(|head| head.eq_ignore_ascii_case(&expected))
                {
                    return Ok(MergeOutcome {
                        merge_sha: optional_text(&pull, "merge_commit_sha"),
                        method,
                    });
                }
                Err(ForgeError::Unanswered(format!(
                    "{message}; the merge was sent but not confirmed, so read the pull request before trying again"
                )))
            }
            Err(error) => Err(error),
        }
    }

    /// Refuses a merge unless GitHub reports nothing in its way.
    ///
    /// The merge endpoint lets an administrator's token past branch
    /// protection. An agent must not do that by accident, so a blocked,
    /// conflicting, outdated or still unknown state stops here.
    ///
    /// This is stricter than GitHub's own page, which still offers the merge
    /// of an `unstable` pull request: one where a check that is not required
    /// failed or has not finished. Here any such check stops the merge.
    async fn check_mergeable(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        expected: &str,
    ) -> Result<()> {
        let refuse = |why: &str| {
            Err(ForgeError::Conflict(format!(
                "{}#{number} {why}, so nothing was merged",
                repo.full_name()
            )))
        };
        for read in 1..=MERGE_STATE_READS {
            let pull = self.fresh_pull(repo, number).await?;
            if pull["merged"].as_bool() == Some(true) {
                return refuse("is already merged");
            }
            if pull["state"].as_str() == Some("closed") {
                return refuse("is closed");
            }
            check_head(expected, &head_of(&pull)?, "merged")?;
            if pull["draft"].as_bool() == Some(true) {
                return refuse("is a draft");
            }
            match pull["mergeable_state"].as_str() {
                Some("clean" | "has_hooks") => return Ok(()),
                Some("unstable") => return refuse("has failing or unfinished checks"),
                Some("dirty") => return refuse("conflicts with its base branch"),
                Some("behind") => return refuse("must be updated with its base branch first"),
                Some("blocked") => {
                    return refuse(
                        "is blocked by its base branch's rules (a required review or check is missing)",
                    );
                }
                // GitHub works the state out in the background after a push.
                Some("unknown") | None => {
                    if read < MERGE_STATE_READS {
                        tokio::time::sleep(MERGE_STATE_PAUSE).await;
                    }
                }
                Some(_) => return refuse("is in a merge state rein does not know"),
            }
        }
        refuse("has no merge state from GitHub yet; try again in a moment")
    }

    async fn only_merge_method(&self, repo: &ForgeRepoRef) -> Result<MergeMethod> {
        let value = self.http.get_json_fresh(&self.repo_url(repo)).await?;
        let allowed: Vec<MergeMethod> = [
            ("allow_merge_commit", MergeMethod::Merge),
            ("allow_squash_merge", MergeMethod::Squash),
            ("allow_rebase_merge", MergeMethod::Rebase),
        ]
        .into_iter()
        .filter(|(key, _)| value[*key].as_bool() == Some(true))
        .map(|(_, method)| method)
        .collect();
        match allowed.as_slice() {
            [only] => Ok(*only),
            [] => Err(ForgeError::InvalidRequest(
                "GitHub does not say how this repository merges; name the merge method".into(),
            )),
            several => Err(ForgeError::InvalidRequest(format!(
                "this repository allows several merge methods; name one: {}",
                several
                    .iter()
                    .map(|method| method.slug())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    pub(super) async fn head_jobs(&self, repo: &ForgeRepoRef, number: u32) -> Result<CiJobs> {
        validate_repo(repo)?;
        let head_sha = head_of(&self.fresh_pull(repo, number).await?)?;
        let commit = format!("{}/commits/{head_sha}", self.repo_url(repo));
        let runs = self.check_pages(&commit, CheckSource::Runs).await?;
        let statuses = self.check_pages(&commit, CheckSource::Statuses).await?;
        let jobs = runs
            .iter()
            .map(|run| CiJob {
                job_id: actions_job_id(run),
                name: text(run, "name"),
                status: github_check_status(
                    run["status"].as_str().unwrap_or_default(),
                    run["conclusion"].as_str(),
                ),
                details_url: optional_text(run, "details_url")
                    .or_else(|| optional_text(run, "html_url")),
            })
            .chain(statuses.iter().map(|status| CiJob {
                job_id: None,
                name: text(status, "context"),
                status: github_check_status(status["state"].as_str().unwrap_or_default(), None),
                details_url: optional_text(status, "target_url"),
            }))
            .collect();
        Ok(CiJobs { head_sha, jobs })
    }

    /// The end of an Actions job's log. GitHub answers with a short-lived
    /// link to its log storage, which is read without the account's token.
    pub(super) async fn job_log(
        &self,
        repo: &ForgeRepoRef,
        job_id: &str,
        max_bytes: usize,
    ) -> Result<CiLog> {
        validate_repo(repo)?;
        if job_id.is_empty() || !job_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ForgeError::InvalidRequest(
                "a GitHub Actions job id is a number".into(),
            ));
        }
        let url = format!("{}/actions/jobs/{job_id}/logs", self.repo_url(repo));
        let response = self.http.request(Method::GET, &url, None, false).await?;
        let (text, truncated) = match response.status.as_u16() {
            200..=299 => crate::http::text_tail(response.body.into_bytes(), max_bytes, false),
            301 | 302 | 303 | 307 | 308 => {
                let location = response
                    .headers
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| {
                        ForgeError::Parse("GitHub returned no address for the job log".into())
                    })?;
                self.http.download_tail(location, max_bytes).await?
            }
            404 | 410 => {
                return Err(ForgeError::NotFound(format!(
                    "GitHub has no log for job {job_id}: it has not finished, it was skipped, or its log expired"
                )));
            }
            _ => return Err(self.http.status_error(&response)),
        };
        Ok(CiLog { text, truncated })
    }
}

fn head_of(pull: &Value) -> Result<String> {
    pull["head"]["sha"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| ForgeError::Parse("the PR has no head SHA".into()))
}

/// The Actions job behind a check run, or `None` when another app reported
/// it. An Actions check run's link ends in `/actions/runs/<run>/job/<job>`.
fn actions_job_id(run: &Value) -> Option<String> {
    if run["app"]["slug"]
        .as_str()
        .is_some_and(|slug| slug != "github-actions")
    {
        return None;
    }
    let link = run["details_url"].as_str()?;
    let (_, after) = link.split_once("/actions/runs/")?;
    let (_, job) = after.split_once("/job/")?;
    let digits: String = job.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_actions_check_runs_name_a_job() {
        let actions = "https://github.com/acme/widget/actions/runs/501/job/1002?pr=42";
        assert_eq!(
            actions_job_id(&json!({"details_url": actions})).as_deref(),
            Some("1002")
        );
        assert_eq!(
            actions_job_id(&json!({"app": {"slug": "github-actions"}, "details_url": actions}))
                .as_deref(),
            Some("1002")
        );
        for other in [
            json!({"app": {"slug": "buildkite"}, "details_url": actions}),
            json!({"details_url": "https://buildkite.com/acme/1"}),
            json!({"details_url": "https://github.com/acme/widget/actions/runs/501"}),
            json!({"details_url": null}),
        ] {
            assert_eq!(actions_job_id(&other), None, "{other}");
        }
    }
}
