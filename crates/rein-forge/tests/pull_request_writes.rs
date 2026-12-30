//! Pull request edits, reviews, merges and CI logs against a fake GitHub.
//!
//! The guards are the point: a stale head, a foreign review thread or a
//! blocked merge must send no write at all.

use rein_forge::pulls::{
    MergeMethod, MergeRequest, NewReview, PrEdit, ReviewLineComment, ReviewVerdict,
};
use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient};
use rein_protocol::{ForgeDiffSide, ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const OTHER: &str = "0000000000000000000000000000000000000000";
const BASE: &str = "/api/v3/repos/acme/widget";

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn github(server: &MockServer) -> (GitHubClient, ForgeRepoRef) {
    (
        GitHubClient::new(&server.uri(), "tok-test", 600).expect("client"),
        repo(ForgeKind::GitHub, &server.uri()),
    )
}

fn pull(extra: Value) -> Value {
    let mut pull = json!({
        "number": 42,
        "title": "Fix the widget",
        "state": "open",
        "merged": false,
        "draft": false,
        "mergeable_state": "clean",
        "user": {"login": "alice"},
        "head": {"ref": "fix", "sha": HEAD},
        "base": {"ref": "main", "sha": OTHER},
        "created_at": "2026-11-12T09:00:00Z",
        "updated_at": "2026-11-12T10:00:00Z",
    });
    for (key, value) in extra.as_object().expect("object") {
        pull[key] = value.clone();
    }
    pull
}

async fn mount(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn server_with(extra: Value) -> MockServer {
    let server = MockServer::start().await;
    mount(&server, "GET", &format!("{BASE}/pulls/42"), ok(pull(extra))).await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/pulls/42/reviews"),
        ok(json!([])),
    )
    .await;
    server
}

/// The requests that could have changed something.
async fn writes(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .count()
}

fn merge(expected: &str, method: Option<MergeMethod>) -> MergeRequest {
    MergeRequest {
        expected_head: expected.into(),
        method,
        title: None,
        message: None,
    }
}

fn approval(expected: Option<&str>) -> NewReview {
    NewReview {
        verdict: ReviewVerdict::Approve,
        body: String::new(),
        comments: Vec::new(),
        expected_head: expected.map(Into::into),
    }
}

#[tokio::test]
async fn an_edit_sends_only_the_changed_fields() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path(format!("{BASE}/pulls/42")))
        .and(body_json(json!({"title": "Better"})))
        .respond_with(ok(pull(json!({"title": "Better"}))))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = github(&server);
    let edit = PrEdit {
        title: Some("Better".into()),
        body: None,
    };
    let pr = client.update_pr(&repo, 42, &edit).await.expect("edit");
    assert_eq!(pr.summary.title, "Better");
    assert!(matches!(
        client.update_pr(&repo, 42, &PrEdit::default()).await,
        Err(ForgeError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn an_approval_needs_the_current_head() {
    let server = server_with(json!({})).await;
    let (client, repo) = github(&server);
    assert!(matches!(
        client.submit_review(&repo, 42, &approval(None)).await,
        Err(ForgeError::InvalidRequest(_))
    ));
    assert!(matches!(
        client
            .submit_review(&repo, 42, &approval(Some(OTHER)))
            .await,
        Err(ForgeError::Conflict(_))
    ));
    assert_eq!(writes(&server).await, 0);
}

#[tokio::test]
async fn a_review_is_pinned_to_the_commit_and_keeps_its_line_comments() {
    let server = server_with(json!({})).await;
    Mock::given(method("POST"))
        .and(path(format!("{BASE}/pulls/42/reviews")))
        .and(body_json(json!({
            "commit_id": HEAD,
            "event": "REQUEST_CHANGES",
            "body": "Two things.",
            "comments": [
                {"path": "a.rs", "line": 9, "side": "RIGHT", "body": "here",
                 "start_line": 7, "start_side": "RIGHT"},
                {"path": "b.rs", "line": 2, "side": "LEFT", "body": "there"}
            ]
        })))
        .respond_with(ok(
            json!({"id": 77, "html_url": "https://example.test/review"}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = github(&server);
    let comment = |path: &str, line, start_line, side, body: &str| ReviewLineComment {
        path: path.into(),
        line,
        start_line,
        side,
        body: body.into(),
    };
    let submitted = client
        .submit_review(
            &repo,
            42,
            &NewReview {
                verdict: ReviewVerdict::RequestChanges,
                body: "Two things.".into(),
                comments: vec![
                    comment("a.rs", 9, Some(7), ForgeDiffSide::Right, "here"),
                    comment("b.rs", 2, None, ForgeDiffSide::Left, "there"),
                ],
                expected_head: Some(HEAD.into()),
            },
        )
        .await
        .expect("review");
    assert_eq!(submitted.review_id, "77");
    assert_eq!(submitted.head_sha, HEAD);
}

#[tokio::test]
async fn a_missing_review_confirmation_advises_reading_before_retry() {
    let server = server_with(json!({})).await;
    mount(
        &server,
        "POST",
        &format!("{BASE}/pulls/42/reviews"),
        ok(json!({})),
    )
    .await;
    let (client, repo) = github(&server);
    let error = client
        .submit_review(&repo, 42, &approval(Some(HEAD)))
        .await
        .expect_err("unconfirmed");
    assert!(
        error.to_string().contains("Read the pull request"),
        "{error}"
    );
    assert_eq!(writes(&server).await, 1);
}

#[tokio::test]
async fn a_refused_review_says_which_line_was_wrong() {
    let server = server_with(json!({})).await;
    mount(
        &server,
        "POST",
        &format!("{BASE}/pulls/42/reviews"),
        ResponseTemplate::new(422).set_body_json(json!({
            "message": "Unprocessable Entity",
            "errors": ["Line could not be resolved"]
        })),
    )
    .await;
    let (client, repo) = github(&server);
    let error = client
        .submit_review(&repo, 42, &approval(Some(HEAD)))
        .await
        .expect_err("refused");
    assert!(
        error.to_string().contains("Line could not be resolved"),
        "{error}"
    );
}

/// Answers the thread lookup with a thread of `owner` in PR node `PR_42`.
async fn thread_server(owner: &str, resolved: bool) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_string_contains("PullRequestReviewThread"))
        .respond_with(ok(json!({"data": {
            "repository": {"pullRequest": {"id": "PR_42"}},
            "node": {"isResolved": resolved, "pullRequest": {"id": owner}}
        }})))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_thread_is_resolved_and_reopened() {
    for resolved in [true, false] {
        let server = thread_server("PR_42", !resolved).await;
        let field = if resolved {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains(format!("{{ {field}(")))
            .respond_with(ok(
                json!({"data": {field: {"thread": {"isResolved": resolved}}}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let (client, repo) = github(&server);
        assert!(
            client
                .set_thread_resolved(&repo, 42, "T1", resolved)
                .await
                .expect("changed")
        );
    }
}

#[tokio::test]
async fn a_thread_of_another_pull_request_is_left_alone() {
    let server = thread_server("PR_elsewhere", false).await;
    let (client, repo) = github(&server);
    assert!(matches!(
        client.set_thread_resolved(&repo, 42, "T1", true).await,
        Err(ForgeError::NotFound(_))
    ));
    assert_eq!(writes(&server).await, 1, "only the lookup");

    let server = thread_server("PR_42", true).await;
    let (client, repo) = github(&server);
    assert!(
        !client
            .set_thread_resolved(&repo, 42, "T1", true)
            .await
            .expect("already resolved")
    );
    assert_eq!(writes(&server).await, 1, "only the lookup");
}

#[tokio::test]
async fn a_merge_sends_the_expected_head() {
    let server = server_with(json!({})).await;
    Mock::given(method("PUT"))
        .and(path(format!("{BASE}/pulls/42/merge")))
        .and(body_json(json!({"sha": HEAD, "merge_method": "squash"})))
        .respond_with(ok(json!({"merged": true, "sha": "abc"})))
        .expect(1)
        .mount(&server)
        .await;
    // The only method the repository allows is used without asking.
    mount(
        &server,
        "GET",
        BASE,
        ok(json!({
            "allow_merge_commit": false, "allow_squash_merge": true, "allow_rebase_merge": false
        })),
    )
    .await;
    let (client, repo) = github(&server);
    let outcome = client
        .merge_pr(&repo, 42, &merge(HEAD, None))
        .await
        .expect("merge");
    assert_eq!(outcome.merge_sha.as_deref(), Some("abc"));
    assert_eq!(outcome.method, MergeMethod::Squash);
}

#[tokio::test]
async fn a_merge_that_should_not_happen_is_never_sent() {
    for (what, extra, expected) in [
        ("moved head", json!({}), OTHER),
        ("short head", json!({}), "9f2c1d0"),
        ("merged", json!({"merged": true, "state": "closed"}), HEAD),
        ("closed", json!({"state": "closed"}), HEAD),
        ("draft", json!({"draft": true}), HEAD),
        ("conflict", json!({"mergeable_state": "dirty"}), HEAD),
        ("behind", json!({"mergeable_state": "behind"}), HEAD),
        (
            "unfinished checks",
            json!({"mergeable_state": "unstable"}),
            HEAD,
        ),
        ("blocked", json!({"mergeable_state": "blocked"}), HEAD),
        ("new state", json!({"mergeable_state": "novel"}), HEAD),
    ] {
        let server = server_with(extra).await;
        let (client, repo) = github(&server);
        let result = client
            .merge_pr(&repo, 42, &merge(expected, Some(MergeMethod::Merge)))
            .await;
        assert!(
            matches!(
                result,
                Err(ForgeError::Conflict(_) | ForgeError::InvalidRequest(_))
            ),
            "{what}: {result:?}"
        );
        assert_eq!(writes(&server).await, 0, "{what}");
    }
}

#[tokio::test]
async fn a_merge_with_a_choice_of_methods_asks_for_one() {
    let server = server_with(json!({})).await;
    mount(
        &server,
        "GET",
        BASE,
        ok(json!({
            "allow_merge_commit": true, "allow_squash_merge": true, "allow_rebase_merge": false
        })),
    )
    .await;
    let (client, repo) = github(&server);
    let error = client
        .merge_pr(&repo, 42, &merge(HEAD, None))
        .await
        .expect_err("ambiguous");
    assert!(error.to_string().contains("merge, squash"), "{error}");
    assert_eq!(writes(&server).await, 0);
}

/// A push that lands after the read is caught by GitHub, which gets the SHA.
#[tokio::test]
async fn a_push_during_the_merge_is_reported_as_nothing_merged() {
    let server = server_with(json!({})).await;
    mount(
        &server,
        "PUT",
        &format!("{BASE}/pulls/42/merge"),
        ResponseTemplate::new(409).set_body_json(
            json!({"message": "Head branch was modified. Review and try the merge again."}),
        ),
    )
    .await;
    let (client, repo) = github(&server);
    let error = client
        .merge_pr(&repo, 42, &merge(HEAD, Some(MergeMethod::Merge)))
        .await
        .expect_err("raced");
    assert!(matches!(&error, ForgeError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains("nothing was merged"), "{error}");
}

#[tokio::test]
async fn a_lost_merge_answer_is_checked_before_it_is_reported() {
    // GitHub merged, then failed to answer.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/pulls/42/reviews"),
        ok(json!([])),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{BASE}/pulls/42")))
        .respond_with(ok(pull(json!({}))))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/pulls/42"),
        ok(pull(json!({
            "merged": true, "state": "closed", "merge_commit_sha": "abc"
        }))),
    )
    .await;
    let merge_route = format!("{BASE}/pulls/42/merge");
    mount(&server, "PUT", &merge_route, ResponseTemplate::new(502)).await;
    let (client, repo) = github(&server);
    let request = merge(HEAD, Some(MergeMethod::Merge));
    let outcome = client.merge_pr(&repo, 42, &request).await.expect("merged");
    assert_eq!(outcome.merge_sha.as_deref(), Some("abc"));

    // GitHub failed and did not merge.
    let server = server_with(json!({})).await;
    mount(&server, "PUT", &merge_route, ResponseTemplate::new(502)).await;
    let (client, repo) = github(&server);
    let error = client
        .merge_pr(&repo, 42, &request)
        .await
        .expect_err("unconfirmed");
    assert!(error.to_string().contains("not confirmed"), "{error}");
}

#[tokio::test]
async fn ci_jobs_separate_actions_from_other_services() {
    let server = server_with(json!({})).await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/commits/{HEAD}/check-runs"),
        ok(json!({"total_count": 1, "check_runs": [{
            "id": 1002, "name": "test", "status": "completed", "conclusion": "failure",
            "app": {"slug": "github-actions"},
            "details_url": "https://github.com/acme/widget/actions/runs/501/job/1002"
        }]})),
    )
    .await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/commits/{HEAD}/status"),
        ok(json!({"total_count": 1, "statuses": [
            {"context": "deploy", "state": "failure", "target_url": "https://ci.example/1"}
        ]})),
    )
    .await;
    let (client, repo) = github(&server);
    let jobs = client.ci_jobs(&repo, 42).await.expect("jobs");
    assert_eq!(jobs.head_sha, HEAD);
    assert_eq!(jobs.jobs[0].job_id.as_deref(), Some("1002"));
    assert!(jobs.jobs[0].status.is_failure());
    assert_eq!(jobs.jobs[1].job_id, None);
}

/// The log lives on another host behind a signed link. The account's token
/// must not follow it there.
#[tokio::test]
async fn a_job_log_is_downloaded_without_the_token() {
    let storage = MockServer::start().await;
    mount(
        &storage,
        "GET",
        "/log",
        ResponseTemplate::new(200).set_body_string("first\nsecond\nthird\n"),
    )
    .await;
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/actions/jobs/1002/logs"),
        ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/log?sig=secret", storage.uri()).as_str(),
        ),
    )
    .await;
    let (client, repo) = github(&server);
    let log = client.ci_job_log(&repo, "1002", 1024).await.expect("log");
    assert_eq!(log.text, "first\nsecond\nthird\n");
    assert!(!log.truncated);
    // Cut at a whole line, from the end.
    let log = client.ci_job_log(&repo, "1002", 8).await.expect("tail");
    assert_eq!(log.text, "third\n");
    assert!(log.truncated);
    let requests = storage.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn a_missing_log_or_refused_download_never_shows_the_signed_link() {
    let storage = MockServer::start().await;
    mount(&storage, "GET", "/log", ResponseTemplate::new(403)).await;
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/actions/jobs/1/logs"),
        ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/log?sig=secret", storage.uri()).as_str(),
        ),
    )
    .await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/actions/jobs/2/logs"),
        ResponseTemplate::new(410),
    )
    .await;
    let (client, repo) = github(&server);
    let refused = client
        .ci_job_log(&repo, "1", 1024)
        .await
        .expect_err("refused");
    assert!(!refused.to_string().contains("secret"), "{refused}");
    assert!(matches!(
        client.ci_job_log(&repo, "2", 1024).await,
        Err(ForgeError::NotFound(_))
    ));
    assert!(matches!(
        client.ci_job_log(&repo, "../1", 1024).await,
        Err(ForgeError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn another_forge_refuses_clearly_and_sends_nothing() {
    let server = MockServer::start().await;
    let client = GitLabClient::new(&server.uri(), "tok-test", 600).expect("client");
    let repo = repo(ForgeKind::GitLab, &server.uri());
    let edit = PrEdit {
        title: Some("Better".into()),
        body: None,
    };
    let refusals = [
        client.update_pr(&repo, 7, &edit).await.map(drop),
        client
            .set_thread_resolved(&repo, 7, "T1", true)
            .await
            .map(drop),
        client
            .submit_review(&repo, 7, &approval(Some(HEAD)))
            .await
            .map(drop),
        client
            .merge_pr(&repo, 7, &merge(HEAD, None))
            .await
            .map(drop),
        client.ci_jobs(&repo, 7).await.map(drop),
        client.ci_job_log(&repo, "1", 1024).await.map(drop),
    ];
    for refusal in refusals {
        let Err(ForgeError::Unsupported(message)) = &refusal else {
            panic!("expected an unsupported error, got {refusal:?}");
        };
        assert!(message.contains("GitLab"), "{message}");
    }
    assert!(
        server
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn unreadable_reviews_prevent_a_merge_even_when_github_reports_clean() {
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        &format!("{BASE}/pulls/42"),
        ok(pull(json!({}))),
    )
    .await;
    let (client, repo) = github(&server);
    let error = client
        .merge_pr(&repo, 42, &merge(HEAD, Some(MergeMethod::Squash)))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reviews"), "{error}");
    assert_eq!(writes(&server).await, 0);
}
