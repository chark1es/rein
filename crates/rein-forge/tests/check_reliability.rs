//! Check lists are complete answers or errors, never partial "passing" ones.
//!
//! Each test serves recorded API shapes (provider field names, trimmed) from a
//! local wiremock server. They cover the reads a PR watch turns into wakes: a
//! failed sub-read, a status history, a required check that has not reported,
//! a cancelled run a newer one replaced, GitLab's allowed failures, and the
//! review-thread read behind "resolved".

use rein_forge::{BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient};
use rein_protocol::{ForgeCheckStatus, ForgeChecksState, ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{header_exists, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const GH_PR: &str = include_str!("fixtures/github_pr_42.json");
const GH_RUNS: &str = include_str!("fixtures/github_check_runs.json");
const GH_RUNS_SUPERSEDED: &str = include_str!("fixtures/github_check_runs_superseded.json");
const GH_WORKFLOW_RUNS: &str = include_str!("fixtures/github_workflow_runs.json");
const GH_STATUS_VERCEL: &str = include_str!("fixtures/github_status_vercel.json");
const GH_THREADS: &str = include_str!("fixtures/github_graphql_threads.json");
const GH_GRAPHQL_LIMIT: &str = include_str!("fixtures/github_graphql_rate_limited.json");
const GT_PR: &str = include_str!("fixtures/gitea_pr_5.json");
const GT_HISTORY: &str = include_str!("fixtures/gitea_statuses_history.json");
const GT_BRANCH: &str = include_str!("fixtures/gitea_branch_main.json");
const GL_MR: &str = include_str!("fixtures/gitlab_mr_7.json");
const GL_JOBS_WARNINGS: &str = include_str!("fixtures/gitlab_pipeline_jobs_warnings.json");
const BB_PR: &str = include_str!("fixtures/bitbucket_pr_42.json");

const GH_SHA: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const GH_BASE: &str = "/api/v3/repos/acme/widget";

fn fixture(raw: &str) -> Value {
    serde_json::from_str(raw).expect("fixture is JSON")
}

fn ok(raw: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(fixture(raw))
}

fn bad_gateway() -> ResponseTemplate {
    ResponseTemplate::new(502).set_body_json(json!({"message": "Server Error"}))
}

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

async fn mount_get(server: &MockServer, route: String, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

/// A GitHub PR #42 whose check-runs and combined status answer as given. The
/// branch rules are unreadable (403), so `required` stays unknown unless a
/// test mounts its own.
async fn github_server(runs: ResponseTemplate, status: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    mount_get(&server, format!("{GH_BASE}/pulls/42"), ok(GH_PR)).await;
    mount_get(
        &server,
        format!("{GH_BASE}/commits/{GH_SHA}/check-runs"),
        runs,
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/commits/{GH_SHA}/status"),
        status,
    )
    .await;
    server
}

async fn github_checks(server: &MockServer) -> rein_forge::Result<rein_protocol::ForgeChecks> {
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    client
        .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
}

#[tokio::test]
async fn a_dismissal_after_three_hundred_reviews_still_replaces_an_approval() {
    let server = MockServer::start().await;
    mount_get(&server, format!("{GH_BASE}/pulls/42"), ok(GH_PR)).await;
    let route = format!("{GH_BASE}/pulls/42/reviews");
    for page in 1..=4 {
        let state = if page == 4 { "DISMISSED" } else { "APPROVED" };
        let rows =
            vec![json!({"state":state,"user":{"login":"pat"}}); if page == 4 { 1 } else { 100 }];
        let mut response = ResponseTemplate::new(200).set_body_json(rows);
        if page < 4 {
            response = response.insert_header(
                "link",
                format!("<{}{route}?page={}>; rel=\"next\"", server.uri(), page + 1).as_str(),
            );
        }
        let mock = Mock::given(method("GET")).and(path(route.clone()));
        let mock = if page == 1 {
            mock.and(query_param("per_page", "100"))
        } else {
            mock.and(query_param("page", page.to_string()))
        };
        mock.respond_with(response).expect(1).mount(&server).await;
    }
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let pr = client
        .get_pr(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(
        pr.reviewers[0].state,
        rein_protocol::ForgeReviewState::Dismissed
    );
}

#[tokio::test]
async fn one_pr_read_shares_the_first_snapshot_and_rechecks_the_head() {
    let server = github_server(ok(GH_RUNS), ok(GH_STATUS_VERCEL)).await;
    mount_get(&server, format!("{GH_BASE}/pulls/42/reviews"), ok("[]")).await;
    mount_get(&server, format!("{GH_BASE}/issues/42/comments"), ok("[]")).await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"repository": {"pullRequest": {"reviewThreads": {
                "pageInfo": {"hasNextPage": false}, "nodes": []
            }}}}
        })))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    rein_forge::pr_snapshot(async {
        client.get_pr(&repo, 42).await.unwrap();
        let (discussion, checks) = tokio::join!(
            client.list_comments(&repo, 42),
            client.list_checks(&repo, 42)
        );
        assert!(!discussion.unwrap().has_more);
        checks.unwrap();
    })
    .await;
    let requests = server.received_requests().await.unwrap();
    let count = |suffix: &str| {
        requests
            .iter()
            .filter(|request| request.url.path().ends_with(suffix))
            .count()
    };
    // One initial detail shared by all sections and one verification after paging.
    assert_eq!(count("pulls/42"), 2);
    assert_eq!(count("pulls/42/reviews"), 1);
    assert_eq!(count("pulls/42/comments"), 0);
    client.get_pr(&repo, 42).await.unwrap();
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with("pulls/42"))
            .count(),
        3
    );
}

#[tokio::test]
async fn github_failed_check_runs_read_fails_the_list_instead_of_passing_on_the_statuses() {
    // CI is still running, but the check-runs read hit a 502. The only thing
    // left is a green Vercel status: returning it would be "Passing".
    let server = github_server(bad_gateway(), ok(GH_STATUS_VERCEL)).await;
    let error = github_checks(&server).await.unwrap_err();
    assert!(matches!(error, ForgeError::Network(_)), "{error:?}");
}

#[tokio::test]
async fn github_rate_limited_check_runs_read_is_a_rate_limit_error() {
    let limited = ResponseTemplate::new(403)
        .insert_header("x-ratelimit-remaining", "0")
        .insert_header("x-ratelimit-reset", "1")
        .set_body_json(json!({"message": "API rate limit exceeded"}));
    let server = github_server(limited, ok(GH_STATUS_VERCEL)).await;
    let error = github_checks(&server).await.unwrap_err();
    assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");
}

#[tokio::test]
async fn github_failed_status_read_fails_the_list_but_a_missing_one_does_not() {
    let server = github_server(ok(GH_RUNS), bad_gateway()).await;
    assert!(github_checks(&server).await.is_err());

    // No combined status for the commit is an answer: nothing posted one.
    let server = github_server(
        ok(GH_RUNS),
        ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(checks.total, 4);
}

#[tokio::test]
async fn github_reads_every_page_of_check_runs() {
    let server = MockServer::start().await;
    mount_get(&server, format!("{GH_BASE}/pulls/42"), ok(GH_PR)).await;
    let run = |id: u64| {
        json!({"id": id, "name": format!("shard-{id}"), "status": "completed",
               "conclusion": "success", "html_url": null, "details_url": null,
               "started_at": null, "completed_at": null,
               "output": {"title": null, "summary": null}, "check_suite": {"id": 1}})
    };
    let first: Vec<Value> = (0..100).map(run).collect();
    let second: Vec<Value> = vec![
        run(100),
        json!({"id": 101, "name": "e2e", "status": "in_progress", "conclusion": null,
               "html_url": null, "details_url": null, "started_at": null,
               "completed_at": null, "output": {"title": null, "summary": null},
               "check_suite": {"id": 1}}),
    ];
    for (page, runs) in [("1", first), ("2", second)] {
        Mock::given(method("GET"))
            .and(path(format!("{GH_BASE}/commits/{GH_SHA}/check-runs")))
            .and(query_param("page", page))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"total_count": 102, "check_runs": runs})),
            )
            .mount(&server)
            .await;
    }
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(checks.total, 102);
    // The running check was on page 2: without it the PR read "Passing".
    assert_eq!(checks.state, ForgeChecksState::Pending);
}

#[tokio::test]
async fn github_required_check_that_has_not_reported_keeps_the_pr_pending() {
    // Branch protection requires `build` and `deploy`; only `build` has run.
    let runs = json!({"total_count": 1, "check_runs": [
        {"id": 1, "name": "build", "status": "completed", "conclusion": "success",
         "html_url": null, "details_url": null,
         "started_at": "2026-11-12T10:00:00Z", "completed_at": "2026-11-12T10:01:00Z",
         "output": {"title": null, "summary": null}, "check_suite": {"id": 1}}
    ]});
    let server = github_server(
        ResponseTemplate::new(200).set_body_json(runs),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/branches/main/protection/required_status_checks"),
        ResponseTemplate::new(200).set_body_json(json!({
            "contexts": ["build", "deploy"],
            "checks": [{"context": "build", "app_id": 15368}, {"context": "deploy", "app_id": null}]
        })),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    let deploy = checks
        .checks
        .iter()
        .find(|check| check.name == "deploy")
        .expect("the expected check is listed");
    assert_eq!(deploy.status, ForgeCheckStatus::Queued);
    assert_eq!(deploy.required, Some(true));
    assert_eq!(deploy.expected, Some(true));
    assert_eq!(checks.state, ForgeChecksState::Pending);
    assert_eq!(checks.total, 2);
}

#[tokio::test]
async fn github_drops_cancelled_runs_a_newer_pull_request_run_replaced() {
    let server = github_server(
        ok(GH_RUNS_SUPERSEDED),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/actions/runs")))
        .and(query_param("head_sha", GH_SHA))
        .respond_with(ok(GH_WORKFLOW_RUNS))
        .expect(1)
        .mount(&server)
        .await;
    let checks = github_checks(&server).await.unwrap();
    let names: Vec<&str> = checks.checks.iter().map(|c| c.name.as_str()).collect();
    // Run 41 of the CI workflow was cancelled by run 42: its unexpanded
    // matrix job is gone.
    assert!(!names.contains(&"build (${{ matrix.os }})"), "{names:?}");
    // A cancelled `push` run replaces nothing and nothing replaced it: kept.
    assert!(names.contains(&"release-dry-run"), "{names:?}");
    assert_eq!(checks.state, ForgeChecksState::Failing);

    // Without the push-run cancellation, the PR passes.
    let mut runs = fixture(GH_RUNS_SUPERSEDED);
    runs["check_runs"].as_array_mut().unwrap().remove(2);
    runs["total_count"] = json!(3);
    let server = github_server(
        ResponseTemplate::new(200).set_body_json(runs),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/actions/runs"),
        ok(GH_WORKFLOW_RUNS),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(
        checks.state,
        ForgeChecksState::Passing,
        "{:?}",
        checks.checks
    );
}

#[tokio::test]
async fn github_keeps_cancelled_runs_when_the_workflow_runs_cannot_be_read() {
    let server = github_server(
        ok(GH_RUNS_SUPERSEDED),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/actions/runs"),
        ResponseTemplate::new(403).set_body_json(json!({
            "message": "Resource not accessible by personal access token"
        })),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    // A replacement that cannot be proven is not assumed: failing, not passing.
    assert_eq!(checks.state, ForgeChecksState::Failing);
    assert_eq!(checks.total, 4);
}

#[tokio::test]
async fn github_does_not_read_workflow_runs_without_a_cancelled_check() {
    let server = github_server(ok(GH_RUNS), ok(r#"{"total_count": 0, "statuses": []}"#)).await;
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/actions/runs")))
        .respond_with(ok(GH_WORKFLOW_RUNS))
        .expect(0)
        .mount(&server)
        .await;
    github_checks(&server).await.unwrap();
}

/// A GitHub PR #42 with no comments, whose review-thread GraphQL read answers
/// as given.
async fn github_comments_server(graphql: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    for route in [
        "issues/42/comments",
        "pulls/42/comments",
        "pulls/42/reviews",
    ] {
        mount_get(
            &server,
            format!("{GH_BASE}/{route}"),
            ResponseTemplate::new(200).set_body_json(json!([])),
        )
        .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(graphql)
        .mount(&server)
        .await;
    server
}

async fn github_comments(
    server: &MockServer,
) -> rein_forge::Result<rein_protocol::ForgeCommentPage> {
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    client
        .list_comments(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
}

#[tokio::test]
async fn github_rate_limited_thread_read_is_an_error_not_open_threads() {
    // GitHub reports the GraphQL limit as HTTP 200 with a RATE_LIMITED error.
    let server = github_comments_server(ok(GH_GRAPHQL_LIMIT)).await;
    let error = github_comments(&server).await.unwrap_err();
    assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");
}

#[tokio::test]
async fn github_failed_thread_read_is_an_error_not_open_threads() {
    let server = github_comments_server(bad_gateway()).await;
    assert!(github_comments(&server).await.is_err());
}

#[tokio::test]
async fn github_thread_read_without_graphql_access_still_falls_back_to_rest() {
    // An old GHES or a token without the scope: the REST threads are the best
    // answer there is.
    let server = github_comments_server(
        ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
    )
    .await;
    let page = github_comments(&server).await.unwrap();
    assert!(page.threads.is_empty());
}

#[tokio::test]
async fn github_thread_with_more_comments_than_read_says_so() {
    let server = github_comments_server(ok(GH_THREADS)).await;
    let page = github_comments(&server).await.unwrap();
    assert_eq!(page.threads.len(), 1);
    assert!(page.threads[0].resolved);
    assert!(page.has_more, "a thread was cut at 100 comments");
}

/// A Gitea PR #5 at `abc123` whose status history answers as given.
async fn gitea_server(statuses: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/acme/widget";
    mount_get(&server, format!("{base}/pulls/5"), ok(GT_PR)).await;
    mount_get(&server, format!("{base}/commits/abc123/statuses"), statuses).await;
    server
}

async fn gitea_checks(server: &MockServer) -> rein_forge::Result<rein_protocol::ForgeChecks> {
    let client = GiteaClient::new(ForgeKind::Forgejo, &server.uri(), "token", 120).unwrap();
    client
        .list_checks(&repo(ForgeKind::Forgejo, &server.uri()), 5)
        .await
}

#[tokio::test]
async fn gitea_status_history_folds_to_the_newest_row_per_context() {
    // Actions posted pending then success for each job, after an earlier
    // failed run of `test`. Only the newest row of each context counts.
    let server = gitea_server(ok(GT_HISTORY).insert_header("x-total-count", "5")).await;
    let checks = gitea_checks(&server).await.unwrap();
    assert_eq!(checks.total, 2, "{:?}", checks.checks);
    assert_eq!(checks.state, ForgeChecksState::Passing);
    assert!(
        checks
            .checks
            .iter()
            .all(|c| c.status == ForgeCheckStatus::Success)
    );
}

#[tokio::test]
async fn gitea_newest_row_wins_whatever_order_the_server_lists() {
    let mut rows = fixture(GT_HISTORY);
    rows.as_array_mut().unwrap().reverse();
    let server = gitea_server(
        ResponseTemplate::new(200)
            .insert_header("x-total-count", "5")
            .set_body_json(rows),
    )
    .await;
    let checks = gitea_checks(&server).await.unwrap();
    assert_eq!(checks.state, ForgeChecksState::Passing);
}

#[tokio::test]
async fn gitea_failed_status_read_fails_the_list() {
    let server = gitea_server(bad_gateway()).await;
    assert!(gitea_checks(&server).await.is_err());
}

#[tokio::test]
async fn gitea_failed_later_status_page_fails_the_list() {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/acme/widget";
    mount_get(&server, format!("{base}/pulls/5"), ok(GT_PR)).await;
    let rows: Vec<Value> = (0..50)
        .map(|id| {
            json!({"id": 1000 - id, "status": "success", "context": format!("job-{id}"),
                   "description": null, "target_url": null,
                   "created_at": "2026-11-12T10:00:00Z", "updated_at": "2026-11-12T10:00:00Z"})
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("{base}/commits/abc123/statuses")))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-total-count", "60")
                .set_body_json(rows),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/commits/abc123/statuses")))
        .and(query_param("page", "2"))
        .respond_with(bad_gateway())
        .mount(&server)
        .await;
    assert!(gitea_checks(&server).await.is_err());
}

#[tokio::test]
async fn gitea_reads_required_globs_from_the_branch_and_expects_the_missing_ones() {
    let server = gitea_server(ok(GT_HISTORY).insert_header("x-total-count", "5")).await;
    // The branch answer carries the rule's contexts with read access; the
    // admin-only protection endpoint is not asked.
    mount_get(
        &server,
        "/api/v1/repos/acme/widget/branches/main".into(),
        ok(GT_BRANCH),
    )
    .await;
    Mock::given(method("GET"))
        .and(path_regex(r"/branch_protections/"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let checks = gitea_checks(&server).await.unwrap();
    let by_name = |name: &str| checks.checks.iter().find(|c| c.name == name);
    // `ci / * (pull_request)` matches both jobs.
    assert_eq!(
        by_name("ci / test (pull_request)").unwrap().required,
        Some(true)
    );
    assert_eq!(
        by_name("ci / lint (pull_request)").unwrap().required,
        Some(true)
    );
    // `deploy-?` has not reported: the PR is pending on it, not passing.
    let deploy = by_name("deploy-?").expect("the expected rule is listed");
    assert_eq!(deploy.expected, Some(true));
    assert_eq!(checks.state, ForgeChecksState::Pending);
}

/// A GitLab MR !7 on pipeline 77 whose jobs answer as given.
async fn gitlab_server(jobs: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
        .respond_with(ok(GL_MR))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/77/jobs$"))
        .respond_with(jobs)
        .mount(&server)
        .await;
    server
}

async fn gitlab_checks(server: &MockServer) -> rein_forge::Result<rein_protocol::ForgeChecks> {
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    client
        .list_checks(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
}

#[tokio::test]
async fn gitlab_allowed_failures_and_manual_jobs_pass_with_warnings() {
    // An allowed failure, an allowed cancellation and a manual deploy: GitLab
    // calls this pipeline "passed with warnings".
    let server = gitlab_server(ok(GL_JOBS_WARNINGS)).await;
    let checks = gitlab_checks(&server).await.unwrap();
    assert_eq!(
        checks.state,
        ForgeChecksState::Passing,
        "{:?}",
        checks.checks
    );
    assert_eq!(checks.failed, 0);
    assert_eq!(checks.pending, 0);
    let by_name = |name: &str| checks.checks.iter().find(|c| c.name == name).unwrap();
    assert_eq!(by_name("flaky-e2e").status, ForgeCheckStatus::Neutral);
    assert_eq!(by_name("perf").status, ForgeCheckStatus::Neutral);
    assert_eq!(by_name("deploy-staging").status, ForgeCheckStatus::Neutral);
}

#[tokio::test]
async fn gitlab_blocking_failures_and_manual_jobs_still_count() {
    let mut jobs = fixture(GL_JOBS_WARNINGS);
    for job in jobs.as_array_mut().unwrap() {
        job["allow_failure"] = json!(false);
    }
    // Without the failing jobs, a blocking manual job waits for someone.
    let waiting: Vec<Value> = jobs
        .as_array()
        .unwrap()
        .iter()
        .filter(|job| job["name"] == "build" || job["name"] == "deploy-staging")
        .cloned()
        .collect();
    let server = gitlab_server(ResponseTemplate::new(200).set_body_json(jobs)).await;
    let checks = gitlab_checks(&server).await.unwrap();
    assert_eq!(checks.state, ForgeChecksState::Failing);

    let server = gitlab_server(ResponseTemplate::new(200).set_body_json(waiting)).await;
    let checks = gitlab_checks(&server).await.unwrap();
    assert_eq!(checks.state, ForgeChecksState::Pending);
}

#[tokio::test]
async fn gitlab_canceling_job_only_fails_once_it_finishes() {
    let mut jobs = json!([
        {"id": 1, "name": "build", "status": "canceling", "allow_failure": false,
         "web_url": null, "started_at": null, "finished_at": null, "duration": null,
         "failure_reason": null}
    ]);
    let server = gitlab_server(ResponseTemplate::new(200).set_body_json(&jobs)).await;
    let pending = gitlab_checks(&server).await.unwrap();
    assert_eq!(pending.checks[0].status, ForgeCheckStatus::InProgress);
    assert_eq!(pending.failed, 0);
    jobs[0]["status"] = json!("canceled");
    jobs[0]["finished_at"] = json!("2026-11-12T10:01:00Z");
    let server = gitlab_server(ResponseTemplate::new(200).set_body_json(jobs)).await;
    let checks = gitlab_checks(&server).await.unwrap();
    assert_eq!(checks.checks[0].status, ForgeCheckStatus::Cancelled);
    assert_eq!(checks.failed, 1);
}

#[tokio::test]
async fn gitlab_failed_jobs_read_fails_the_list() {
    let server = gitlab_server(bad_gateway()).await;
    assert!(gitlab_checks(&server).await.is_err());
}

#[tokio::test]
async fn bitbucket_failed_status_read_fails_the_list_but_a_missing_one_does_not() {
    let statuses =
        "/2.0/repositories/acme/widget/commit/aaaa1111bbbb2222cccc3333dddd4444eeee5555/statuses";
    for (response, expect_ok) in [
        (bad_gateway(), false),
        (
            ResponseTemplate::new(429).insert_header("retry-after", "1"),
            false,
        ),
        (
            ResponseTemplate::new(404).set_body_json(json!({"type": "error"})),
            true,
        ),
    ] {
        let server = MockServer::start().await;
        mount_get(
            &server,
            "/2.0/repositories/acme/widget/pullrequests/42".into(),
            ok(BB_PR),
        )
        .await;
        mount_get(&server, statuses.into(), response).await;
        let client = BitbucketClient::new(&server.uri(), "ATBB-token", None, 120).unwrap();
        let result = client
            .list_checks(&repo(ForgeKind::Bitbucket, &server.uri()), 42)
            .await;
        assert_eq!(result.is_ok(), expect_ok, "{result:?}");
    }
}

#[tokio::test]
async fn github_losing_either_rule_source_cannot_turn_a_pending_poll_into_a_pass() {
    for fail_classic in [false, true] {
        let server = github_server(
            ok(r#"{"total_count":0,"check_runs":[]}"#),
            ok(GH_STATUS_VERCEL),
        )
        .await;
        for (classic, route) in [
            (true, "branches/main/protection/required_status_checks"),
            (false, "rules/branches/main"),
        ] {
            let transient = classic == fail_classic;
            let name = if transient { "test" } else { "Vercel" };
            let rules = if classic {
                json!({"contexts":[name]})
            } else {
                json!([{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":name}]}}])
            };
            let url = format!("{GH_BASE}/{route}");
            Mock::given(path(url.clone()))
                .respond_with(ResponseTemplate::new(200).set_body_json(rules))
                .up_to_n_times(if transient { 1 } else { 2 })
                .mount(&server)
                .await;
            if transient {
                mount_get(&server, url, bad_gateway()).await;
            }
        }
        let first = github_checks(&server).await.unwrap();
        assert_eq!(first.state, ForgeChecksState::Pending);
        assert!(
            first
                .checks
                .iter()
                .any(|c| c.name == "test" && c.expected == Some(true))
        );
        // The watch cannot see a RequiredChecksPassed transition from an error.
        assert!(matches!(
            github_checks(&server).await,
            Err(ForgeError::Network(_))
        ));
    }
}

#[tokio::test]
async fn github_missing_check_runs_do_not_pass_on_a_green_status() {
    let server = github_server(ResponseTemplate::new(404), ok(GH_STATUS_VERCEL)).await;
    assert!(matches!(
        github_checks(&server).await,
        Err(ForgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn github_required_status_on_page_two_replaces_the_placeholder() {
    let rows: Vec<_> = (0..100)
        .map(|id| json!({"context":format!("ci-{id}"),"state":"success"}))
        .collect();
    let first = json!({"total_count":101, "statuses":rows});
    let server = github_server(
        ok(r#"{"total_count":0,"check_runs":[]}"#),
        ResponseTemplate::new(200).set_body_json(first),
    )
    .await;
    let mut last = fixture(GH_STATUS_VERCEL);
    last["total_count"] = json!(101);
    Mock::given(path(format!("{GH_BASE}/commits/{GH_SHA}/status")))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(last))
        .with_priority(1)
        .mount(&server)
        .await;
    mount_get(
        &server,
        format!("{GH_BASE}/branches/main/protection/required_status_checks"),
        ok(r#"{"contexts":["Vercel"]}"#),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(checks.state, ForgeChecksState::Passing);
    assert_eq!(checks.total, 101);
    let deploy = checks.checks.iter().find(|c| c.name == "Vercel").unwrap();
    assert_eq!(deploy.required, Some(true));
    assert_eq!(deploy.expected, None);
}

#[tokio::test]
async fn github_later_status_404_is_not_an_empty_list() {
    let rows = vec![fixture(GH_STATUS_VERCEL)["statuses"][0].clone(); 100];
    let server = github_server(ok(GH_RUNS), ResponseTemplate::new(404)).await;
    Mock::given(path(format!("{GH_BASE}/commits/{GH_SHA}/status")))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"total_count":101,"statuses":rows})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    assert!(matches!(
        github_checks(&server).await,
        Err(ForgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn github_a_next_link_contradicting_the_total_is_an_error() {
    let status =
        ok(GH_STATUS_VERCEL).insert_header("link", "<https://api.github.com/next>; rel=\"next\"");
    let server = github_server(ok(GH_RUNS), status).await;
    assert!(github_checks(&server).await.is_err());
}

#[tokio::test]
async fn github_rejects_incomplete_check_and_status_pages() {
    for length in [0, 1, 100] {
        let runs = vec![fixture(GH_RUNS)["check_runs"][0].clone(); length];
        let statuses = vec![fixture(GH_STATUS_VERCEL)["statuses"][0].clone(); length];
        let runs =
            ResponseTemplate::new(200).set_body_json(json!({"total_count":1001,"check_runs":runs}));
        let statuses = ResponseTemplate::new(200)
            .set_body_json(json!({"total_count":1001,"statuses":statuses}));
        let server = github_server(runs, ok(GH_STATUS_VERCEL)).await;
        assert!(github_checks(&server).await.is_err());
        let server = github_server(ok(GH_RUNS), statuses).await;
        assert!(github_checks(&server).await.is_err());
    }
}

#[tokio::test]
async fn gitea_incomplete_history_cannot_hide_an_older_context() {
    for rows in [json!([]), fixture(GT_HISTORY)] {
        let server = gitea_server(
            ResponseTemplate::new(200)
                .insert_header("x-total-count", "301")
                .set_body_json(rows),
        )
        .await;
        assert!(gitea_checks(&server).await.is_err());
    }
}

#[tokio::test]
async fn gitlab_jobs_with_a_sixth_page_fail_the_read() {
    let server = gitlab_server(ok(GL_JOBS_WARNINGS)).await;
    let next = format!(
        "{}/api/v4/projects/acme%2Fwidget/pipelines/77/jobs?page=2",
        server.uri()
    );
    Mock::given(path_regex(r"/pipelines/77/jobs$"))
        .respond_with(ok(GL_JOBS_WARNINGS).insert_header("link", format!("<{next}>; rel=\"next\"")))
        .with_priority(1)
        .mount(&server)
        .await;
    assert!(gitlab_checks(&server).await.is_err());
}

#[tokio::test]
async fn gitlab_losing_access_after_page_one_cannot_fall_back_to_the_pipeline() {
    let server = gitlab_server(ResponseTemplate::new(403)).await;
    let next = format!(
        "{}/api/v4/projects/acme%2Fwidget/pipelines/77/jobs?page=2",
        server.uri()
    );
    Mock::given(path_regex(r"/pipelines/77/jobs$"))
        .respond_with(ok(GL_JOBS_WARNINGS).insert_header("link", format!("<{next}>; rel=\"next\"")))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(gitlab_checks(&server).await.is_err());
}

#[tokio::test]
async fn bitbucket_statuses_with_a_sixth_page_fail_the_read() {
    let server = MockServer::start().await;
    let base = "/2.0/repositories/acme/widget";
    mount_get(&server, format!("{base}/pullrequests/42"), ok(BB_PR)).await;
    let route = format!("{base}/commit/aaaa1111bbbb2222cccc3333dddd4444eeee5555/statuses");
    let mut statuses = fixture(include_str!("fixtures/bitbucket_statuses.json"));
    statuses["next"] = json!(format!("{}{route}?page=2", server.uri()));
    mount_get(
        &server,
        route,
        ResponseTemplate::new(200).set_body_json(statuses),
    )
    .await;
    let client = BitbucketClient::new(&server.uri(), "ATBB-token", None, 120).unwrap();
    assert!(
        client
            .list_checks(&repo(ForgeKind::Bitbucket, &server.uri()), 42)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn bitbucket_later_status_404_is_not_an_empty_list() {
    let server = MockServer::start().await;
    let base = "/2.0/repositories/acme/widget";
    mount_get(&server, format!("{base}/pullrequests/42"), ok(BB_PR)).await;
    let route = format!("{base}/commit/aaaa1111bbbb2222cccc3333dddd4444eeee5555/statuses");
    let mut statuses = fixture(include_str!("fixtures/bitbucket_statuses.json"));
    statuses["next"] = json!(format!("{}{route}?page=2", server.uri()));
    statuses["size"] = json!(3);
    Mock::given(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(statuses))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let client = BitbucketClient::new(&server.uri(), "ATBB-token", None, 120).unwrap();
    assert!(
        client
            .list_checks(&repo(ForgeKind::Bitbucket, &server.uri()), 42)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn github_partial_or_malformed_threads_never_reopen_resolved_threads() {
    let mut partial = fixture(GH_THREADS);
    partial["errors"] = json!([{"type":"FORBIDDEN"},{"message":"timeout"}]);
    let mut partial_access = fixture(GH_THREADS);
    partial_access["errors"] = json!([{"type":"FORBIDDEN"}]);
    let mut missing_resolution = fixture(GH_THREADS);
    missing_resolution["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"][0]["isResolved"] =
        Value::Null;
    for body in [
        partial,
        partial_access,
        missing_resolution,
        json!({"errors":[{"message":"timeout"}],"data":null}),
        json!({"data":null}),
        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}),
        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":true}}}}}}),
    ] {
        let server = github_comments_server(ResponseTemplate::new(200).set_body_json(body)).await;
        assert!(github_comments(&server).await.is_err());
    }
}

#[tokio::test]
async fn github_only_access_errors_allow_graphql_fallback() {
    for kind in ["FORBIDDEN", "NOT_FOUND", "INSUFFICIENT_SCOPES"] {
        let server = github_comments_server(ResponseTemplate::new(200).set_body_json(json!({
            "errors":[{"type":kind}], "data":null
        })))
        .await;
        assert!(github_comments(&server).await.is_ok());
    }
}

#[tokio::test]
async fn github_access_error_on_a_later_thread_page_never_falls_back_to_rest() {
    // Page one carries a resolved thread. Falling back to REST when page two
    // answers 403 would report that thread unresolved.
    let mut first = fixture(GH_THREADS);
    first["data"]["repository"]["pullRequest"]["reviewThreads"]["pageInfo"]["hasNextPage"] =
        json!(true);
    let server = github_comments_server(
        ResponseTemplate::new(403).set_body_json(json!({"message": "Forbidden"})),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    assert!(github_comments(&server).await.is_err());
}

#[tokio::test]
async fn github_another_workflows_same_named_cancellation_survives() {
    let mut runs = fixture(GH_RUNS_SUPERSEDED);
    runs["check_runs"][1]["name"] = json!("release-dry-run");
    let server = github_server(
        ResponseTemplate::new(200).set_body_json(runs),
        ok(GH_STATUS_VERCEL),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/actions/runs"),
        ok(GH_WORKFLOW_RUNS),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(checks.failed, 1);
    assert!(checks.checks.iter().any(
        |c| c.name == "release-dry-run" && c.details_url.as_deref().unwrap().ends_with("/1992")
    ));
}

#[tokio::test]
async fn github_superseded_cancellation_cannot_mask_a_failed_status_or_drop_a_required_run() {
    let mut runs = fixture(GH_RUNS_SUPERSEDED);
    runs["check_runs"][1]["name"] = json!("Vercel");
    let mut status = fixture(GH_STATUS_VERCEL);
    status["statuses"][0]["state"] = json!("failure");
    let server = github_server(
        ResponseTemplate::new(200).set_body_json(runs),
        ResponseTemplate::new(200).set_body_json(status),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/actions/runs"),
        ok(GH_WORKFLOW_RUNS),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert!(
        checks
            .checks
            .iter()
            .any(|c| c.name == "Vercel" && c.status == ForgeCheckStatus::Failure)
    );
    mount_get(
        &server,
        format!("{GH_BASE}/branches/main/protection/required_status_checks"),
        ok(r#"{"contexts":["Vercel"]}"#),
    )
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert!(checks.checks.iter().any(|c| c.name == "Vercel"
        && c.status == ForgeCheckStatus::Cancelled
        && c.required == Some(true)));
}

/// The rule reads of a Gitea PR whose branch read answers once with the
/// `deploy-?` rule and then as given, and whose admin-only protection read
/// answers as given.
async fn gitea_rule_server(
    branch_after: ResponseTemplate,
    protection: ResponseTemplate,
) -> MockServer {
    let server = gitea_server(ok(GT_HISTORY).insert_header("x-total-count", "5")).await;
    let branch = "/api/v1/repos/acme/widget/branches/main";
    Mock::given(method("GET"))
        .and(path(branch))
        .respond_with(ok(GT_BRANCH))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_get(&server, branch.into(), branch_after).await;
    mount_get(
        &server,
        "/api/v1/repos/acme/widget/branch_protections/main".into(),
        protection,
    )
    .await;
    server
}

fn forbidden() -> ResponseTemplate {
    ResponseTemplate::new(403).set_body_json(json!({"message": "user should be an admin"}))
}

#[tokio::test]
async fn gitea_losing_the_rule_read_cannot_turn_a_pending_poll_into_a_pass() {
    // The branch read fails and the token cannot read the protection rule:
    // before, both were "no rule", the placeholder went away and the PR read
    // as passing for that poll.
    let cases = [
        (bad_gateway(), forbidden()),
        (
            ResponseTemplate::new(429).insert_header("retry-after", "30"),
            forbidden(),
        ),
        // An old branch answer without the rule fields falls back to the
        // protection read, whose own outage is not "no rule" either.
        (
            ResponseTemplate::new(200).set_body_json(json!({"name": "main", "protected": true})),
            bad_gateway(),
        ),
    ];
    for (branch, protection) in cases {
        let server = gitea_rule_server(branch, protection).await;
        let first = gitea_checks(&server).await.unwrap();
        assert_eq!(first.state, ForgeChecksState::Pending);
        assert!(
            first
                .checks
                .iter()
                .any(|c| c.name == "deploy-?" && c.expected == Some(true))
        );
        let second = gitea_checks(&server).await;
        assert!(second.is_err(), "{second:?}");
    }
}

#[tokio::test]
async fn gitea_a_rule_the_token_cannot_see_is_no_rule() {
    // No branch (404) and no admin access to the protection rule (403): that
    // answer is the same on every poll, so it reads as "required unknown".
    for branch in [ResponseTemplate::new(404), forbidden()] {
        let server = gitea_rule_server(branch, forbidden()).await;
        gitea_checks(&server).await.unwrap();
        let checks = gitea_checks(&server).await.unwrap();
        assert_eq!(
            checks.state,
            ForgeChecksState::Passing,
            "{:?}",
            checks.checks
        );
        assert!(checks.checks.iter().all(|c| c.required.is_none()));
    }
}

#[tokio::test]
async fn gitea_malformed_rule_is_an_error() {
    for body in [
        json!({"enable_status_check": "yes"}),
        json!({"enable_status_check": true, "status_check_contexts": "ci"}),
        json!({"enable_status_check": true, "status_check_contexts": [7]}),
    ] {
        let server =
            gitea_rule_server(ResponseTemplate::new(200).set_body_json(body), forbidden()).await;
        gitea_checks(&server).await.unwrap();
        assert!(matches!(
            gitea_checks(&server).await,
            Err(ForgeError::Parse(_))
        ));
    }
}

/// A Gitea status history of `total` rows, one context each, served 50 per
/// page; the oldest row is a failure.
async fn gitea_long_history(total: usize) -> MockServer {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/acme/widget";
    mount_get(&server, format!("{base}/pulls/5"), ok(GT_PR)).await;
    let rows: Vec<Value> = (0..total)
        .map(|index| {
            let status = if index + 1 == total {
                "failure"
            } else {
                "success"
            };
            json!({"id": 100_000 - index, "status": status, "context": format!("job-{index}"),
                   "description": null, "target_url": null,
                   "created_at": "2026-11-12T10:00:00Z", "updated_at": "2026-11-12T10:00:00Z"})
        })
        .collect();
    for (index, chunk) in rows.chunks(50).enumerate() {
        Mock::given(method("GET"))
            .and(path(format!("{base}/commits/abc123/statuses")))
            .and(query_param("page", (index + 1).to_string()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-total-count", total.to_string())
                    .set_body_json(chunk),
            )
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn gitea_long_status_history_is_read_in_full() {
    // A matrix with re-runs passes 300 rows; the history is read to its
    // stated total, and the oldest row on the last page still counts.
    let server = gitea_long_history(320).await;
    let checks = gitea_checks(&server).await.unwrap();
    assert_eq!(checks.total, 320);
    assert_eq!(checks.failed, 1);
    assert_eq!(checks.state, ForgeChecksState::Failing);
}

#[tokio::test]
async fn gitea_history_longer_than_rein_reads_is_an_error() {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/acme/widget";
    mount_get(&server, format!("{base}/pulls/5"), ok(GT_PR)).await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/commits/abc123/statuses")))
        .respond_with(ok(GT_HISTORY).insert_header("x-total-count", "5001"))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        gitea_checks(&server).await,
        Err(ForgeError::Parse(_))
    ));
}

#[tokio::test]
async fn gitea_missing_combined_status_list_is_an_error() {
    let server = gitea_server(ResponseTemplate::new(200).set_body_json(json!([]))).await;
    mount_get(
        &server,
        "/api/v1/repos/acme/widget/commits/abc123/status".into(),
        ResponseTemplate::new(200).set_body_json(json!({"state": "success", "statuses": {}})),
    )
    .await;
    assert!(matches!(
        gitea_checks(&server).await,
        Err(ForgeError::Parse(_))
    ));
    // `null` is Gitea's empty list.
    let server = gitea_server(ResponseTemplate::new(200).set_body_json(json!([]))).await;
    mount_get(
        &server,
        "/api/v1/repos/acme/widget/commits/abc123/status".into(),
        ResponseTemplate::new(200).set_body_json(json!({"state": "", "statuses": null})),
    )
    .await;
    assert_eq!(gitea_checks(&server).await.unwrap().total, 0);
}

fn github_rules_page(server: &MockServer, page: u32, rules: Value, more: bool) -> Mock {
    let mut response = ResponseTemplate::new(200).set_body_json(rules);
    if more {
        response = response.insert_header(
            "link",
            format!(
                "<{}{GH_BASE}/rules/branches/main?per_page=100&page={}>; rel=\"next\"",
                server.uri(),
                page + 1
            )
            .as_str(),
        );
    }
    let mock = Mock::given(method("GET")).and(path(format!("{GH_BASE}/rules/branches/main")));
    if page == 1 {
        mock.and(query_param("per_page", "100"))
            .respond_with(response)
    } else {
        mock.and(query_param("page", page.to_string()))
            .respond_with(response)
            .with_priority(1)
    }
}

#[tokio::test]
async fn github_required_status_rule_on_a_later_rules_page_still_gates() {
    let server = github_server(
        ok(r#"{"total_count":0,"check_runs":[]}"#),
        ok(GH_STATUS_VERCEL),
    )
    .await;
    let other: Vec<Value> = (0..100)
        .map(|id| json!({"type": "pull_request", "ruleset_id": id, "parameters": {}}))
        .collect();
    github_rules_page(&server, 1, json!(other), true)
        .mount(&server)
        .await;
    github_rules_page(
        &server,
        2,
        json!([{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"test"}]}}]),
        false,
    )
    .mount(&server)
    .await;
    let checks = github_checks(&server).await.unwrap();
    assert_eq!(
        checks.state,
        ForgeChecksState::Pending,
        "{:?}",
        checks.checks
    );
    assert!(
        checks
            .checks
            .iter()
            .any(|c| c.name == "test" && c.expected == Some(true))
    );
}

#[tokio::test]
async fn github_incomplete_rules_pages_are_an_error() {
    // A failed or missing later page.
    for later in [bad_gateway(), ResponseTemplate::new(404), forbidden()] {
        let server = github_server(
            ok(r#"{"total_count":0,"check_runs":[]}"#),
            ok(GH_STATUS_VERCEL),
        )
        .await;
        github_rules_page(&server, 1, json!([]), true)
            .mount(&server)
            .await;
        Mock::given(path(format!("{GH_BASE}/rules/branches/main")))
            .and(query_param("page", "2"))
            .respond_with(later)
            .with_priority(1)
            .mount(&server)
            .await;
        assert!(github_checks(&server).await.is_err());
    }
    // More pages than rein reads.
    let server = github_server(
        ok(r#"{"total_count":0,"check_runs":[]}"#),
        ok(GH_STATUS_VERCEL),
    )
    .await;
    Mock::given(path(format!("{GH_BASE}/rules/branches/main")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([]))
                .insert_header(
                    "link",
                    format!(
                        "<{}{GH_BASE}/rules/branches/main?per_page=100&page=2>; rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                ),
        )
        .expect(10)
        .mount(&server)
        .await;
    assert!(matches!(
        github_checks(&server).await,
        Err(ForgeError::Parse(_))
    ));
}

#[tokio::test]
async fn github_failed_workflow_runs_read_fails_the_list_instead_of_reviving_a_cancellation() {
    let server = github_server(
        ok(GH_RUNS_SUPERSEDED),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/actions/runs")))
        .respond_with(ok(GH_WORKFLOW_RUNS))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_get(&server, format!("{GH_BASE}/actions/runs"), bad_gateway()).await;
    let first = github_checks(&server).await.unwrap();
    assert!(
        first
            .checks
            .iter()
            .all(|c| c.name != "build (${{ matrix.os }})")
    );
    // The superseded cancellation does not come back as a fresh failure.
    assert!(matches!(
        github_checks(&server).await,
        Err(ForgeError::Network(_))
    ));
}

#[tokio::test]
async fn github_incomplete_or_malformed_workflow_runs_are_an_error() {
    let mut short = fixture(GH_WORKFLOW_RUNS);
    short["total_count"] = json!(150);
    for body in [short, json!({"total_count": 0})] {
        let server = github_server(
            ok(GH_RUNS_SUPERSEDED),
            ok(r#"{"total_count": 0, "statuses": []}"#),
        )
        .await;
        mount_get(
            &server,
            format!("{GH_BASE}/actions/runs"),
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        assert!(matches!(
            github_checks(&server).await,
            Err(ForgeError::Parse(_))
        ));
    }
    // No Actions (404) is stable: the cancellation stays a failure.
    let server = github_server(
        ok(GH_RUNS_SUPERSEDED),
        ok(r#"{"total_count": 0, "statuses": []}"#),
    )
    .await;
    mount_get(
        &server,
        format!("{GH_BASE}/actions/runs"),
        ResponseTemplate::new(404),
    )
    .await;
    assert_eq!(
        github_checks(&server).await.unwrap().state,
        ForgeChecksState::Failing
    );
}

#[tokio::test]
async fn gitlab_malformed_pipeline_list_is_an_error_not_no_pipeline() {
    let mut mr = fixture(GL_MR);
    mr["head_pipeline"] = Value::Null;
    for (body, ok_empty) in [(json!({"message": "oops"}), false), (json!([]), true)] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(mr.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let result = gitlab_checks(&server).await;
        if ok_empty {
            assert_eq!(result.unwrap().total, 0);
        } else {
            assert!(matches!(result, Err(ForgeError::Parse(_))), "{result:?}");
        }
    }
}

#[tokio::test]
async fn github_a_revalidated_rules_page_still_reads_the_pages_after_it() {
    // GitHub's 304 carries no `Link` header. If the rules pager sent
    // conditional requests, a revalidated page one would read as the last
    // page and the required rule on page two would vanish for one poll.
    let server = github_server(
        ok(r#"{"total_count":0,"check_runs":[]}"#),
        ok(GH_STATUS_VERCEL),
    )
    .await;
    let other: Vec<Value> = (0..100)
        .map(|id| json!({"type": "pull_request", "ruleset_id": id, "parameters": {}}))
        .collect();
    let next = format!(
        "<{}{GH_BASE}/rules/branches/main?per_page=100&page=2>; rel=\"next\"",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/rules/branches/main")))
        .and(query_param("per_page", "100"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!(other))
                .insert_header("etag", "\"rules-page-1\"")
                .insert_header("link", next.as_str()),
        )
        .mount(&server)
        .await;
    // A conditional request for page one answers 304, with no `Link`.
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/rules/branches/main")))
        .and(header_exists("if-none-match"))
        .respond_with(ResponseTemplate::new(304).insert_header("etag", "\"rules-page-1\""))
        .with_priority(2)
        .mount(&server)
        .await;
    github_rules_page(
        &server,
        2,
        json!([{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"test"}]}}]),
        false,
    )
    .mount(&server)
    .await;

    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    for poll in 1..=2 {
        let checks = client.list_checks(&repo, 42).await.unwrap();
        assert_eq!(
            checks.state,
            ForgeChecksState::Pending,
            "poll {poll}: {:?}",
            checks.checks
        );
        assert!(
            checks
                .checks
                .iter()
                .any(|c| c.name == "test" && c.expected == Some(true)),
            "poll {poll}: {:?}",
            checks.checks
        );
    }
}

fn gitlab_job(id: usize, status: &str) -> Value {
    json!({"id": id, "name": format!("job-{id}"), "status": status, "allow_failure": false,
           "web_url": null, "started_at": null, "finished_at": null, "duration": null,
           "failure_reason": null})
}

/// Serves pipeline 77's jobs as `pages` pages of 100, each stating the total
/// `totals[page - 1]` and linking the next page.
async fn gitlab_paged_jobs(pages: usize, totals: &[u64], last_status: &str) -> MockServer {
    let server = gitlab_server(ResponseTemplate::new(404)).await;
    for page in 1..=pages {
        let jobs: Vec<Value> = (0..100)
            .map(|row| {
                let id = (page - 1) * 100 + row + 1;
                let status = if page == pages && row == 99 {
                    last_status
                } else {
                    "success"
                };
                gitlab_job(id, status)
            })
            .collect();
        let total = totals[page - 1];
        let mut response = ResponseTemplate::new(200)
            .set_body_json(jobs)
            .insert_header("x-total", total.to_string().as_str())
            .insert_header("x-total-pages", total.div_ceil(100).to_string().as_str());
        if page < pages {
            let next = format!(
                "<{}/api/v4/projects/acme%2Fwidget/pipelines/77/jobs?per_page=100&page={}>; rel=\"next\"",
                server.uri(),
                page + 1
            );
            response = response.insert_header("link", next.as_str());
        }
        let mock = Mock::given(method("GET")).and(path_regex(r"/pipelines/77/jobs$"));
        let mock = if page == 1 {
            mock.and(query_param("per_page", "100"))
                .respond_with(response)
                .with_priority(2)
        } else {
            mock.and(query_param("page", page.to_string()))
                .respond_with(response)
                .with_priority(1)
        };
        mock.mount(&server).await;
    }
    server
}

#[tokio::test]
async fn gitlab_pipeline_with_more_than_500_jobs_is_read_in_full() {
    // 700 jobs over seven pages; the only failure is the very last job.
    let server = gitlab_paged_jobs(7, &[700; 7], "failed").await;
    let checks = gitlab_checks(&server).await.unwrap();
    assert_eq!(checks.total, 700);
    assert_eq!(checks.failed, 1);
    assert_eq!(checks.state, ForgeChecksState::Failing);

    let server = gitlab_paged_jobs(7, &[700; 7], "success").await;
    assert_eq!(
        gitlab_checks(&server).await.unwrap().state,
        ForgeChecksState::Passing
    );
}

#[tokio::test]
async fn gitlab_changing_or_oversized_job_total_is_an_error() {
    // A job added between pages: the total moves from 600 to 601.
    let server = gitlab_paged_jobs(6, &[600, 600, 601, 601, 601, 601], "success").await;
    let result = gitlab_checks(&server).await;
    assert!(matches!(result, Err(ForgeError::Parse(_))), "{result:?}");

    // A list that ends before its stated total.
    let server = gitlab_paged_jobs(6, &[650; 6], "success").await;
    let result = gitlab_checks(&server).await;
    assert!(matches!(result, Err(ForgeError::Parse(_))), "{result:?}");

    // More jobs than rein reads fails on page one.
    let server = gitlab_paged_jobs(1, &[5_001], "success").await;
    let result = gitlab_checks(&server).await;
    assert!(matches!(result, Err(ForgeError::Parse(_))), "{result:?}");
}

#[tokio::test]
async fn a_blocked_watch_reads_rules_and_cancelled_workflows_once() {
    let server = github_server(
        ok(GH_RUNS_SUPERSEDED),
        ok(r#"{"total_count":0,"statuses":[]}"#),
    )
    .await;
    let mut pr = fixture(GH_PR);
    pr["mergeable_state"] = json!("blocked");
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}/pulls/42")))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .with_priority(1)
        .mount(&server)
        .await;
    for (suffix, response) in [
        ("rules/branches/main", ok("[]")),
        (
            "branches/main/protection/required_status_checks",
            ok(r#"{"strict":false,"contexts":[]}"#),
        ),
        ("actions/runs", ok(GH_WORKFLOW_RUNS)),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("{GH_BASE}/{suffix}")))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    rein_forge::pr_snapshot(async {
        client.checked_commit(&repo, 42).await.unwrap();
        let signals = client.watch_signals(&repo, 42).await.unwrap();
        assert_eq!(signals.rebase_required, Some(false));
        assert_eq!(
            signals.workflows,
            rein_forge::WorkflowRuns::Unfinished(vec![])
        );
    })
    .await;
}
