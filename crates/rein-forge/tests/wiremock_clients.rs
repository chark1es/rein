//! Wiremock tests for the three forge API shapes.
//!
//! Fixtures are trimmed but realistic: field names, nesting and nulls match the
//! provider responses the clients parse. The live tests at the bottom are
//! ignored by default and gated on environment variables; `scripts/test-forges.sh`
//! runs them against Docker when the user asks.

use rein_forge::{
    Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient, pr_context_for_agent,
};
use rein_protocol::{ForgeDiffSide, ForgeKind, ForgePrFilter, ForgePrState, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn json_body(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

// ---------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------

#[tokio::test]
async fn github_reads_rest_and_graphql_into_normalised_types() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v3/user"))
        .respond_with(
            json_body(json!({"login": "alice", "name": "Alice Example", "id": 1}))
                .insert_header("x-oauth-scopes", "repo, read:user"),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .and(query_param("state", "open"))
        .respond_with(json_body(json!([github_pr_summary()])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .respond_with(json_body(github_pr_detail()))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/reviews"))
        .respond_with(json_body(json!([{
            "id": 7,
            "user": {"login": "bob"},
            "state": "CHANGES_REQUESTED",
            "submitted_at": "2024-05-01T12:00:00Z",
            "body": "Please add a test."
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/files"))
        .respond_with(json_body(json!([{
            "filename": "src/lib.rs",
            "previous_filename": "src/old.rs",
            "status": "renamed",
            "additions": 12,
            "deletions": 3,
            "changes": 15,
            "patch": "@@ -1,2 +1,2 @@\n-old\n+new"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/issues/42/comments"))
        .respond_with(json_body(json!([{
            "id": 9001,
            "user": {"login": "carol"},
            "body": "Looks good overall.",
            "created_at": "2024-05-01T10:00:00Z",
            "updated_at": null,
            "html_url": "https://github.com/acme/widget/pull/42#issuecomment-9001"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/comments"))
        .respond_with(json_body(json!([{
            "id": 1001,
            "user": {"login": "bob"},
            "body": "This can panic.",
            "path": "src/lib.rs",
            "line": 12,
            "original_line": 12,
            "side": "RIGHT",
            "in_reply_to_id": null,
            "created_at": "2024-05-01T11:00:00Z",
            "html_url": "https://github.com/acme/widget/pull/42#discussion_r1001"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(json_body(json!({
            "data": {"repository": {"pullRequest": {"reviewThreads": {
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "nodes": [{
                    "id": "PRRT_1",
                    "isResolved": false,
                    "isOutdated": false,
                    "path": "src/lib.rs",
                    "line": 12,
                    "originalLine": 12,
                    "diffSide": "RIGHT",
                    "comments": {"pageInfo": {"hasNextPage": false}, "nodes": [{
                        "id": "PRRC_1",
                        "databaseId": 1001,
                        "body": "This can panic.",
                        "createdAt": "2024-05-01T11:00:00Z",
                        "updatedAt": null,
                        "url": "https://github.com/acme/widget/pull/42#discussion_r1001",
                        "author": {"login": "bob"},
                        "replyTo": null
                    }]}
                }]
            }}}}
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/commits/abc123/check-runs"))
        .respond_with(json_body(json!({
            "total_count": 1,
            "check_runs": [{
                "name": "ci/test",
                "status": "completed",
                "conclusion": "success",
                "details_url": "https://github.com/acme/widget/actions/runs/1",
                "output": {"title": "all tests passed", "summary": ""},
                "started_at": "2024-05-01T10:00:00Z",
                "completed_at": "2024-05-01T10:05:00Z"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/commits/abc123/status"))
        .respond_with(json_body(json!({
            "state": "failure",
            "total_count": 1,
            "statuses": [{
                "context": "ci/lint",
                "state": "failure",
                "target_url": "https://ci.example.test/1",
                "description": "lint failed",
                "created_at": "2024-05-01T10:00:00Z",
                "updated_at": "2024-05-01T10:01:00Z"
            }]
        })))
        .mount(&server)
        .await;

    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());

    let viewer = client.viewer().await.unwrap();
    assert_eq!(viewer.login, "alice");
    assert_eq!(viewer.display_name.as_deref(), Some("Alice Example"));
    assert_eq!(viewer.scopes, vec!["repo", "read:user"]);

    let page = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    assert_eq!(page.page, 1);
    assert_eq!(page.prs.len(), 1);
    assert_eq!(page.prs[0].number, 42);
    assert_eq!(page.prs[0].state, ForgePrState::Open);

    let pr = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(pr.summary.title, "Fix the widget");
    assert_eq!(pr.additions, 12);
    assert_eq!(pr.changed_files, 2);
    assert_eq!(pr.reviewers.len(), 1);
    assert_eq!(pr.reviewers[0].author, "bob");

    let diff = client.get_diff(&repo, 42, 1, 30).await.unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "src/lib.rs");
    assert_eq!(diff.files[0].previous_path.as_deref(), Some("src/old.rs"));

    let comments = client.list_comments(&repo, 42).await.unwrap();
    assert_eq!(comments.comments.len(), 1);
    assert_eq!(comments.comments[0].author, "carol");
    assert_eq!(comments.threads.len(), 1);
    assert_eq!(comments.threads[0].thread_id, "PRRT_1");
    assert_eq!(comments.threads[0].comments[0].side, ForgeDiffSide::Right);
    assert_eq!(comments.reviews.len(), 1);

    let checks = client.list_checks(&repo, 42).await.unwrap();
    assert_eq!(checks.head_sha, "abc123");
    assert_eq!(checks.total, 2);
    assert_eq!(checks.passed, 1);
    assert_eq!(checks.failed, 1);
    assert_eq!(checks.state, rein_protocol::ForgeChecksState::Failing);
}

/// One PR of the row query's answer.
fn github_row(decision: Value, verdicts: &[&str], rollup: Value) -> Value {
    json!({
        "headRefName": "alice/fix",
        "headRefOid": "abc123",
        "baseRefName": "main",
        "reviewDecision": decision,
        "latestOpinionatedReviews": {
            "pageInfo":{"hasNextPage":false},
            "nodes": verdicts.iter().map(|state| json!({"state": state})).collect::<Vec<_>>()
        },
        "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]}
    })
}

#[tokio::test]
async fn github_list_rows_say_how_review_and_checks_stand() {
    use rein_protocol::{ForgeChecksState, ForgeReviewState};
    let server = MockServer::start().await;
    let numbers = [42, 43, 44, 45];
    let rows: Vec<Value> = numbers
        .iter()
        .map(|number| {
            let mut row = github_pr_summary();
            row["number"] = json!(number);
            row
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(json_body(json!(rows)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(json_body(json!({"data": {"repository": {
            "p42": github_row(json!("APPROVED"), &[], json!({"state": "SUCCESS"})),
            "p43": github_row(json!("CHANGES_REQUESTED"), &["APPROVED"], json!({"state": "FAILURE"})),
            // No rule asks for a review here, so GitHub decides nothing.
            "p44": github_row(Value::Null, &["APPROVED"], json!({"state": "EXPECTED"})),
            "p45": github_row(json!("REVIEW_REQUIRED"), &[], Value::Null),
        }}})))
        .expect(1)
        .mount(&server)
        .await;

    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let page = client
        .list_prs(
            &repo(ForgeKind::GitHub, &server.uri()),
            &ForgePrFilter::Open,
            1,
        )
        .await
        .unwrap();
    let states: Vec<_> = page
        .prs
        .iter()
        .map(|pr| (pr.number, pr.review, pr.checks))
        .collect();
    assert_eq!(
        states,
        [
            (42, ForgeReviewState::Approved, ForgeChecksState::Passing),
            (
                43,
                ForgeReviewState::ChangesRequested,
                ForgeChecksState::Failing
            ),
            (44, ForgeReviewState::Approved, ForgeChecksState::Pending),
            (45, ForgeReviewState::Pending, ForgeChecksState::Unknown),
        ]
    );
    server.verify().await;
}

#[tokio::test]
async fn github_search_rows_get_their_branches() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/search/issues"))
        .respond_with(json_body(json!({"total_count": 1, "items": [{
            "number": 42,
            "title": "Fix the widget",
            "state": "open",
            "user": {"login": "alice"},
            "updated_at": "2024-05-01T12:00:00Z",
            "pull_request": {"html_url": "https://github.com/acme/widget/pull/42"}
        }]})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(json_body(json!({"data": {"repository": {
            "p42": github_row(json!("APPROVED"), &[], json!({"state": "SUCCESS"})),
        }}})))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let page = client
        .list_prs(
            &repo(ForgeKind::GitHub, &server.uri()),
            &ForgePrFilter::Mine,
            1,
        )
        .await
        .unwrap();
    assert_eq!(page.prs[0].head_branch, "alice/fix");
    assert_eq!(page.prs[0].base_branch, "main");
    assert_eq!(page.prs[0].head_sha.as_deref(), Some("abc123"));
}

#[tokio::test]
async fn github_list_survives_a_refused_row_query() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(json_body(json!([github_pr_summary()])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": "Forbidden"})))
        .expect(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let page = client
        .list_prs(
            &repo(ForgeKind::GitHub, &server.uri()),
            &ForgePrFilter::Open,
            1,
        )
        .await
        .unwrap();
    assert_eq!(page.prs.len(), 1);
    assert_eq!(page.prs[0].head_branch, "alice/fix");
    assert_eq!(page.prs[0].checks, rein_protocol::ForgeChecksState::Unknown);
    assert_eq!(page.prs[0].reviews_incomplete, Some(true));
    server.verify().await;
}

/// The rows are known once REST answered. A GraphQL quota that is used up, or
/// a slow answer, must not hold them back until the app gives up.
#[tokio::test]
async fn github_list_does_not_wait_for_a_slow_row_query() {
    let rows = json!({"data": {"repository": {}}});
    let reset = (chrono::Utc::now().timestamp() + 50).to_string();
    for (response, reads) in [
        (
            json_body(rows.clone())
                .insert_header("x-ratelimit-resource", "graphql")
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", reset.as_str()),
            // The first read learns that the quota is gone.
            2,
        ),
        (
            json_body(rows).set_delay(std::time::Duration::from_secs(20)),
            1,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(json_body(json!([github_pr_summary()])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
        for _ in 0..reads {
            let started = std::time::Instant::now();
            let page = client
                .list_prs(
                    &repo(ForgeKind::GitHub, &server.uri()),
                    &ForgePrFilter::Open,
                    1,
                )
                .await
                .unwrap();
            assert_eq!(page.prs.len(), 1);
            assert!(started.elapsed() < std::time::Duration::from_secs(8));
        }
        server.verify().await;
    }
}

/// The same for what the detail adds to a pull request already read.
#[tokio::test]
async fn github_detail_does_not_wait_for_slow_reviews() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .respond_with(json_body(github_pr_detail()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/reviews"))
        .respond_with(json_body(json!([])).set_delay(std::time::Duration::from_secs(20)))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let started = std::time::Instant::now();
    let pr = client
        .get_pr(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(pr.summary.number, 42);
    assert_eq!(pr.summary.reviews_incomplete, Some(true));
    assert!(started.elapsed() < std::time::Duration::from_secs(8));
}

/// A 200 that is no list says nothing about the comments.
#[tokio::test]
async fn a_github_answer_that_is_no_list_fails_the_comment_read() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(json!({"message": "try again"})))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let error = client
        .list_comments(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Parse(_)), "{error:?}");
}

/// A reviewer who asked for changes and then approved is one approving
/// reviewer in the detail; the comment page keeps both reviews.
#[tokio::test]
async fn github_detail_keeps_each_reviewers_latest_verdict() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .respond_with(json_body(github_pr_detail()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/reviews"))
        .respond_with(json_body(json!([
            {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED", "submitted_at": "2024-05-01T12:00:00Z"},
            {"user": {"login": "bob"}, "state": "APPROVED", "submitted_at": "2024-05-02T12:00:00Z"},
            {"user": {"login": "bob"}, "state": "COMMENTED", "submitted_at": "2024-05-03T12:00:00Z"}
        ])))
        .mount(&server)
        .await;
    for list in ["issues/42/comments", "pulls/42/comments"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v3/repos/acme/widget/{list}")))
            .respond_with(json_body(json!([])))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(json_body(json!({
            "data": {"repository": {"pullRequest": {"reviewThreads": {
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "nodes": [{
                    "id": "PRRT_1", "isResolved": false, "isOutdated": false,
                    "path": "src/lib.rs", "line": 12, "originalLine": 12, "diffSide": "RIGHT",
                    "comments": {"pageInfo": {"hasNextPage": false}, "nodes": [{
                        "id": "PRRC_1", "databaseId": 1001, "body": "Nit.",
                        "createdAt": "2024-05-01T11:00:00Z",
                        "author": {"__typename": "Bot", "login": "reviewer"},
                        "replyTo": null
                    }]}
                }]
            }}}}
        })))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());

    let pr = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(pr.reviewers.len(), 1);
    assert_eq!(pr.summary.reviews_incomplete, None);
    assert_eq!(pr.summary.review, rein_protocol::ForgeReviewState::Approved);

    let page = client.list_comments(&repo, 42).await.unwrap();
    assert_eq!(page.reviews.len(), 3, "the history stays whole");
    assert_eq!(
        page.threads[0].comments[0].author, "reviewer[bot]",
        "GraphQL and REST name an app the same way"
    );
}

#[tokio::test]
async fn github_etag_revalidation_serves_the_cached_body() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(json_body(json!([github_pr_summary()])).insert_header("etag", "\"v1\""))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .and(header("if-none-match", "\"v1\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;

    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    let first = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    let second = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    assert_eq!(first.prs.len(), 1);
    assert_eq!(second.prs.len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn github_pr_read_reports_a_merge_refreshed_by_another_reader() {
    let server = MockServer::start().await;

    // Conditional mocks are registered first: wiremock keeps registration
    // order when two mocks have the same priority, and all of them match the
    // path. Order: another reader's refresh (v1 -> merged, v2), then the
    // watch's next poll (v2 -> 304), then the unconditional first read.
    let mut merged = github_pr_detail();
    merged["merged_at"] = json!("2024-05-02T00:00:00Z");
    merged["merged"] = json!(true);
    merged["state"] = json!("closed");
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .and(header("if-none-match", "\"v1\""))
        .respond_with(json_body(merged).insert_header("etag", "\"v2\""))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .and(header("if-none-match", "\"v2\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .respond_with(json_body(github_pr_detail()).insert_header("etag", "\"v1\""))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/reviews"))
        .respond_with(json_body(json!([])))
        .mount(&server)
        .await;

    let client = GitHubClient::new(&server.uri(), "test-token", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());

    // The watch's first read takes the open snapshot and caches its ETag.
    let first = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(first.summary.state, ForgePrState::Open);

    // Another reader (the checks poll, the badge, the PR page) reads after the
    // merge and refreshes the shared account cache to the merged body.
    let refreshed = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(refreshed.summary.state, ForgePrState::Merged);

    // The watch's next read gets a 304 for v2. Its snapshot must be built
    // from the cached body the server just validated (merged), not from the
    // watch's own earlier snapshot (open).
    let polled = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(polled.summary.state, ForgePrState::Merged);
    server.verify().await;
}

#[tokio::test]
async fn github_rate_limit_surfaces_retry_after() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "42")
                .insert_header("x-ratelimit-remaining", "0"),
        )
        .mount(&server)
        .await;

    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    match client.list_prs(&repo, &ForgePrFilter::Open, 1).await {
        Err(ForgeError::RateLimited {
            retry_after_secs, ..
        }) => assert_eq!(retry_after_secs, Some(42)),
        other => panic!("expected a rate limit error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// GitLab
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gitlab_reads_merge_requests_discussions_and_jobs() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(json_body(json!({
            "id": 9,
            "username": "alice",
            "name": "Alice Example",
            "state": "active"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests$"))
        .respond_with(json_body(json!([gitlab_mr()])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
        .respond_with(json_body(gitlab_mr_detail()))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/changes$",
        ))
        .respond_with(json_body(json!({
            "changes": [{
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "new_file": false,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -1,2 +1,2 @@\n-old\n+new\n+more"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/diffs$",
        ))
        .respond_with(json_body(json!([{
            "old_path": "src/lib.rs",
            "new_path": "src/lib.rs",
            "new_file": false,
            "renamed_file": false,
            "deleted_file": false,
            "diff": "@@ -1,2 +1,2 @@\n-old\n+new\n+more"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/discussions$",
        ))
        .respond_with(json_body(json!([{
            "id": "disc-1",
            "notes": [{
                "id": 3001,
                "author": {"username": "bob"},
                "body": "Needs a null check.",
                "created_at": "2024-05-01T11:00:00Z",
                "system": false,
                "position": {"new_path": "src/lib.rs", "new_line": 12}
            }]
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines$"))
        .respond_with(json_body(json!([])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/900/jobs$"))
        .respond_with(json_body(json!([{
            "id": 1,
            "name": "test",
            "stage": "test",
            "status": "failed",
            "web_url": "https://gitlab.com/acme/widget/-/jobs/1",
            "failure_reason": "script_failure",
            "started_at": "2024-05-01T10:00:00Z",
            "finished_at": "2024-05-01T10:02:00Z",
            "duration": 120.0
        }])))
        .mount(&server)
        .await;

    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let repo = repo(ForgeKind::GitLab, &server.uri());

    let viewer = client.viewer().await.unwrap();
    assert_eq!(viewer.login, "alice");
    assert_eq!(viewer.scopes, vec!["active"]);

    let page = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    assert_eq!(page.prs.len(), 1);
    assert_eq!(page.prs[0].number, 7);
    assert_eq!(page.prs[0].author, "alice");

    let pr = client.get_pr(&repo, 7).await.unwrap();
    assert_eq!(pr.summary.head_branch, "alice/fix");
    assert_eq!(pr.additions, 2);
    assert_eq!(pr.deletions, 1);
    assert_eq!(pr.changed_files, 1);
    assert!(
        pr.line_counts_known,
        "get_pr sums the changes, so the totals are real"
    );
    assert_eq!(pr.reviewers[0].author, "bob");

    let diff = client.get_diff(&repo, 7, 1, 30).await.unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].additions, 2);

    let comments = client.list_comments(&repo, 7).await.unwrap();
    assert_eq!(comments.threads.len(), 1);
    assert_eq!(comments.threads[0].thread_id, "disc-1");
    assert_eq!(comments.threads[0].line, Some(12));

    let checks = client.list_checks(&repo, 7).await.unwrap();
    assert_eq!(checks.head_sha, "abc123");
    assert_eq!(checks.failed, 1);
    assert_eq!(checks.total, 1);

    let context = pr_context_for_agent(&pr, &[], &checks);
    assert!(
        context.contains("Diff: +2 −1 across 1 file"),
        "the agent handoff carries the summed totals:\n{context}"
    );
}

#[tokio::test]
async fn gitlab_truncated_changes_leave_line_totals_unknown() {
    // `overflow: true` means GitLab cut the changes list off. A partial sum
    // would be a wrong number, so the handoff says the totals are unknown.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
        .respond_with(json_body(gitlab_mr_detail()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/changes$",
        ))
        .respond_with(json_body(json!({
            "overflow": true,
            "changes": [{
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "new_file": false,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -1 +1 @@\n-old\n+new"
            }]
        })))
        .mount(&server)
        .await;

    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let repo = repo(ForgeKind::GitLab, &server.uri());
    let pr = client.get_pr(&repo, 7).await.unwrap();
    assert!(
        !pr.line_counts_known,
        "a truncated changes list cannot report line totals"
    );
    let context = pr_context_for_agent(&pr, &[], &client.list_checks(&repo, 7).await.unwrap());
    assert!(
        context.contains("additions and deletions unknown"),
        "{context}"
    );
}

#[tokio::test]
async fn gitlab_counts_content_lines_that_begin_with_diff_markers() {
    // `---old` is the removal of a line whose text is `--old`, and `+++new` is
    // the addition of `+new`; only the file header before the first hunk is a
    // marker, so both are counted.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
        .respond_with(json_body(gitlab_mr_detail()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/changes$",
        ))
        .respond_with(json_body(json!({
            "overflow": false,
            "changes": [{
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "new_file": false,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -1,2 +1,2 @@\n---old\n+++new"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines$"))
        .respond_with(json_body(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/900/jobs$"))
        .respond_with(json_body(json!([{
            "id": 1,
            "name": "test",
            "stage": "test",
            "status": "success",
            "web_url": "https://gitlab.com/acme/widget/-/jobs/1"
        }])))
        .mount(&server)
        .await;

    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let repo = repo(ForgeKind::GitLab, &server.uri());
    let pr = client.get_pr(&repo, 7).await.unwrap();
    assert_eq!(
        pr.additions, 1,
        "a content line starting with +++ is an add"
    );
    assert_eq!(
        pr.deletions, 1,
        "a content line starting with --- is a removal"
    );
    assert!(pr.line_counts_known);
    let context = pr_context_for_agent(&pr, &[], &client.list_checks(&repo, 7).await.unwrap());
    assert!(
        context.contains("Diff: +1 −1 across 1 file"),
        "the handoff carries the real totals:\n{context}"
    );
}

#[tokio::test]
async fn gitlab_collapsed_or_too_large_changes_leave_line_totals_unknown() {
    // A `collapsed` or `too_large` change carries a partial or absent patch.
    // Summing the rest would report a wrong number, so the totals stay
    // unknown, exactly like an `overflow` answer.
    for flag in ["collapsed", "too_large"] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
            .respond_with(json_body(gitlab_mr_detail()))
            .mount(&server)
            .await;
        let mut change = json!({
            "old_path": "src/lib.rs",
            "new_path": "src/lib.rs",
            "new_file": false,
            "renamed_file": false,
            "deleted_file": false,
            "diff": "@@ -1 +1 @@\n-old\n+new"
        });
        change[flag] = json!(true);
        Mock::given(method("GET"))
            .and(path_regex(
                r"^/api/v4/projects/[^/]+/merge_requests/7/changes$",
            ))
            .respond_with(json_body(json!({"overflow": false, "changes": [change]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines$"))
            .respond_with(json_body(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/900/jobs$"))
            .respond_with(json_body(json!([])))
            .mount(&server)
            .await;

        let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
        let repo = repo(ForgeKind::GitLab, &server.uri());
        let pr = client.get_pr(&repo, 7).await.unwrap();
        assert!(
            !pr.line_counts_known,
            "a {flag} change cannot report line totals"
        );
        let context = pr_context_for_agent(&pr, &[], &client.list_checks(&repo, 7).await.unwrap());
        assert!(
            context.contains("additions and deletions unknown"),
            "{flag}: {context}"
        );
    }
}

// ---------------------------------------------------------------------------
// Gitea / Forgejo
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gitea_reads_pulls_raw_diff_comments_and_statuses() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/user"))
        .respond_with(json_body(json!({
            "login": "alice",
            "full_name": "Alice Example",
            "id": 3
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls"))
        .and(query_param("state", "open"))
        .respond_with(json_body(json!([gitea_pr()])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls/5"))
        .respond_with(json_body(gitea_pr_detail()))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls/5.diff"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/plain; charset=utf-8")
                .set_body_string(
                    "diff --git a/src/lib.rs b/src/lib.rs\n\
                     index 1111111..2222222 100644\n\
                     --- a/src/lib.rs\n\
                     +++ b/src/lib.rs\n\
                     @@ -1,2 +1,2 @@\n\
                     -old\n\
                     +new\n",
                ),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/issues/5/comments"))
        .respond_with(json_body(json!([{
            "id": 8001,
            "user": {"login": "carol"},
            "body": "Thanks!",
            "created_at": "2024-05-01T10:00:00Z",
            "html_url": "https://gitea.example.test/acme/widget/pulls/5#issuecomment-8001"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls/5/reviews"))
        .respond_with(json_body(json!([{
            "id": 11,
            "state": "REQUEST_CHANGES",
            "user": {"login": "bob"},
            "submitted_at": "2024-05-01T11:00:00Z",
            "body": "Needs work."
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/acme/widget/pulls/5/reviews/11/comments",
        ))
        .respond_with(json_body(json!([{
            "id": 7001,
            "path": "src/lib.rs",
            "position": 12,
            "original_position": 0,
            "body": "This can panic.",
            "user": {"login": "bob"},
            "created_at": "2024-05-01T11:05:00Z"
        }])))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/commits/abc123/statuses"))
        .respond_with(
            json_body(json!([{
                "context": "ci/test",
                "status": "success",
                "target_url": "https://ci.example.test/1",
                "description": "all tests passed",
                "created_at": "2024-05-01T10:00:00Z",
                "updated_at": "2024-05-01T10:01:00Z"
            }]))
            .insert_header("x-total-count", "1"),
        )
        .mount(&server)
        .await;

    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let repo = repo(ForgeKind::Gitea, &server.uri());

    let viewer = client.viewer().await.unwrap();
    assert_eq!(viewer.login, "alice");

    let page = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .unwrap();
    assert_eq!(page.prs.len(), 1);
    assert_eq!(page.prs[0].number, 5);

    let pr = client.get_pr(&repo, 5).await.unwrap();
    assert_eq!(pr.summary.title, "Fix the widget");
    assert_eq!(pr.reviewers.len(), 1);
    assert_eq!(
        pr.reviewers[0].state,
        rein_protocol::ForgeReviewState::ChangesRequested
    );

    let diff = client.get_diff(&repo, 5, 1, 30).await.unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "src/lib.rs");
    assert_eq!(diff.files[0].additions, 1);
    assert_eq!(diff.files[0].deletions, 1);

    let comments = client.list_comments(&repo, 5).await.unwrap();
    assert_eq!(comments.comments.len(), 1);
    assert_eq!(comments.threads.len(), 1);
    assert_eq!(comments.threads[0].path, "src/lib.rs");
    assert_eq!(comments.threads[0].line, Some(12));
    assert_eq!(comments.threads[0].side, ForgeDiffSide::Right);

    let checks = client.list_checks(&repo, 5).await.unwrap();
    assert_eq!(checks.total, 1);
    assert_eq!(checks.passed, 1);
}

/// Mounts one Gitea PR with the given detail fields, reviews and no general
/// comments.
async fn gitea_server(detail: Value, reviews: Value) -> MockServer {
    let server = MockServer::start().await;
    for (at, body) in [
        ("pulls/5", detail),
        ("pulls/5/reviews", reviews),
        ("issues/5/comments", json!([])),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/acme/widget/{at}")))
            .respond_with(json_body(body))
            .mount(&server)
            .await;
    }
    server
}

/// `mergeable: false` is also what Gitea says of a draft, and of any PR it is
/// still checking.
#[tokio::test]
async fn a_gitea_draft_is_not_in_conflict() {
    let mut detail = gitea_pr_detail();
    detail["draft"] = json!(true);
    detail["mergeable"] = json!(false);
    let server = gitea_server(detail, json!([])).await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let pr = client
        .get_pr(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap();
    assert_eq!(pr.mergeable, rein_protocol::ForgeMergeable::Unknown);
}

/// A dismissed review keeps the state it was submitted with, and a later
/// approval replaces the same person's change request.
#[tokio::test]
async fn gitea_detail_reads_dismissed_and_replaced_reviews() {
    let server = gitea_server(
        gitea_pr_detail(),
        json!([
            {"id": 1, "user": {"login": "ana"}, "state": "REQUEST_CHANGES", "dismissed": true, "submitted_at": "2024-05-01T11:00:00Z"},
            {"id": 2, "user": {"login": "bob"}, "state": "REQUEST_CHANGES", "submitted_at": "2024-05-01T12:00:00Z"},
            {"id": 3, "user": {"login": "bob"}, "state": "APPROVED", "submitted_at": "2024-05-02T12:00:00Z"}
        ]),
    )
    .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let pr = client
        .get_pr(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap();
    let states: Vec<_> = pr
        .reviewers
        .iter()
        .map(|review| (review.author.as_str(), review.state))
        .collect();
    assert_eq!(
        states,
        [
            ("ana", rein_protocol::ForgeReviewState::Dismissed),
            ("bob", rein_protocol::ForgeReviewState::Approved),
        ]
    );
    assert_eq!(pr.summary.reviews_incomplete, None);
    assert_eq!(pr.summary.review, rein_protocol::ForgeReviewState::Approved);
}

/// One review comments on several files and both sides of the diff. Each
/// comment keeps its own place.
#[tokio::test]
async fn gitea_review_comments_keep_their_own_file_line_and_side() {
    let server = gitea_server(
        gitea_pr_detail(),
        json!([{"id": 11, "user": {"login": "bob"}, "state": "COMMENT", "submitted_at": "2024-05-01T11:00:00Z"}]),
    )
    .await;
    let comment = |id: u64, file: &str, new: u64, old: u64, resolver: Value| {
        json!({
            "id": id, "path": file, "position": new, "original_position": old,
            "resolver": resolver, "body": "Look here.", "user": {"login": "bob"},
            "created_at": "2024-05-01T11:05:00Z"
        })
    };
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/acme/widget/pulls/5/reviews/11/comments",
        ))
        .respond_with(json_body(json!([
            comment(1, "src/lib.rs", 12, 0, Value::Null),
            comment(2, "src/old.rs", 0, 30, json!({"login": "alice"})),
            comment(3, "README.md", 0, 0, Value::Null)
        ])))
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let page = client
        .list_comments(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap();
    let threads: Vec<_> = page
        .threads
        .iter()
        .map(|thread| {
            (
                thread.path.as_str(),
                thread.line,
                thread.side,
                thread.resolved,
            )
        })
        .collect();
    assert_eq!(
        threads,
        [
            ("src/lib.rs", Some(12), ForgeDiffSide::Right, false),
            ("src/old.rs", Some(30), ForgeDiffSide::Left, true),
            ("README.md", None, ForgeDiffSide::Unknown, false),
        ]
    );
}

/// A read that fails for one review must not look like "no comments": the
/// next good read would make every old comment new to a watch.
#[tokio::test]
async fn a_failed_gitea_review_read_fails_the_comment_read() {
    for (status, readable) in [(500, false), (403, true)] {
        let server = gitea_server(
            gitea_pr_detail(),
            json!([{"id": 11, "user": {"login": "bob"}, "state": "COMMENT", "submitted_at": "2024-05-01T11:00:00Z"}]),
        )
        .await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/repos/acme/widget/pulls/5/reviews/11/comments",
            ))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
        let page = client
            .list_comments(&repo(ForgeKind::Gitea, &server.uri()), 5)
            .await;
        assert_eq!(page.is_ok(), readable, "HTTP {status}: {page:?}");
    }
}

/// A later page that is refused leaves the list incomplete. Only the first
/// page can say that this token has no such list.
#[tokio::test]
async fn a_refused_later_gitea_page_fails_the_comment_read() {
    let server = MockServer::start().await;
    let reviews = "/api/v1/repos/acme/widget/pulls/5/reviews";
    let next = format!("<{}{reviews}?limit=50&page=2>; rel=\"next\"", server.uri());
    for (at, page, response) in [
        ("/issues/5/comments$", "1", json_body(json!([]))),
        (
            "/pulls/5/reviews$",
            "1",
            json_body(json!([{"id": 11, "user": {"login": "bob"}, "state": "APPROVED", "submitted_at": "2024-05-01T11:00:00Z"}]))
                .insert_header("link", next.as_str()),
        ),
        ("/pulls/5/reviews$", "2", ResponseTemplate::new(403)),
        ("/reviews/11/comments$", "1", json_body(json!([]))),
        ("/pulls/5/comments$", "1", json_body(json!([]))),
    ] {
        Mock::given(method("GET"))
            .and(wiremock::matchers::path_regex(at))
            .and(wiremock::matchers::query_param("page", page))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let error = client
        .list_comments(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Parse(_)), "{error:?}");
}

/// The same for GitLab's approvals, which the watch compares as reviews.
#[tokio::test]
async fn a_failed_gitlab_approval_read_fails_the_comment_read() {
    let mut mr = gitlab_mr_detail();
    mr["approved_by"] = Value::Null;
    for (status, readable) in [(500, false), (403, true)] {
        let server = MockServer::start().await;
        for (at, response) in [
            ("/merge_requests/7$", json_body(mr.clone())),
            ("/discussions$", json_body(json!([]))),
            ("/approvals$", ResponseTemplate::new(status)),
        ] {
            Mock::given(method("GET"))
                .and(wiremock::matchers::path_regex(at))
                .respond_with(response)
                .mount(&server)
                .await;
        }
        let client = GitLabClient::new(&server.uri(), "token", 120).unwrap();
        let page = client
            .list_comments(&repo(ForgeKind::GitLab, &server.uri()), 7)
            .await;
        assert_eq!(page.is_ok(), readable, "HTTP {status}: {page:?}");
    }
}

// ---------------------------------------------------------------------------
// Live tests (ignored)
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "reads a real GitHub repository; run with REIN_GITHUB_TOKEN"]
async fn live_github_read_only() {
    let token = std::env::var("REIN_GITHUB_TOKEN").unwrap_or_default();
    let client = GitHubClient::new("https://github.com", &token, 30).unwrap();
    let repo = ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: "https://github.com".into(),
        owner: "pingdotgg".into(),
        repo: "t3code".into(),
    };
    let page = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .expect("live GitHub list should succeed");
    assert!(page.page >= 1);
}

#[tokio::test]
#[ignore = "requires REIN_GITEA_URL, REIN_GITEA_TOKEN and REIN_GITEA_REPO"]
async fn live_gitea_read_and_write() {
    let base = std::env::var("REIN_GITEA_URL").expect("REIN_GITEA_URL");
    let token = std::env::var("REIN_GITEA_TOKEN").expect("REIN_GITEA_TOKEN");
    let full = std::env::var("REIN_GITEA_REPO").expect("REIN_GITEA_REPO");
    let (owner, name) = full.split_once('/').expect("owner/repo");
    let number: u32 = std::env::var("REIN_GITEA_PR")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let kind = match std::env::var("REIN_GITEA_KIND").as_deref() {
        Ok("forgejo") => ForgeKind::Forgejo,
        _ => ForgeKind::Gitea,
    };
    let client = GiteaClient::new(kind, &base, &token, 120).unwrap();
    let repo = ForgeRepoRef {
        forge: kind,
        base_url: base,
        owner: owner.to_owned(),
        repo: name.to_owned(),
    };

    let viewer = client.viewer().await.expect("viewer");
    assert!(!viewer.login.is_empty());
    let page = client
        .list_prs(&repo, &ForgePrFilter::Open, 1)
        .await
        .expect("list");
    assert!(page.prs.iter().any(|pr| pr.number == number));
    let pr = client.get_pr(&repo, number).await.expect("detail");
    assert_eq!(pr.summary.number, number);
    client.get_diff(&repo, number, 1, 10).await.expect("diff");
    let page = client.list_comments(&repo, number).await.expect("comments");
    let general = client
        .create_comment(&repo, number, "rein forge smoke test")
        .await
        .expect("comment");
    assert!(!general.comment_id.is_empty());
    let _ = client
        .reply(
            &repo,
            number,
            page.threads.first().map(|thread| thread.thread_id.as_str()),
            page.threads
                .first()
                .and_then(|thread| thread.comments.first())
                .map(|comment| comment.comment_id.as_str())
                .unwrap_or("0"),
            "rein forge smoke reply",
        )
        .await
        .expect("reply");
    let checks = client.list_checks(&repo, number).await.expect("checks");
    // Commit statuses carry no re-run API and, for a repo admin's token on an
    // unprotected branch, no required marks.
    assert!(!checks.rerun.supported);
    assert!(matches!(
        client.rerun_failed_checks(&repo, number).await,
        Err(ForgeError::Unsupported(_))
    ));
    assert!(checks.checks.iter().all(|check| check.required.is_none()));

    // The seed script made two commits on the branch, oldest first: the file
    // commit, then one whose message has a body.
    let commits = client.list_commits(&repo, number).await.expect("commits");
    let titles: Vec<&str> = commits.commits.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["add the feature file", "add the second file"]);
    assert_eq!(
        commits.commits[1].body.as_deref(),
        Some("It has a body line.")
    );
    assert!(commits.commits.iter().all(|c| c.sha.len() == 40));
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn github_pr_summary() -> Value {
    json!({
        "number": 42,
        "title": "Fix the widget",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": "abc123", "repo": {"full_name": "acme/widget"}},
        "base": {"ref": "main", "sha": "def456"},
        "updated_at": "2024-05-01T12:00:00Z",
        "html_url": "https://github.com/acme/widget/pull/42",
        "body": "Fixes the widget."
    })
}

fn github_pr_detail() -> Value {
    let mut value = github_pr_summary();
    value["body"] = json!("Fixes the widget and adds a regression test.");
    value["labels"] = json!([{"name": "bug", "color": "d73a4a"}]);
    value["mergeable"] = json!(true);
    value["additions"] = json!(12);
    value["deletions"] = json!(3);
    value["changed_files"] = json!(2);
    value["commits"] = json!(1);
    value["created_at"] = json!("2024-05-01T09:00:00Z");
    value["merge_commit_sha"] = Value::Null;
    value
}

fn gitlab_mr() -> Value {
    json!({
        "iid": 7,
        "title": "Fix the widget",
        "state": "opened",
        "draft": false,
        "author": {"username": "alice"},
        "source_branch": "alice/fix",
        "target_branch": "main",
        "sha": "abc123",
        "updated_at": "2024-05-01T12:00:00Z",
        "web_url": "https://gitlab.com/acme/widget/-/merge_requests/7",
        "description": "Fixes the widget."
    })
}

fn gitlab_mr_detail() -> Value {
    let mut value = gitlab_mr();
    value["description"] = json!("Fixes the widget and adds a regression test.");
    value["labels"] = json!(["bug"]);
    value["has_conflicts"] = json!(false);
    value["detailed_merge_status"] = json!("mergeable");
    value["changes_count"] = json!("1");
    value["diff_refs"] = json!({"base_sha": "def456", "head_sha": "abc123", "start_sha": "def456"});
    value["created_at"] = json!("2024-05-01T09:00:00Z");
    value["approved_by"] = json!([{"user": {"username": "bob"}}]);
    value["reviewers"] = json!([{"username": "carol"}]);
    value["head_pipeline"] = json!({
        "id": 900,
        "sha": "abc123",
        "status": "failed",
        "web_url": "https://gitlab.com/acme/widget/-/pipelines/900"
    });
    value["merge_commit_sha"] = Value::Null;
    value
}

fn gitea_pr() -> Value {
    json!({
        "number": 5,
        "title": "Fix the widget",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": "abc123"},
        "base": {"ref": "main", "sha": "def456"},
        "updated_at": "2024-05-01T12:00:00Z",
        "html_url": "https://gitea.example.test/acme/widget/pulls/5",
        "body": "Fixes the widget."
    })
}

fn gitea_pr_detail() -> Value {
    let mut value = gitea_pr();
    value["body"] = json!("Fixes the widget and adds a regression test.");
    value["labels"] = json!([{"name": "bug", "color": "#d73a4a"}]);
    value["mergeable"] = json!(true);
    value["additions"] = json!(12);
    value["deletions"] = json!(3);
    value["changed_files"] = json!(2);
    value["created_at"] = json!("2024-05-01T09:00:00Z");
    value["merge_commit_sha"] = Value::Null;
    value
}

#[tokio::test]
async fn a_partial_review_history_keeps_changes_requested_but_cannot_approve() {
    let server = MockServer::start().await;
    let pull = "/api/v3/repos/acme/widget/pulls/42";
    Mock::given(method("GET"))
        .and(path(pull))
        .respond_with(json_body(github_pr_detail()))
        .mount(&server)
        .await;
    let link = format!("<{}{pull}/reviews?page=2>; rel=\"next\"", server.uri());
    Mock::given(method("GET"))
        .and(path(format!("{pull}/reviews")))
        .and(query_param("per_page", "100"))
        .respond_with(
            json_body(json!([
                {"state":"APPROVED","user":{"login":"amy"}},
                {"state":"CHANGES_REQUESTED","user":{"login":"pat"}}
            ]))
            .insert_header("Link", link.as_str()),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{pull}/reviews")))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    let pr = client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(pr.summary.reviews_incomplete, Some(true));
    assert_eq!(
        pr.summary.review,
        rein_protocol::ForgeReviewState::ChangesRequested
    );
    assert_eq!(pr.reviewers.len(), 1);
    assert_eq!(pr.reviewers[0].author, "pat");
}
