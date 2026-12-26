//! Pull request discussion writes behind the PR page.
//!
//! They use the same connected accounts, token refresh and audit file as the
//! rest of [`ForgeService`]. The forge client owns the guard: it reads the
//! text or head a write was decided from again, and sends nothing when it has
//! changed. On GitHub an edit, a review and a resolved thread go through the
//! same writes an agent's do.

use rein_protocol::{
    ForgePrChoiceKind, ForgePrChoices, ForgePrReviewTools, ForgePrWrite, ForgePrWritten,
    ForgeRepoRef,
};
use serde_json::{Value, json};

use super::{ForgeService, ForgeServiceError};

impl ForgeService {
    /// What this account can do to a PR's discussion now.
    pub async fn pr_review_tools(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrReviewTools, ForgeServiceError> {
        let (_account, tools) = self
            .with_client(account_id, repo, |client| async move {
                client.pr_review_tools(repo, number).await
            })
            .await?;
        Ok(tools)
    }

    /// The reviewers or labels a PR can get.
    pub async fn pr_choices(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        kind: ForgePrChoiceKind,
        query: &str,
    ) -> Result<ForgePrChoices, ForgeServiceError> {
        let (_account, choices) = self
            .with_client(account_id, repo, |client| async move {
                client.pr_choices(repo, number, kind, query).await
            })
            .await?;
        Ok(choices)
    }

    /// Performs one change to a PR's discussion and records it in the audit
    /// file. One that changed nothing is not recorded.
    pub async fn write_pr(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        write: &ForgePrWrite,
    ) -> Result<ForgePrWritten, ForgeServiceError> {
        let (account, written) = self
            .with_client(account_id, repo, |client| async move {
                client.write_pr(repo, number, write).await
            })
            .await?;
        if written.changed {
            let (action, mut metadata) = audit_entry(write);
            if written.problem.is_some() {
                metadata["partial"] = json!(true);
            }
            self.audit.record(action, &account, repo, number, metadata);
        }
        Ok(written)
    }
}

/// The write's name and details in the audit file: who and which, never what
/// somebody wrote. An agent's writes use the same names.
fn audit_entry(write: &ForgePrWrite) -> (&'static str, Value) {
    match write {
        ForgePrWrite::Edit { title, body } => (
            "pr.updated",
            json!({"title": title.is_some(), "body": body.is_some()}),
        ),
        ForgePrWrite::EditComment { subject, .. } => {
            ("comment.edited", json!({"subject": subject}))
        }
        ForgePrWrite::React {
            subject,
            reaction,
            on,
        } => (
            if *on {
                "reaction.added"
            } else {
                "reaction.removed"
            },
            json!({"subject": subject, "reaction": reaction}),
        ),
        ForgePrWrite::SetReviewers { add, remove } => {
            ("pr.reviewers", json!({"add": add, "remove": remove}))
        }
        ForgePrWrite::SetLabels { add, remove } => {
            ("pr.labels", json!({"add": add, "remove": remove}))
        }
        ForgePrWrite::SubmitReview {
            verdict,
            comments,
            expected_head,
            ..
        } => (
            "review.submitted",
            json!({
                "verdict": verdict,
                "head": expected_head,
                "comments": comments.len(),
            }),
        ),
        ForgePrWrite::ResolveThread {
            thread_id,
            resolved,
        } => (
            if *resolved {
                "thread.resolved"
            } else {
                "thread.reopened"
            },
            json!({"thread": thread_id}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use rein_protocol::{
        ForgeAccount, ForgeCredentialSource, ForgeKind, ForgePrSubject, ForgeTextEdit,
    };
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const COMMENT: &str = "/api/v3/repos/acme/widget/issues/comments/5";

    /// A service with two connected accounts on a fake GitHub whose PR #42 has
    /// the comment 5, "Old".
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
            .and(path(COMMENT))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 5,
                "body": "Old",
                "issue_url": format!("{}/api/v3/repos/acme/widget/issues/42", server.uri()),
            })))
            .mount(&server)
            .await;
        for id in ["acct", "other"] {
            // Handed in as a ready client, so no test token reaches the
            // keychain.
            let client = rein_forge::GitHubClient::new(&server.uri(), &format!("tok-{id}"), 600)
                .expect("client");
            service
                .clients
                .write()
                .unwrap()
                .insert(id.into(), Arc::new(client));
            service
                .insert_account(ForgeAccount {
                    account_id: id.into(),
                    forge: ForgeKind::GitHub,
                    base_url: server.uri(),
                    username: Some(id.into()),
                    display_name: None,
                    scopes: Vec::new(),
                    source: ForgeCredentialSource::Pat,
                    created_at: Utc::now(),
                })
                .expect("insert account");
        }
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        (data, service, server, repo)
    }

    fn edit(before: &str) -> ForgePrWrite {
        ForgePrWrite::EditComment {
            subject: ForgePrSubject::Comment {
                comment_id: "5".into(),
            },
            text: ForgeTextEdit {
                before: before.into(),
                after: "A private word".into(),
            },
        }
    }

    #[tokio::test]
    async fn a_write_uses_the_named_account_and_is_audited_without_its_text() {
        let (data, service, server, repo) = service().await;
        Mock::given(method("PATCH"))
            .and(path(COMMENT))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer tok-other",
            ))
            .and(body_json(json!({"body": "A private word"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 5})))
            .expect(1)
            .mount(&server)
            .await;
        let audit = || {
            std::fs::read_to_string(data.path().join(super::super::AUDIT_FILE)).unwrap_or_default()
        };

        service
            .write_pr(None, &repo, 42, &edit("Old"))
            .await
            .expect_err("two accounts match, so one has to be named");
        service
            .write_pr(Some("other"), &repo, 42, &edit("Older"))
            .await
            .expect_err("the comment has changed since");
        assert_eq!(audit(), "", "a refused write is no write");

        let written = service
            .write_pr(Some("other"), &repo, 42, &edit("Old"))
            .await
            .expect("saved");
        assert!(written.changed);
        let audit = audit();
        let entry: Value = serde_json::from_str(audit.trim()).expect("one line");
        assert_eq!(entry["action"], "comment.edited");
        assert_eq!(entry["account"], "other");
        assert_eq!(entry["metadata"]["subject"]["comment_id"], "5");
        assert!(!audit.contains("private word"), "{audit}");
    }
}
