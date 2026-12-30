//! Pull request lifecycle actions behind the PR page.
//!
//! They use the same connected accounts, token refresh and audit file as the
//! rest of [`ForgeService`]. The forge client owns the guard: it reads the
//! pull request again, refuses what is no longer offered and pins the head
//! commit. A GitHub merge goes through the same guarded merge an agent's does.

use rein_protocol::{
    ForgePrActionKind, ForgePrActionOutcome, ForgePrLifecycle, ForgePrLifecycleAction,
    ForgePrState, ForgeRepoRef,
};
use serde_json::json;

use super::{ForgeError, ForgeService, ForgeServiceError, action_outcome};

impl ForgeService {
    /// What this account can do to a PR now.
    pub async fn pr_lifecycle(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrLifecycle, ForgeServiceError> {
        let (_account, lifecycle) = self
            .with_client(account_id, repo, |client| async move {
                client.pr_lifecycle(repo, number).await
            })
            .await?;
        Ok(lifecycle)
    }

    /// Performs one lifecycle action and records it in the audit file. One
    /// whose answer was lost is recorded too: it may have gone through.
    pub async fn apply_pr_lifecycle(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        expected_head: &str,
        action: ForgePrLifecycleAction,
    ) -> Result<ForgePrActionOutcome, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let account = generation.account_id.clone();
        let result = self
            .with_client(Some(&account), repo, |client| async move {
                client
                    .apply_pr_lifecycle(repo, number, expected_head, action)
                    .await
            })
            .await
            .map(|(_, outcome)| outcome);
        if let Err(ForgeServiceError::Forge(ForgeError::Unanswered(_))) = &result {
            self.audit.record(
                audit_name(action.kind()),
                &account,
                repo,
                number,
                json!({
                    "head": expected_head,
                    "action": action,
                    "outcome": action_outcome(&result),
                }),
            );
        }
        let outcome = result?;
        let _current = self.current_account(&generation)?;
        // The checks poller stops for an ended PR and resumes for a reopened
        // one, without waiting for the next read to tell it.
        match action.kind() {
            ForgePrActionKind::Merge => {
                self.note_pr_state(&account, repo, number, ForgePrState::Merged);
            }
            ForgePrActionKind::Close => {
                self.note_pr_state(&account, repo, number, ForgePrState::Closed);
            }
            ForgePrActionKind::Reopen => {
                self.note_pr_state(&account, repo, number, ForgePrState::Open);
            }
            _ => {}
        }
        self.audit.record(
            audit_name(action.kind()),
            &account,
            repo,
            number,
            json!({
                "head": expected_head,
                "action": action,
                "commit": outcome.commit,
                "opened": outcome.opened.as_ref().map(|pr| pr.number),
            }),
        );
        Ok(outcome)
    }
}

/// The action's name in the audit file. A merge keeps the name an agent's
/// merge is recorded under.
fn audit_name(kind: ForgePrActionKind) -> &'static str {
    match kind {
        ForgePrActionKind::Merge => "pr.merged",
        ForgePrActionKind::EnableAutoMerge => "pr.auto_merge_enabled",
        ForgePrActionKind::DisableAutoMerge => "pr.auto_merge_disabled",
        ForgePrActionKind::JoinMergeQueue => "pr.queued",
        ForgePrActionKind::LeaveMergeQueue => "pr.dequeued",
        ForgePrActionKind::MarkReady => "pr.ready",
        ForgePrActionKind::ConvertToDraft => "pr.drafted",
        ForgePrActionKind::Close => "pr.closed",
        ForgePrActionKind::Reopen => "pr.reopened",
        ForgePrActionKind::UpdateBranch => "pr.branch_updated",
        ForgePrActionKind::DeleteBranch => "pr.branch_deleted",
        ForgePrActionKind::Revert => "pr.reverted",
        ForgePrActionKind::ApproveWorkflows => "pr.workflows_approved",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use rein_protocol::{ForgeAccount, ForgeCredentialSource, ForgeKind};
    use serde_json::Value;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";

    /// A service with one connected account on a fake GitHub that has an open
    /// PR #42 the account may close.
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
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains("viewerPermission"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
                "repository": {
                    "viewerPermission": "READ",
                    "pullRequest": {
                        "id": "PR_42", "state": "OPEN", "headRefOid": HEAD,
                        "mergeStateStatus": "CLEAN", "viewerCanClose": true
                    }
                }
            }})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains("{ closePullRequest("))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
                "closePullRequest": {"pullRequest": {"id": "PR_42"}}
            }})))
            .expect(1)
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

    fn audit(data: &tempfile::TempDir) -> Vec<Value> {
        std::fs::read_to_string(data.path().join(super::super::AUDIT_FILE))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit line"))
            .collect()
    }

    #[tokio::test]
    async fn only_a_performed_action_is_audited_and_ends_the_checks_poll() {
        let (data, service, _server, repo) = service().await;
        service.watch("acct", &repo, 42);
        let now = service
            .pr_lifecycle(Some("acct"), &repo, 42)
            .await
            .expect("read");
        assert_eq!(now.actions, [ForgePrActionKind::Close]);

        service
            .apply_pr_lifecycle(
                Some("other"),
                &repo,
                42,
                HEAD,
                ForgePrLifecycleAction::Close,
            )
            .await
            .expect_err("an unknown account");
        service
            .apply_pr_lifecycle(
                Some("acct"),
                &repo,
                42,
                HEAD,
                ForgePrLifecycleAction::Revert,
            )
            .await
            .expect_err("an open PR has nothing to revert");
        assert!(audit(&data).is_empty(), "a refused action is no write");

        service
            .apply_pr_lifecycle(Some("acct"), &repo, 42, HEAD, ForgePrLifecycleAction::Close)
            .await
            .expect("closed");
        let entries = audit(&data);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["action"], "pr.closed");
        assert_eq!(entries[0]["account"], "acct");
        assert_eq!(entries[0]["metadata"]["head"], HEAD);
        let watches = service.watches.read().unwrap();
        assert!(watches.values().all(|watch| watch.ended));
        assert_eq!(watches.len(), 1);
    }
}
