//! The reads only a pull-request watch makes: held approvals, a branch that
//! is behind its base, and removal from a merge queue. A part the forge cannot
//! answer is unknown, never "no".

use rein_forge::{
    BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, PrWatchSignals, Result,
};
use rein_protocol::{ForgeCheckStatus, ForgeChecksState, ForgeKind, ForgeMergeable, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const GH_PR: &str = include_str!("fixtures/github_pr_42.json");
const GL_MR: &str = include_str!("fixtures/gitlab_mr_7.json");
const GH_SHA: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const GH_BASE: &str = "/api/v3/repos/acme/widget";

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn get(server: &MockServer, route: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("{GH_BASE}{route}")))
        .respond_with(response)
        .mount(server)
        .await;
}

/// PR #42 in one `mergeable_state`. Nothing else is mounted, so every other
/// read answers 404 until a test adds it.
async fn github(mergeable_state: &str) -> MockServer {
    let server = MockServer::start().await;
    let mut pr: Value = serde_json::from_str(GH_PR).expect("fixture");
    pr["mergeable_state"] = json!(mergeable_state);
    get(&server, "/pulls/42", ok(pr)).await;
    server
}

async fn github_signals(server: &MockServer) -> Result<PrWatchSignals> {
    GitHubClient::new(&server.uri(), "ghp_test", 120)
        .unwrap()
        .watch_signals(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
}

async fn graphql(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_string_contains("REMOVED_FROM_MERGE_QUEUE_EVENT"))
        .respond_with(response)
        .mount(server)
        .await;
}

fn timeline(nodes: Value) -> ResponseTemplate {
    ok(json!({"data": {"repository": {"pullRequest": {"timelineItems": {"nodes": nodes}}}}}))
}

#[tokio::test]
async fn github_without_the_extra_reads_knows_nothing_and_does_not_fail() {
    let server = github("unknown").await;
    assert_eq!(
        github_signals(&server).await.unwrap(),
        PrWatchSignals {
            workflows: rein_forge::WorkflowRuns::Unavailable,
            base_branch: Some("main".into()),
            base_sha: Some(
                serde_json::from_str::<Value>(GH_PR).unwrap()["base"]["sha"]
                    .as_str()
                    .unwrap()
                    .into()
            ),
            // The head the read was made for is always named.
            head_sha: Some("9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d".into()),
            ..PrWatchSignals::default()
        }
    );
}

#[tokio::test]
async fn github_behind_needs_a_rebase_and_clean_does_not() {
    for (state, expected) in [
        ("behind", Some(true)),
        ("clean", Some(false)),
        ("unstable", Some(false)),
        ("dirty", None),
    ] {
        let server = github(state).await;
        let signals = github_signals(&server).await.unwrap();
        assert_eq!(signals.rebase_required, expected, "{state}");
    }
}

#[tokio::test]
async fn github_blocked_pr_is_behind_only_under_a_rule_that_wants_the_newest_base() {
    // A missing review reads as `blocked` and hides `behind`.
    for (strict, behind_by, expected) in [
        (true, 3, Some(true)),
        (true, 0, Some(false)),
        (false, 3, Some(false)),
    ] {
        let server = github("blocked").await;
        get(
            &server,
            "/branches/main/protection/required_status_checks",
            ok(json!({"strict": strict, "contexts": ["build"]})),
        )
        .await;
        get(&server, "/rules/branches/main", ok(json!([]))).await;
        get(
            &server,
            &format!("/compare/main...{GH_SHA}"),
            ok(json!({"behind_by": behind_by, "commits": []})),
        )
        .await;
        let signals = github_signals(&server).await.unwrap();
        assert_eq!(signals.rebase_required, expected, "{strict} {behind_by}");
    }

    // A ruleset can hold the rule instead.
    let server = github("blocked").await;
    let rule = json!([{"type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": true, "required_status_checks": []}}]);
    get(&server, "/rules/branches/main", ok(rule)).await;
    get(
        &server,
        &format!("/compare/main...{GH_SHA}"),
        ok(json!({"behind_by": 1, "commits": []})),
    )
    .await;
    let signals = github_signals(&server).await.unwrap();
    assert_eq!(signals.rebase_required, Some(true));

    // Classic protection that cannot be read may still hold it.
    let server = github("blocked").await;
    get(&server, "/rules/branches/main", ok(json!([]))).await;
    let signals = github_signals(&server).await.unwrap();
    assert_eq!(signals.rebase_required, None);
}

fn run(id: u64, workflow: u64, number: u64, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": format!("workflow {workflow}"), "workflow_id": workflow,
           "run_number": number, "event": "pull_request", "head_branch": "feature",
           "status": status, "conclusion": conclusion,
           "html_url": format!("https://github.com/acme/widget/actions/runs/{id}")})
}

#[tokio::test]
async fn github_lists_runs_that_wait_for_a_person() {
    let server = github("blocked").await;
    let runs = vec![
        // A first-time contributor's workflow, and the older run it replaced.
        run(10, 1, 2, "completed", json!("action_required")),
        run(9, 1, 1, "completed", json!("action_required")),
        // One environment wants a reviewer, the other only its timer.
        run(20, 2, 1, "waiting", Value::Null),
        // Held, but this token may not see by what.
        run(30, 3, 1, "waiting", Value::Null),
        run(40, 4, 1, "in_progress", Value::Null),
        run(50, 5, 1, "queued", Value::Null),
        run(51, 5, 2, "completed", json!("success")),
        run(52, 5, 3, "completed", json!("cancelled")),
        run(60, 6, 1, "queued", Value::Null),
        json!({"head_sha": "other", "id":70, "status":"in_progress"}),
    ];
    get(
        &server,
        "/actions/runs",
        ok(json!({"total_count": runs.len(), "workflow_runs": runs})),
    )
    .await;
    get(
        &server,
        "/actions/runs/20/pending_deployments",
        ok(json!([
            {"environment": {"name": "production"}, "wait_timer": 0,
             "reviewers": [{"type": "User", "reviewer": {"login": "bob"}}]},
            {"environment": {"name": "canary"}, "wait_timer": 30, "reviewers": []}
        ])),
    )
    .await;
    get(
        &server,
        "/actions/runs/30/pending_deployments",
        ResponseTemplate::new(403).set_body_json(json!({"message": "Forbidden"})),
    )
    .await;

    let signals = github_signals(&server).await.unwrap();
    let rein_forge::WorkflowRuns::Unfinished(runs) = signals.workflows else {
        panic!("missing workflow runs")
    };
    assert_eq!(
        runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["40", "50", "60"]
    );
    let approvals = signals.approvals.expect("the runs were readable");
    let found: Vec<_> = approvals
        .iter()
        .map(|held| (held.run_id.as_str(), held.environment.as_deref()))
        .collect();
    assert_eq!(
        found,
        [("10", None), ("20", Some("production")), ("30", None)]
    );
    assert_eq!(
        approvals[0].url.as_deref(),
        Some("https://github.com/acme/widget/actions/runs/10")
    );
}

#[tokio::test]
async fn github_waiting_check_run_needs_an_action() {
    let server = github("blocked").await;
    get(
        &server,
        &format!("/commits/{GH_SHA}/check-runs"),
        ok(json!({"total_count": 1, "check_runs": [
            {"id": 1, "name": "deploy", "status": "waiting", "conclusion": null}]})),
    )
    .await;
    get(
        &server,
        &format!("/commits/{GH_SHA}/status"),
        ok(json!({"total_count": 0, "statuses": []})),
    )
    .await;
    let checks = GitHubClient::new(&server.uri(), "ghp_test", 120)
        .unwrap()
        .list_checks(&repo(ForgeKind::GitHub, &server.uri()), 42)
        .await
        .unwrap();
    assert_eq!(checks.checks[0].status, ForgeCheckStatus::ActionRequired);
    assert_eq!(checks.state, ForgeChecksState::Pending);
}

#[tokio::test]
async fn github_reports_the_last_queue_removal_and_not_a_merge() {
    let node = |reason: Value| json!([{"id": "MQ_1", "createdAt": "2026-12-01T10:00:00Z", "reason": reason}]);
    let server = github("clean").await;
    graphql(&server, timeline(node(json!("CI_FAILURE")))).await;
    let removal = github_signals(&server)
        .await
        .unwrap()
        .merge_queue
        .and_then(|history| history.last_removal)
        .expect("a removal");
    assert_eq!(removal.id, "MQ_1");
    assert_eq!(removal.reason.as_deref(), Some("the queue's checks failed"));

    for nodes in [json!([]), node(json!("merged"))] {
        let server = github("clean").await;
        graphql(&server, timeline(nodes)).await;
        let history = github_signals(&server).await.unwrap().merge_queue;
        assert_eq!(history.expect("readable").last_removal, None);
    }

    // A server without merge queues rejects the query.
    let server = github("clean").await;
    graphql(
        &server,
        ok(json!({"errors": [{"message": "No such type RemovedFromMergeQueueEvent"}]})),
    )
    .await;
    let signals = github_signals(&server).await.unwrap();
    assert_eq!(signals.merge_queue, None);
    assert_eq!(signals.rebase_required, Some(false));
}

#[tokio::test]
async fn github_rate_limit_on_a_signal_is_an_error() {
    let server = github("clean").await;
    graphql(
        &server,
        ok(json!({"errors": [{"type": "RATE_LIMITED", "message": "slow down"}]})),
    )
    .await;
    let error = github_signals(&server).await.unwrap_err();
    assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");
}

/// MR !7 with these fields, its project's merge method and its notes.
async fn gitlab(fields: Value, merge_method: &str, notes: Value) -> MockServer {
    let server = MockServer::start().await;
    let mut mr: Value = serde_json::from_str(GL_MR).expect("fixture");
    for (key, value) in fields.as_object().expect("fields") {
        mr[key] = value.clone();
    }
    for (route, body) in [
        (r"^/api/v4/projects/[^/]+/merge_requests/7$", mr),
        (r"^/api/v4/projects/[^/]+/merge_requests/7/notes$", notes),
        (
            r"^/api/v4/projects/[^/]+$",
            json!({"id": 1, "merge_method": merge_method}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path_regex(route))
            .respond_with(ok(body))
            .mount(&server)
            .await;
    }
    server
}

async fn gitlab_signals(server: &MockServer) -> PrWatchSignals {
    GitLabClient::new(&server.uri(), "glpat-test", 120)
        .unwrap()
        .watch_signals(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .unwrap()
}

#[tokio::test]
async fn gitlab_needs_a_rebase_when_it_says_so_or_the_merge_method_does() {
    for (status, diverged, merge_method, expected) in [
        ("need_rebase", 2, "ff", Some(true)),
        ("mergeable", 2, "merge", Some(false)),
        // The missing approval is the blocker GitLab names first.
        ("not_approved", 2, "ff", Some(true)),
        ("not_approved", 2, "rebase_merge", Some(true)),
        ("not_approved", 2, "merge", Some(false)),
        ("not_approved", 0, "ff", Some(false)),
        ("conflict", 2, "ff", None),
        ("checking", 2, "ff", None),
    ] {
        let fields = json!({"detailed_merge_status": status, "diverged_commits_count": diverged});
        let server = gitlab(fields, merge_method, json!([])).await;
        let signals = gitlab_signals(&server).await;
        assert_eq!(signals.base_branch.as_deref(), Some("main"));
        assert_eq!(
            signals.rebase_required, expected,
            "{status} {diverged} {merge_method}"
        );
        assert_eq!(signals.approvals, Some(Vec::new()));
    }
}

#[tokio::test]
async fn gitlab_need_rebase_is_not_a_conflict() {
    let fields = json!({"detailed_merge_status": "need_rebase", "has_conflicts": false,
                        "merge_status": "cannot_be_merged"});
    let server = gitlab(fields, "ff", json!([])).await;
    let mr = GitLabClient::new(&server.uri(), "glpat-test", 120)
        .unwrap()
        .get_pr(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .unwrap();
    assert_eq!(mr.mergeable, ForgeMergeable::Mergeable);
}

#[tokio::test]
async fn gitlab_reads_the_newest_train_removal_from_the_system_notes() {
    let note = |id: u64, system: bool, body: &str| json!({"id": id, "system": system, "body": body, "created_at": "2026-12-01T10:00:00.000Z"});
    let notes = json!([
        note(4, false, "removed this merge request from the merge train"),
        note(3, true, "added this merge request to the merge train"),
        note(
            2,
            true,
            "removed this merge request from the merge train because the pipeline did not succeed"
        ),
        note(1, true, "removed this merge request from the merge train"),
    ]);
    let server = gitlab(json!({}), "merge", notes).await;
    let removal = gitlab_signals(&server)
        .await
        .merge_queue
        .and_then(|history| history.last_removal)
        .expect("a removal");
    assert_eq!(removal.id, "2");
    assert_eq!(
        removal.reason.as_deref(),
        Some("the pipeline did not succeed")
    );
}

#[tokio::test]
async fn a_forge_without_these_reads_knows_nothing_and_asks_nothing() {
    let server = MockServer::start().await;
    let client = BitbucketClient::new(&server.uri(), "token", None, 120);
    let Ok(client) = client else {
        panic!("client");
    };
    let signals = client
        .watch_signals(&repo(ForgeKind::Bitbucket, &server.uri()), 1)
        .await
        .unwrap();
    assert_eq!(signals, PrWatchSignals::default());
    assert!(server.received_requests().await.unwrap().is_empty());
}
