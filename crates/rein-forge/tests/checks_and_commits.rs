//! Required marks, log links, re-run and the commits list, against recorded
//! API responses.
//!
//! The fixtures under `tests/fixtures/` are trimmed API responses with the
//! provider's own field names. The Gitea ones were recorded from the Docker
//! Gitea that `scripts/test-forges.sh` starts (and are re-checked against it
//! by the live test there); the GitHub and GitLab ones follow those
//! providers' published REST schemas.

use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient};
use rein_protocol::{ForgeCheckStatus, ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(raw: &str) -> Value {
    serde_json::from_str(raw).expect("fixture is JSON")
}

fn ok(raw: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(fixture(raw))
}

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

const GH_PR: &str = include_str!("fixtures/github_pr_42.json");
const GH_RUNS: &str = include_str!("fixtures/github_check_runs.json");
const GH_PROTECTION: &str = include_str!("fixtures/github_required_status_checks.json");
const GH_RULES: &str = include_str!("fixtures/github_branch_rules.json");
const GH_COMMITS: &str = include_str!("fixtures/github_pull_commits.json");
const GL_MR: &str = include_str!("fixtures/gitlab_mr_7.json");
const GL_JOBS: &str = include_str!("fixtures/gitlab_pipeline_jobs.json");
const GL_COMMITS: &str = include_str!("fixtures/gitlab_mr_commits.json");
const GT_PR: &str = include_str!("fixtures/gitea_pr_5.json");
const GT_STATUSES: &str = include_str!("fixtures/gitea_statuses.json");
const GT_PROTECTION: &str = include_str!("fixtures/gitea_branch_protection.json");
const GT_COMMITS: &str = include_str!("fixtures/gitea_pr_commits.json");

async fn github_server(protection: ResponseTemplate, rules: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    let base = "/api/v3/repos/acme/widget";
    Mock::given(method("GET"))
        .and(path(format!("{base}/pulls/42")))
        .respond_with(ok(GH_PR))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{base}/commits/9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d/check-runs"
        )))
        .respond_with(ok(GH_RUNS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{base}/commits/9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d/status"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"total_count": 0, "statuses": []})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{base}/branches/main/protection/required_status_checks"
        )))
        .respond_with(protection)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/rules/branches/main")))
        .respond_with(rules)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn github_marks_required_checks_and_links_the_log() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let checks = client
        .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();

    let by_name = |name: &str| checks.checks.iter().find(|c| c.name == name).unwrap();
    // `build` comes from branch protection, `test` from the ruleset: both
    // sources are read and merged.
    assert_eq!(by_name("build").required, Some(true));
    assert_eq!(by_name("test").required, Some(true));
    assert_eq!(by_name("lint").required, Some(false));
    // View log opens the check run's page, which shows the log.
    assert_eq!(
        by_name("test").details_url.as_deref(),
        Some("https://github.com/acme/widget/runs/1002")
    );
    assert_eq!(by_name("test").status, ForgeCheckStatus::Failure);
    assert!(checks.rerun.supported);
    assert!(checks.rerun.reason.is_none());
    // The page then names the commit whose checks it showed.
    assert!(checks.rerun.at_head);
}

#[tokio::test]
async fn github_required_is_unknown_when_the_rules_cannot_be_read() {
    let forbidden = || {
        ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "message": "Resource not accessible by personal access token"
        }))
    };
    let server = github_server(forbidden(), forbidden()).await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let checks = client
        .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    // Unknown is `None`, not `false`: the UI must not call a required check
    // optional because the token could not see the rule.
    assert!(checks.checks.iter().all(|check| check.required.is_none()));
}

#[tokio::test]
async fn github_rerun_rerequests_each_failing_suite_once() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    // `test` and `lint` share suite 12: one request, not two. Passing and
    // skipped suites are left alone (their mocks are absent, so a stray call
    // would fail the test with a 404).
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/check-suites/12/rerequest"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let requested = client
        .rerun_failed_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(requested, 1);
}

#[tokio::test]
async fn github_rerun_with_nothing_failed_is_a_conflict() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let mut runs = fixture(GH_RUNS);
    for run in runs["check_runs"].as_array_mut().unwrap() {
        run["conclusion"] = Value::String("success".into());
    }
    // A later, more specific mock wins over the shared one.
    Mock::given(method("GET"))
        .and(path_regex(r"/check-runs$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(runs))
        .with_priority(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let error = client
        .rerun_failed_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
}

/// The head every guarded re-run below was decided from.
const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
/// The commit someone pushes meanwhile.
const PUSHED: &str = "1111111111111111111111111111111111111111";

/// Answers a PR or MR read with `first` once and with `then` from there on.
async fn moving(server: &MockServer, route: &str, first: Value, then: Value) {
    Mock::given(method("GET"))
        .and(path_regex(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(then))
        .with_priority(2)
        .mount(server)
        .await;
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
async fn github_guarded_rerun_stops_when_a_push_lands_between_its_reads() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let mut pushed = fixture(GH_PR);
    pushed["head"]["sha"] = json!(PUSHED);
    moving(&server, r"/pulls/42$", fixture(GH_PR), pushed).await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());

    // The head matches at first, and its failed runs are read.
    let error = client
        .rerun_failed_checks_at(&repo, 42, HEAD)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains(PUSHED), "{error}");
    // The new head's checks are never looked at, let alone re-run.
    let requests = server.received_requests().await.expect("requests");
    assert!(
        requests
            .iter()
            .any(|request| request.url.path().contains(HEAD))
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.url.path().contains(PUSHED))
    );
    assert_eq!(writes(&server).await, 0);
}

#[tokio::test]
async fn github_guarded_rerun_finds_a_failure_past_the_first_hundred_runs() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let run = |id: u64, conclusion: &str, suite: u64| {
        json!({"id": id, "name": format!("job-{id}"), "status": "completed",
               "conclusion": conclusion, "check_suite": {"id": suite}})
    };
    let first: Vec<Value> = (0..100).map(|id| run(id, "success", 11)).collect();
    for (page, runs) in [("1", first), ("2", vec![run(100, "failure", 99)])] {
        Mock::given(method("GET"))
            .and(path_regex(r"/check-runs$"))
            .and(query_param("page", page))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"total_count": 101, "check_runs": runs})),
            )
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/check-suites/99/rerequest"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let requested = client
        .rerun_failed_checks_at(&repo(ForgeKind::GitHub, &server.uri()), 42, HEAD)
        .await
        .unwrap();
    assert_eq!(requested, 1);
}

#[tokio::test]
async fn github_lists_commits_oldest_first_with_title_and_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42/commits"))
        .respond_with(ok(GH_COMMITS))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "ghp_test", 120).unwrap();
    let commits = client
        .list_commits(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(commits.commits.len(), 2);
    assert!(!commits.truncated);
    let first = &commits.commits[0];
    assert_eq!(first.title, "Add a failing test");
    assert_eq!(
        first.body.as_deref(),
        Some("Reproduces the panic on empty input.")
    );
    assert_eq!(first.author, "Alice Example");
    assert_eq!(first.author_login.as_deref(), Some("alice"));
    assert!(first.authored_at.is_some());
    assert!(
        first
            .web_url
            .as_deref()
            .is_some_and(|url| url.ends_with("1111111111111111111111111111111111111111"))
    );
    assert_eq!(commits.commits[1].title, "Fix the panic");
    assert!(commits.commits[1].body.is_none());
}

async fn gitlab_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/merge_requests/7$"))
        .respond_with(ok(GL_MR))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/77/jobs$"))
        .respond_with(ok(GL_JOBS))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn gitlab_requires_jobs_that_may_not_fail() {
    let server = gitlab_server().await;
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let checks = client
        .list_checks(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .unwrap();
    let by_name = |name: &str| checks.checks.iter().find(|c| c.name == name).unwrap();
    assert_eq!(by_name("build").required, Some(true));
    assert_eq!(by_name("test").required, Some(true));
    assert_eq!(
        by_name("lint").required,
        Some(false),
        "allow_failure jobs are optional"
    );
    assert_eq!(
        by_name("test").details_url.as_deref(),
        Some("https://gitlab.example.test/acme/widget/-/jobs/902")
    );
    assert!(checks.rerun.supported);
}

#[tokio::test]
async fn gitlab_rerun_retries_the_head_pipeline() {
    let server = gitlab_server().await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/77/retry$"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"id": 77, "status": "running"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let requested = client
        .rerun_failed_checks(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .unwrap();
    // Only `test` failed the pipeline: the allow-failure `lint` passed it
    // "with warnings", so it is not counted (the retry re-queues it anyway).
    assert_eq!(requested, 1);
}

/// MR !7 at `head`, naming this pipeline as its head pipeline.
fn gitlab_mr(head: &str, pipeline: Value) -> Value {
    let mut mr = fixture(GL_MR);
    mr["sha"] = json!(head);
    mr["head_pipeline"] = pipeline;
    mr
}

/// Accepts a retry of pipeline 77 and of no other.
async fn gitlab_retry(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines/77/retry$"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"id": 77, "status": "running"})),
        )
        .expect(times)
        .mount(server)
        .await;
}

const GL_MR_ROUTE: &str = r"^/api/v4/projects/[^/]+/merge_requests/7$";

#[tokio::test]
async fn gitlab_guarded_rerun_stops_when_a_push_lands_between_its_reads() {
    let server = gitlab_server().await;
    moving(
        &server,
        GL_MR_ROUTE,
        gitlab_mr(HEAD, json!({"id": 77, "status": "failed", "sha": HEAD})),
        gitlab_mr(
            PUSHED,
            json!({"id": 78, "status": "running", "sha": PUSHED}),
        ),
    )
    .await;
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let error = client
        .rerun_failed_checks_at(&repo(ForgeKind::GitLab, &server.uri()), 7, HEAD)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains(PUSHED), "{error}");
    assert_eq!(writes(&server).await, 0);
}

#[tokio::test]
async fn gitlab_guarded_rerun_skips_the_previous_commits_pipeline() {
    let server = gitlab_server().await;
    // GitLab has not moved `head_pipeline` to the new head yet.
    let mr = gitlab_mr(
        HEAD,
        json!({"id": 76, "status": "failed", "sha": PUSHED, "ref": "alice/fix"}),
    );
    moving(&server, GL_MR_ROUTE, mr.clone(), mr).await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v4/projects/[^/]+/pipelines$"))
        .and(query_param("sha", HEAD))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"id": 77, "status": "failed", "sha": HEAD}])),
        )
        .mount(&server)
        .await;
    gitlab_retry(&server, 1).await;
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let requested = client
        .rerun_failed_checks_at(&repo(ForgeKind::GitLab, &server.uri()), 7, HEAD)
        .await
        .unwrap();
    assert_eq!(requested, 1);
}

#[tokio::test]
async fn gitlab_guarded_rerun_checks_what_a_merged_results_pipeline_merged() {
    const MERGE: &str = "2222222222222222222222222222222222222222";
    const TARGET: &str = "3333333333333333333333333333333333333333";
    for (source, retried) in [(HEAD, true), (PUSHED, false)] {
        let server = gitlab_server().await;
        let mr = gitlab_mr(
            HEAD,
            json!({"id": 77, "status": "failed", "sha": MERGE,
                   "ref": "refs/merge-requests/7/merge"}),
        );
        moving(&server, GL_MR_ROUTE, mr.clone(), mr).await;
        Mock::given(method("GET"))
            .and(path_regex(format!(
                r"^/api/v4/projects/[^/]+/repository/commits/{MERGE}$"
            )))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id": MERGE, "parent_ids": [TARGET, source]})),
            )
            .mount(&server)
            .await;
        gitlab_retry(&server, u64::from(retried)).await;
        let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
        let checks = client
            .list_checks(&repo(ForgeKind::GitLab, &server.uri()), 7)
            .await
            .unwrap();
        assert_eq!(checks.head_sha, HEAD);
        assert_eq!(checks.total > 0, retried, "only the tested head has jobs");
        if !retried {
            let unpinned = client
                .rerun_failed_checks(&repo(ForgeKind::GitLab, &server.uri()), 7)
                .await;
            assert!(matches!(unpinned, Err(ForgeError::Conflict(_))));
        }
        let result = client
            .rerun_failed_checks_at(&repo(ForgeKind::GitLab, &server.uri()), 7, HEAD)
            .await;
        if retried {
            assert_eq!(result.unwrap(), 1);
        } else {
            assert!(matches!(result, Err(ForgeError::Conflict(_))), "{result:?}");
        }
    }
}

#[tokio::test]
async fn gitlab_commits_are_reversed_to_oldest_first() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/[^/]+/merge_requests/7/commits$",
        ))
        .respond_with(ok(GL_COMMITS))
        .mount(&server)
        .await;
    let client = GitLabClient::new(&server.uri(), "glpat-test", 120).unwrap();
    let commits = client
        .list_commits(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .unwrap();
    let titles: Vec<&str> = commits.commits.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Add a failing test", "Fix the panic"]);
    assert_eq!(
        commits.commits[0].body.as_deref(),
        Some("Reproduces the panic on empty input.")
    );
    assert_eq!(commits.commits[0].author, "Alice Example");
}

async fn gitea_server(protection: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/acme/widget";
    Mock::given(method("GET"))
        .and(path(format!("{base}/pulls/5")))
        .respond_with(ok(GT_PR))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/commits/abc123/statuses")))
        .respond_with(ok(GT_STATUSES).insert_header("x-total-count", "2"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/branch_protections/main")))
        .respond_with(protection)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn gitea_marks_required_statuses_from_branch_protection() {
    for kind in [ForgeKind::Gitea, ForgeKind::Forgejo] {
        let server = gitea_server(ok(GT_PROTECTION)).await;
        let client = GiteaClient::new(kind, &server.uri(), "token", 120).unwrap();
        let checks = client
            .list_checks(&repo(kind, &server.uri()), 5)
            .await
            .unwrap();
        let by_name = |name: &str| checks.checks.iter().find(|c| c.name == name).unwrap();
        assert_eq!(by_name("ci/test").required, Some(true));
        assert_eq!(by_name("ci/lint").required, Some(false));
        assert_eq!(
            by_name("ci/test").details_url.as_deref(),
            Some("https://gitea.example.test/acme/widget/actions/runs/9/jobs/1")
        );
        // Commit statuses have no re-run API: the action is hidden, with the
        // reason the tooltip shows.
        assert!(!checks.rerun.supported);
        assert!(
            checks
                .rerun
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("commit statuses")),
            "{:?}",
            checks.rerun
        );
        let error = client
            .rerun_failed_checks(&repo(kind, &server.uri()), 5)
            .await
            .unwrap_err();
        assert!(matches!(error, ForgeError::Unsupported(_)), "{error:?}");
    }
}

#[tokio::test]
async fn gitea_required_is_unknown_without_admin_access_to_the_rule() {
    let server = gitea_server(ResponseTemplate::new(403).set_body_json(serde_json::json!({
        "message": "token does not have at least one of required scope(s)"
    })))
    .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let checks = client
        .list_checks(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap();
    assert!(checks.checks.iter().all(|check| check.required.is_none()));
}

#[tokio::test]
async fn gitea_commits_are_reversed_to_oldest_first() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls/5/commits"))
        .respond_with(ok(GT_COMMITS))
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), "token", 120).unwrap();
    let commits = client
        .list_commits(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .unwrap();
    // Recorded from Gitea 1.22, which answers newest first.
    let titles: Vec<&str> = commits.commits.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["add the feature file", "add the second file"]);
    assert_eq!(
        commits.commits[1].body.as_deref(),
        Some("It has a body line.")
    );
    assert_eq!(
        commits.commits[1].author_login.as_deref(),
        Some("rein-admin")
    );
    assert_eq!(commits.commits[1].sha.len(), 40);
}

const TEST_MERGE: &str = "2222222222222222222222222222222222222222";

async fn test_merge_server(rollup: Value, conclusion: &str, moves: bool) -> MockServer {
    merge_server(rollup, conclusion, moves, true).await
}

async fn merge_server(
    rollup: Value,
    conclusion: &str,
    moves: bool,
    initially_present: bool,
) -> MockServer {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let mut pr = fixture(GH_PR);
    pr["merge_commit_sha"] = json!(TEST_MERGE);
    let base = pr["base"]["sha"].clone();
    let mut later = pr.clone();
    if !initially_present {
        pr["merge_commit_sha"] = Value::Null;
    }
    if moves {
        later["base"]["sha"] = json!(PUSHED);
    }
    moving(&server, r"/pulls/42$", pr, later).await;
    Mock::given(method("POST")).and(path("/api/graphql")).respond_with(
        ResponseTemplate::new(200).set_body_json(json!({"data":{"repository":{"pullRequest":{
            "headRefOid":HEAD, "baseRefOid":base, "baseRefName":"main", "state":"OPEN", "isDraft":false,
            "potentialMergeCommit":{"oid":TEST_MERGE,"parents":{"nodes":[{"oid":PUSHED},{"oid":HEAD}]},"statusCheckRollup":rollup}
        }}}}))).mount(&server).await;
    for (endpoint, body) in [
        (
            "check-runs",
            json!({"total_count":2,"check_runs":[
                {"name":"build","status":"completed","conclusion":"success"},
                {"name":"test","status":"completed","conclusion":conclusion,"check_suite":{"id":99}}
            ]}),
        ),
        ("status", json!({"total_count":0,"statuses":[]})),
    ] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v3/repos/acme/widget/commits/{TEST_MERGE}/{endpoint}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn github_uses_only_the_checked_test_merge_but_keeps_the_pr_head() {
    for (rollup, conclusion, count, failed) in [
        (json!({"state":"SUCCESS"}), "success", 2, 0),
        (json!({"state":"FAILURE"}), "failure", 2, 1),
        (
            Value::Null,
            "success",
            fixture(GH_RUNS)["total_count"].as_u64().unwrap() as u32,
            2,
        ),
    ] {
        let server = test_merge_server(rollup, conclusion, false).await;
        let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
        let checks = client
            .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
            .await
            .unwrap();
        assert_eq!(checks.head_sha, HEAD);
        assert_eq!((checks.total, checks.failed), (count, failed));
    }
}

#[tokio::test]
async fn an_unusable_test_merge_keeps_the_heads_checks() {
    for commit in [
        json!({"oid":TEST_MERGE,"statusCheckRollup":{"state":"SUCCESS"},
               "parents":{"nodes":[{"oid":PUSHED}]}}),
        json!({"oid":PUSHED,"statusCheckRollup":{"state":"SUCCESS"},
               "parents":{"nodes":[{"oid":HEAD}]}}),
        json!({"oid":TEST_MERGE,"statusCheckRollup":null}),
    ] {
        let server = test_merge_server(Value::Null, "success", false).await;
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"data":{"repository":{"pullRequest":{
                    "headRefOid":HEAD, "potentialMergeCommit":commit
                }}}}),
            ))
            .with_priority(1)
            .mount(&server)
            .await;
        let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
        let (checks, target) = client
            .checked_commit(&repo(ForgeKind::GitHub, &server.uri()), 42)
            .await
            .unwrap();
        assert_eq!(target, HEAD);
        assert_eq!(checks.failed, 2);
    }
}

#[tokio::test]
async fn github_reruns_only_the_selected_suite_and_refuses_a_changed_base() {
    for moves in [true, false] {
        let server = test_merge_server(json!({"state":"FAILURE"}), "failure", moves).await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/check-suites/99/rerequest"))
            .respond_with(ResponseTemplate::new(201))
            .expect(u64::from(!moves))
            .mount(&server)
            .await;
        let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
        let result = client
            .rerun_failed_checks_at(&repo(ForgeKind::GitHub, &server.uri()), 42, HEAD)
            .await;
        assert_eq!(result.is_ok(), !moves, "{result:?}");
    }
}

#[tokio::test]
async fn closed_pr_ignores_the_final_merge_and_partial_test_merge_fails_closed() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let mut closed = fixture(GH_PR);
    closed["state"] = json!("closed");
    closed["merge_commit_sha"] = json!(TEST_MERGE);
    moving(&server, r"/pulls/42$", closed.clone(), closed).await;
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    let checks = client
        .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(checks.failed, 2);
    assert_eq!(writes(&server).await, 0);

    let server = test_merge_server(json!({"state":"SUCCESS"}), "success", false).await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v3/repos/acme/widget/commits/{TEST_MERGE}/check-runs"
        )))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"total_count":2,"check_runs":[]})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    assert!(
        client
            .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_merge_rollup_appearing_while_paging_invalidates_the_head_result() {
    let server = test_merge_server(json!({"state":"FAILURE"}), "failure", false).await;
    let base = fixture(GH_PR)["base"]["sha"].clone();
    Mock::given(method("POST")).and(path("/api/graphql")).respond_with(
        ResponseTemplate::new(200).set_body_json(json!({"data":{"repository":{"pullRequest":{
            "headRefOid":HEAD, "baseRefOid":base, "baseRefName":"main", "state":"OPEN", "isDraft":false,
            "potentialMergeCommit":{"oid":TEST_MERGE,"parents":{"nodes":[{"oid":PUSHED},{"oid":HEAD}]},"statusCheckRollup":null}
        }}}}))).with_priority(1).up_to_n_times(1).mount(&server).await;
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    let (read, target) = client
        .checked_commit(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(target, TEST_MERGE);
    assert_eq!(read.failed, 1);
}

#[tokio::test]
async fn a_test_merge_first_published_during_paging_is_read_before_returning() {
    let server = merge_server(json!({"state":"FAILURE"}), "failure", false, false).await;
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    let (read, target) = client
        .checked_commit(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(target, TEST_MERGE);
    assert_eq!(read.failed, 1);
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|r| r.url.path().ends_with(&format!("/{HEAD}/check-runs")))
    );
}

#[tokio::test]
async fn a_watch_shares_detail_and_verifies_the_pairing_with_the_rollup() {
    let server = test_merge_server(json!({"state":"FAILURE"}), "failure", false).await;
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    rein_forge::pr_snapshot(async {
        client.get_pr(&repo, 42).await.unwrap();
        client.checked_commit(&repo, 42).await.unwrap();
        client.watch_signals(&repo, 42).await.unwrap();
    })
    .await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path().ends_with("/pulls/42"))
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains("potentialMergeCommit"))
            .count(),
        2
    );
}

#[tokio::test]
async fn a_job_and_its_workflow_count_once_even_when_the_log_url_has_no_run_id() {
    let server = github_server(ok(GH_PROTECTION), ok(GH_RULES)).await;
    let mut runs = fixture(GH_RUNS);
    let job = &mut runs["check_runs"][0];
    job["status"] = json!("in_progress");
    job["conclusion"] = Value::Null;
    job["completed_at"] = Value::Null;
    for (route, body) in [
        (format!("commits/{HEAD}/check-runs"), runs),
        (
            "actions/runs".to_owned(),
            json!({"total_count":2,"workflow_runs":[
                {"id":500,"status":"in_progress"},{"id":501,"status":"queued"}
            ]}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v3/repos/acme/widget/{route}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    let client = GitHubClient::new(&server.uri(), "token", 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    rein_forge::pr_snapshot(async {
        let (checks, _) = client.checked_commit(&repo, 42).await.unwrap();
        let build = checks.checks.iter().find(|c| c.name == "build").unwrap();
        assert_eq!(
            build.details_url.as_deref(),
            Some("https://github.com/acme/widget/runs/1001")
        );
        assert!(build.status.is_pending());
        let signals = client.watch_signals(&repo, 42).await.unwrap();
        let rein_forge::WorkflowRuns::Unfinished(extra) = signals.workflows else {
            panic!("workflow read unavailable");
        };
        assert_eq!(
            extra.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            ["501"]
        );
    })
    .await;
}
