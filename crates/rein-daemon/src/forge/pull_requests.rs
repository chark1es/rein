//! Pull request operations behind the agent tools: edits, reviews, merges, CI
//! logs and guarded reruns.
//!
//! They use the same connected accounts, token refresh and audit file as the
//! rest of [`ForgeService`]. Nothing here runs a forge CLI.

use std::path::PathBuf;
use std::sync::Arc;

use rein_forge::ForgeError;
use rein_forge::pulls::{
    CiJobs, CiLog, MergeOutcome, MergeRequest, NewReview, PrEdit, SubmittedReview,
};
use rein_protocol::{
    ForgeChecks, ForgePrState, ForgePullRequest, ForgeRepoRef, GitTarget, ThreadId,
};
use serde_json::json;

use super::{ForgeService, ForgeServiceError};
use crate::threads::ThreadManager;

/// Where the branch in a workspace opens its pull request.
struct BranchPush {
    branch: String,
    repo: ForgeRepoRef,
    default_branch: Option<String>,
    expect: GitTarget,
    destination: crate::git_actions::RemotePin,
}

impl ForgeService {
    /// Changes a PR's title or description.
    pub async fn update_pr(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        edit: &PrEdit,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        let (account, pr) = self
            .with_client(account_id, repo, |client| async move {
                client.update_pr(repo, number, edit).await
            })
            .await?;
        self.audit.record(
            "pr.updated",
            &account,
            repo,
            number,
            json!({"title": edit.title.is_some(), "body": edit.body.is_some()}),
        );
        Ok(pr)
    }

    /// Resolves or reopens a review thread; `false` when nothing changed.
    pub async fn set_thread_resolved(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool, ForgeServiceError> {
        let (account, changed) = self
            .with_client(account_id, repo, |client| async move {
                client
                    .set_thread_resolved(repo, number, thread_id, resolved)
                    .await
            })
            .await?;
        if changed {
            let action = if resolved {
                "thread.resolved"
            } else {
                "thread.reopened"
            };
            self.audit
                .record(action, &account, repo, number, json!({"thread": thread_id}));
        }
        Ok(changed)
    }

    /// Submits a review with its line comments.
    pub async fn submit_review(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        review: &NewReview,
    ) -> Result<SubmittedReview, ForgeServiceError> {
        let (account, submitted) = self
            .with_client(account_id, repo, |client| async move {
                client.submit_review(repo, number, review).await
            })
            .await?;
        self.audit.record(
            "review.submitted",
            &account,
            repo,
            number,
            json!({
                "verdict": format!("{:?}", review.verdict),
                "head": submitted.head_sha,
                "comments": review.comments.len(),
            }),
        );
        Ok(submitted)
    }

    /// Merges a PR whose head is still the expected commit.
    pub async fn merge_pr(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        merge: &MergeRequest,
    ) -> Result<MergeOutcome, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let (account, outcome) = self
            .with_client(Some(&generation.account_id), repo, |client| async move {
                client.merge_pr(repo, number, merge).await
            })
            .await?;
        let _current = self.current_account(&generation)?;
        self.note_pr_state(&account, repo, number, ForgePrState::Merged);
        self.audit.record(
            "pr.merged",
            &account,
            repo,
            number,
            json!({
                "head": merge.expected_head,
                "method": outcome.method.slug(),
                "commit": outcome.merge_sha,
            }),
        );
        Ok(outcome)
    }

    /// Lists the CI jobs of a PR's head commit.
    pub async fn ci_jobs(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<CiJobs, ForgeServiceError> {
        let (_account, jobs) = self
            .with_client(account_id, repo, |client| async move {
                client.ci_jobs(repo, number).await
            })
            .await?;
        Ok(jobs)
    }

    /// Reads the end of one CI job's log.
    pub async fn ci_job_log(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        job_id: &str,
        max_bytes: usize,
    ) -> Result<CiLog, ForgeServiceError> {
        let (_account, log) = self
            .with_client(account_id, repo, |client| async move {
                client.ci_job_log(repo, job_id, max_bytes).await
            })
            .await?;
        Ok(log)
    }

    /// [`Self::rerun_checks`], refused when the head is no longer `expected`.
    ///
    /// The client picks the runs from `expected` itself, so a push at any
    /// point cannot make this re-run another commit's checks.
    pub async fn rerun_checks_at(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        expected: &str,
    ) -> Result<ForgeChecks, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let (account, requested) = self
            .with_client(account_id, repo, |client| async move {
                client.rerun_failed_checks_at(repo, number, expected).await
            })
            .await?;
        self.audit.record(
            "checks.rerun",
            &account,
            repo,
            number,
            json!({"requested": requested, "head": expected}),
        );
        let (_account, checks) = self
            .with_client(Some(account.as_str()), repo, |client| async move {
                client.list_checks(repo, number).await
            })
            .await?;
        let _current = self.current_account(&generation)?;
        self.remember_checks(&account, repo, number, &checks);
        if !checks.head_sha.eq_ignore_ascii_case(expected.trim()) {
            // These checks are another commit's. Returning them would say
            // that commit was re-run.
            return Err(ForgeError::Conflict(format!(
                "the failed checks of {expected} were re-run, but the pull request's head is now {}; read it again before re-running anything else",
                checks.head_sha
            ))
            .into());
        }
        Ok(checks)
    }

    /// Pushes a thread's current branch and opens its PR, for an agent.
    ///
    /// The PR opens on the repository the branch is pushed to. The branch,
    /// remote and address are pinned before the push (as for the one-click
    /// chain), so a branch switched meanwhile stops the open. The default
    /// and the base branch are refused as a head: the push would publish the
    /// commits there before the forge could refuse the request.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_branch_pr(
        &self,
        manager: &Arc<ThreadManager>,
        thread_id: &ThreadId,
        repo: Option<&ForgeRepoRef>,
        title: &str,
        body: &str,
        base: Option<&str>,
        draft: bool,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        let meta = crate::git_actions::thread_info(manager, thread_id).await?;
        let push = self.branch_push(PathBuf::from(meta.workspace_path)).await?;
        let generation = self.account_for(None, &push.repo)?;
        let default_branch = match self
            .repo_info(Some(&generation.account_id), &push.repo)
            .await
        {
            Ok(info) => info.default_branch.or(push.default_branch),
            Err(error) if push.default_branch.is_none() => return Err(error),
            Err(_) => push.default_branch,
        };
        drop(self.current_account(&generation)?);
        let base = pr_base(&push.branch, base, default_branch.as_deref())?;
        self.open_pr_checked(
            manager,
            thread_id,
            Some(repo.unwrap_or(&push.repo).clone()),
            title,
            body,
            &base,
            draft,
            Some(&push.expect),
            false,
            Some((push.destination, generation)),
            crate::git_actions::Deadline::for_client(true, true),
        )
        .await
    }

    async fn branch_push(&self, workspace: PathBuf) -> Result<BranchPush, ForgeServiceError> {
        // Pin before looking up the default branch on the forge. A commit
        // made during that request did not belong to the agent's open.
        let head = crate::git_actions::head_commit(&workspace)
            .await
            .ok_or_else(|| {
                ForgeError::Conflict("The branch has no readable commit to push.".into())
            })?;
        let hosts = self.hosts();
        tokio::task::spawn_blocking(move || -> Result<BranchPush, ForgeError> {
            let branch = crate::fs::git::branch(&workspace).ok_or_else(|| {
                ForgeError::Local("the workspace has a detached HEAD; check out a branch".into())
            })?;
            let mut target = crate::git_actions::push_target_blocking(&workspace, &branch)
                .ok_or_else(|| {
                    ForgeError::NotConfigured(format!("{branch} has no remote to push to"))
                })?;
            let destination = crate::git_actions::RemotePin::read(&workspace, &target.remote)
                .map_err(|error| ForgeError::Conflict(error.to_string()))?;
            crate::git_actions::resolve_push_repo(&workspace, &mut target, &hosts, false);
            let repo = target.repo.ok_or_else(|| {
                ForgeError::NotConfigured(format!(
                    "{} pushes to {}, which is not a supported forge repository",
                    target.remote, target.url
                ))
            })?;
            Ok(BranchPush {
                destination,
                expect: GitTarget {
                    head_commit: Some(head),
                    branch: branch.clone(),
                    push_remote: Some(target.remote),
                    push_url: Some(target.url),
                    fetch_url: target.fetch_url.clone(),
                    base_repo: None,
                },
                branch,
                repo,
                default_branch: target.default_branch,
            })
        })
        .await
        .map_err(|error| ForgeServiceError::Local(format!("git check failed: {error}")))?
        .map_err(Into::into)
    }
}

/// The base branch of a new PR, refusing a head that must not be pushed.
fn pr_base(
    head: &str,
    asked: Option<&str>,
    default_branch: Option<&str>,
) -> Result<String, ForgeError> {
    let base = asked.or(default_branch).ok_or_else(|| {
        ForgeError::InvalidRequest(
            "the repository's default branch is not known here; name the base branch".into(),
        )
    })?;
    if head == base || Some(head) == default_branch {
        return Err(ForgeError::InvalidRequest(format!(
            "the thread is on {head}, which cannot be the head of a pull request into {base}; create a branch first (nothing was pushed)"
        )));
    }
    Ok(base.to_owned())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use rein_forge::pulls::MergeMethod;
    use rein_protocol::{ForgeAccount, ForgeCredentialSource, ForgeKind};
    use serde_json::Value;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
    const PULL: &str = "/api/v3/repos/acme/widget/pulls/42";

    fn pull(head: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 42,
            "title": "Fix the widget",
            "state": "open",
            "mergeable_state": "clean",
            "user": {"login": "alice"},
            "head": {"ref": "fix", "sha": head},
            "base": {"ref": "main", "sha": "0a1b2c3d4e5f60718293a4b5c6d7e8f901a2b3c4"},
            "updated_at": "2026-11-12T10:00:00Z",
            "created_at": "2026-11-12T09:00:00Z",
        }))
    }

    /// A service with one connected account on a fake GitHub that has PR #42.
    async fn service() -> (
        tempfile::TempDir,
        Arc<ForgeService>,
        MockServer,
        ForgeRepoRef,
    ) {
        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(PULL))
            .respond_with(pull(HEAD))
            .mount(&server)
            .await;
        // Handed in as a ready client, so no test token reaches the keychain.
        let client = rein_forge::GitHubClient::new(&server.uri(), "tok-test", 600).expect("client");
        service
            .clients
            .write()
            .unwrap()
            .insert("acct".into(), Arc::new(client));
        service
            .insert_account(ForgeAccount {
                account_id: "acct".into(),
                forge: ForgeKind::GitHub,
                base_url: server.uri(),
                username: Some("alice".into()),
                display_name: None,
                scopes: Vec::new(),
                source: ForgeCredentialSource::Pat,
                created_at: Utc::now(),
            })
            .expect("insert account");
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        (data, service, server, repo)
    }

    #[tokio::test]
    async fn an_agent_pr_pins_the_commit_before_looking_up_the_default_branch() {
        let (_data, service, _server, _repo) = service().await;
        let folder = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(folder.path())
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q", "-b", "feature"]);
        git(&["commit", "--allow-empty", "-qm", "first"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        let push = service.branch_push(folder.path().to_owned()).await.unwrap();
        assert_eq!(
            push.expect.head_commit,
            crate::git_actions::head_commit(folder.path()).await
        );
        git(&["commit", "--allow-empty", "-qm", "later"]);
        assert!(crate::git_actions::check_target(folder.path(), &push.expect, "opened").is_err());
    }

    fn audit(data: &tempfile::TempDir) -> Vec<Value> {
        std::fs::read_to_string(data.path().join(super::super::AUDIT_FILE))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit line"))
            .collect()
    }

    async fn writes(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|request| request.method.as_str() != "GET")
            .count()
    }

    #[tokio::test]
    async fn a_merge_uses_the_connected_account_and_is_audited_once() {
        let (data, service, server, repo) = service().await;
        Mock::given(method("GET"))
            .and(path(format!("{PULL}/reviews")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("{PULL}/merge")))
            .and(body_partial_json(
                json!({"sha": HEAD, "merge_method": "squash"}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"merged": true, "sha": "abc"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut merge = MergeRequest {
            expected_head: "0".repeat(40),
            method: Some(MergeMethod::Squash),
            title: None,
            message: None,
        };
        service
            .merge_pr(None, &repo, 42, &merge)
            .await
            .expect_err("a stale head is refused");
        assert!(audit(&data).is_empty(), "a refused merge is no write");

        merge.expected_head = HEAD.into();
        let outcome = service
            .merge_pr(None, &repo, 42, &merge)
            .await
            .expect("merge");
        assert_eq!(outcome.merge_sha.as_deref(), Some("abc"));
        let entries = audit(&data);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["action"], "pr.merged");
        assert_eq!(entries[0]["metadata"]["head"], HEAD);
    }

    #[tokio::test]
    async fn a_rerun_for_an_older_head_sends_nothing() {
        let (_data, service, server, repo) = service().await;
        let error = service
            .rerun_checks_at(None, &repo, 42, &"0".repeat(40))
            .await
            .expect_err("stale head");
        assert!(error.to_string().contains("nothing was re-run"), "{error}");
        assert_eq!(writes(&server).await, 0);
    }

    #[tokio::test]
    async fn a_push_right_after_a_rerun_is_not_reported_as_re_run() {
        let (data, service, server, repo) = service().await;
        let pushed = "0".repeat(40);
        // Both of the rerun's own reads see HEAD; the push lands after it.
        Mock::given(method("GET"))
            .and(path(PULL))
            .respond_with(pull(HEAD))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(PULL))
            .respond_with(pull(&pushed))
            .with_priority(2)
            .mount(&server)
            .await;
        for (sha, runs) in [
            (
                HEAD,
                json!([{"id": 1, "name": "test", "status": "completed",
                        "conclusion": "failure", "check_suite": {"id": 12}}]),
            ),
            (pushed.as_str(), json!([])),
        ] {
            let total = runs.as_array().map_or(0, Vec::len);
            Mock::given(method("GET"))
                .and(path(format!(
                    "/api/v3/repos/acme/widget/commits/{sha}/check-runs"
                )))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"total_count": total, "check_runs": runs})),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/check-suites/12/rerequest"))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server)
            .await;

        let error = service
            .rerun_checks_at(None, &repo, 42, HEAD)
            .await
            .expect_err("the returned checks would be another commit's")
            .to_string();
        assert!(
            error.contains(&format!("the failed checks of {HEAD} were re-run")),
            "{error}"
        );
        assert!(error.contains(&pushed), "{error}");
        let entries = audit(&data);
        assert_eq!(entries.len(), 1, "the re-run happened and is audited");
        assert_eq!(entries[0]["metadata"]["head"], HEAD);
    }

    #[test]
    fn a_pull_request_never_pushes_its_base_or_the_default_branch() {
        assert_eq!(pr_base("fix", None, Some("main")).unwrap(), "main");
        assert_eq!(
            pr_base("fix", Some("release"), Some("main")).unwrap(),
            "release"
        );
        assert_eq!(pr_base("fix", Some("main"), None).unwrap(), "main");
        for (head, base, default) in [
            ("main", None, Some("main")),
            ("main", Some("release"), Some("main")),
            ("release", Some("release"), Some("main")),
            ("fix", None, None),
        ] {
            assert!(
                matches!(
                    pr_base(head, base, default),
                    Err(ForgeError::InvalidRequest(_))
                ),
                "{head} into {base:?}"
            );
        }
    }
}
