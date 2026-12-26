//! Wiremock tests for filing issues in every tracker, and for moving a Linear
//! issue between its team's workflow states.

use rein_forge::issues::LinearClient;
use rein_forge::{
    AzureDevOpsClient, BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient,
};
use rein_protocol::issues::{ForgeIssueCloseReason, ForgeIssueState, LinearStateType, NewIssue};
use rein_protocol::{ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn token() -> String {
    ["fixture", "tok", "en"].join("-")
}

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn new_issue(labels: &[&str], assignees: &[&str]) -> NewIssue {
    NewIssue {
        title: " Dark mode flickers ".into(),
        body: "The list flashes.".into(),
        labels: labels.iter().map(|name| (*name).into()).collect(),
        assignees: assignees.iter().map(|name| (*name).into()).collect(),
    }
}

fn created(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(value)
}

fn ok(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

/// The requests that would have changed something.
async fn writes(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .count()
}

#[tokio::test]
async fn github_files_an_issue_and_reports_what_it_kept() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .and(body_json(json!({
            "title": "Dark mode flickers",
            "body": "The list flashes.",
            "labels": ["bug"],
            "assignees": ["bob"]
        })))
        // Without push access GitHub files the issue and drops the label.
        .respond_with(created(json!({
            "number": 31,
            "title": "Dark mode flickers",
            "state": "open",
            "user": {"login": "alice"},
            "labels": [],
            "assignees": [{"login": "bob"}],
            "comments": 0,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "html_url": "https://github.com/acme/widget/issues/31",
            "body": "The list flashes."
        })))
        .expect(1)
        .mount(&server)
        .await;
    let base = server.uri();
    let client = GitHubClient::new(&base, &token(), 600).unwrap();
    let issue = client
        .create_issue(
            &repo(ForgeKind::GitHub, &base),
            &new_issue(&["bug"], &["bob"]),
        )
        .await
        .unwrap();
    assert_eq!(issue.summary.number, 31);
    assert_eq!(issue.summary.state, ForgeIssueState::Open);
    assert!(issue.summary.labels.is_empty());
    assert_eq!(issue.summary.assignees[0].login, "bob");
    assert_eq!(issue.body, "The list flashes.");
}

#[tokio::test]
async fn an_issue_without_a_title_is_refused_before_any_request() {
    let server = MockServer::start().await;
    let base = server.uri();
    let blank = NewIssue {
        title: "  ".into(),
        ..NewIssue::default()
    };
    let error = GitHubClient::new(&base, &token(), 600)
        .unwrap()
        .create_issue(&repo(ForgeKind::GitHub, &base), &blank)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::InvalidRequest(_)), "{error}");
    assert_eq!(writes(&server).await, 0);
}

#[tokio::test]
async fn an_unclear_answer_warns_that_the_issue_may_exist() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
        .expect(1)
        .mount(&server)
        .await;
    let base = server.uri();
    let error = GitHubClient::new(&base, &token(), 600)
        .unwrap()
        .create_issue(&repo(ForgeKind::GitHub, &base), &new_issue(&[], &[]))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("may already be filed"),
        "{error}"
    );
}

#[tokio::test]
async fn a_refused_issue_carries_the_reason_and_no_warning() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [{"message": "mallory cannot be assigned"}]
        })))
        .mount(&server)
        .await;
    let base = server.uri();
    let error = GitHubClient::new(&base, &token(), 600)
        .unwrap()
        .create_issue(
            &repo(ForgeKind::GitHub, &base),
            &new_issue(&[], &["mallory"]),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("mallory cannot be assigned"), "{error}");
    assert!(!error.contains("may already be filed"), "{error}");
}

#[tokio::test]
async fn gitlab_files_an_issue_with_member_ids() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fwidget/members/all"))
        .respond_with(ok(json!([{"id": 7, "username": "bob"}])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fwidget/issues"))
        .and(body_json(json!({
            "title": "Dark mode flickers",
            "description": "The list flashes.",
            "labels": "bug,ui",
            "assignee_ids": [7]
        })))
        .respond_with(created(json!({
            "iid": 8,
            "title": "Dark mode flickers",
            "description": "The list flashes.",
            "state": "opened",
            "labels": ["bug", "ui"],
            "author": {"username": "alice"},
            "assignees": [{"username": "bob", "name": "Bob"}],
            "updated_at": "2026-01-01T00:00:00Z",
            "created_at": "2026-01-01T00:00:00Z",
            "web_url": "https://gitlab.com/acme/widget/-/issues/8"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let base = server.uri();
    let client = GitLabClient::new(&base, &token(), 600).unwrap();
    let target = repo(ForgeKind::GitLab, &base);
    let issue = client
        .create_issue(&target, &new_issue(&["bug", "ui"], &["Bob"]))
        .await
        .unwrap();
    assert_eq!(issue.summary.number, 8);
    assert_eq!(issue.summary.labels.len(), 2);

    // Someone outside the project stops the issue before it is filed.
    let error = client
        .create_issue(&target, &new_issue(&[], &["mallory"]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("mallory"), "{error}");
    assert_eq!(writes(&server).await, 1);
}

#[tokio::test]
async fn gitea_resolves_labels_before_it_files_an_issue() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/labels"))
        .respond_with(ok(json!([{"id": 3, "name": "Bug"}])).insert_header("x-total-count", "1"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/labels"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/acme/widget/issues"))
        .and(body_json(json!({
            "title": "Dark mode flickers",
            "body": "The list flashes.",
            "labels": [3],
            "assignees": ["bob"]
        })))
        .respond_with(created(json!({
            "number": 5,
            "title": "Dark mode flickers",
            "body": "The list flashes.",
            "state": "open",
            "labels": [{"id": 3, "name": "Bug", "color": "ff0000"}],
            "user": {"login": "alice"},
            "assignees": [{"login": "bob"}],
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "html_url": "https://gitea.com/acme/widget/issues/5"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let base = server.uri();
    let client = GiteaClient::new(ForgeKind::Gitea, &base, &token(), 600).unwrap();
    let target = repo(ForgeKind::Gitea, &base);
    let issue = client
        .create_issue(&target, &new_issue(&["bug"], &["bob"]))
        .await
        .unwrap();
    assert_eq!(issue.summary.number, 5);
    let error = client
        .create_issue(&target, &new_issue(&["nope"], &[]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("nope"), "{error}");
    assert_eq!(writes(&server).await, 1);
}

#[tokio::test]
async fn azure_files_a_work_item_of_the_process_issue_type() {
    let server = MockServer::start().await;
    let base = format!("{}/acme", server.uri());
    Mock::given(method("GET"))
        .and(path("/acme/platform/_apis/wit/workitemtypes"))
        .respond_with(ok(json!({"value": [
            {"name": "Bug", "referenceName": "Microsoft.VSTS.WorkItemTypes.Bug"},
            {"name": "Issue", "referenceName": "Microsoft.VSTS.WorkItemTypes.Issue"}
        ]})))
        .mount(&server)
        .await;
    for kind in ["Bug", "Issue"] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/acme/platform/_apis/wit/workitemtypes/{kind}/states"
            )))
            .respond_with(ok(json!({"value": [
                {"name": "To Do", "category": "Proposed"},
                {"name": "Done", "category": "Completed"}
            ]})))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/acme/platform/_apis/wit/workitems/$Issue"))
        .and(header("content-type", "application/json-patch+json"))
        .and(body_json(json!([
            {"op": "add", "path": "/fields/System.Title", "value": "Dark mode flickers"},
            {"op": "add", "path": "/fields/System.Description", "value": "The list flashes."},
            {"op": "add", "path": "/fields/System.Tags", "value": "bug; ui"},
            {"op": "add", "path": "/fields/System.AssignedTo", "value": "bob@example.test"}
        ])))
        .respond_with(ok(json!({
            "id": 40,
            "fields": {
                "System.Title": "Dark mode flickers",
                "System.Description": "The list flashes.",
                "System.State": "To Do",
                "System.WorkItemType": "Issue",
                "System.Tags": "bug; ui",
                "System.CreatedBy": {"uniqueName": "alice@example.test"},
                "System.AssignedTo": {"uniqueName": "bob@example.test"},
                "System.CreatedDate": "2026-05-01T00:00:00Z",
                "System.ChangedDate": "2026-05-01T00:00:00Z"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = AzureDevOpsClient::new(&base, &token(), 600).unwrap();
    let target = ForgeRepoRef {
        forge: ForgeKind::AzureDevOps,
        base_url: base.clone(),
        owner: "platform".into(),
        repo: "widget".into(),
    };
    let issue = client
        .create_issue(&target, &new_issue(&["bug", "ui"], &["bob@example.test"]))
        .await
        .unwrap();
    assert_eq!(issue.summary.number, 40);
    assert_eq!(issue.summary.state, ForgeIssueState::Open);

    let error = client
        .create_issue(&target, &new_issue(&[], &["bob", "carol"]))
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Unsupported(_)), "{error}");
}

#[tokio::test]
async fn bitbucket_cannot_file_issues() {
    let base = "https://bitbucket.org";
    let client = BitbucketClient::new(base, &token(), Some("alice"), 600).unwrap();
    let error = client
        .create_issue(&repo(ForgeKind::Bitbucket, base), &new_issue(&[], &[]))
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Unsupported(_)), "{error}");
}

// ---------------------------------------------------------------------------
// Linear
// ---------------------------------------------------------------------------

fn linear_issue(state: &str, kind: &str) -> Value {
    json!({
        "id": "iss_1",
        "identifier": "ENG-12",
        "title": "Dark mode flickers",
        "description": "The list flashes.",
        "createdAt": "2026-06-01T00:00:00Z",
        "updatedAt": "2026-06-02T00:00:00Z",
        "url": "https://linear.app/acme/issue/ENG-12",
        "state": {"name": state, "type": kind},
        "team": {"id": "team_1", "key": "ENG"},
        "assignee": {"displayName": "Bob"},
        "labels": {"nodes": [{"name": "Bug"}]}
    })
}

/// Answers one GraphQL document.
async fn answer(server: &MockServer, document: &str, data: Value, times: u64) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({"query": document})))
        .respond_with(ok(json!({"data": data})))
        .expect(times)
        .mount(server)
        .await;
}

fn linear(server: &MockServer) -> LinearClient {
    LinearClient::with_endpoint(&token(), &format!("{}/graphql", server.uri())).unwrap()
}

#[tokio::test]
async fn linear_files_an_issue_with_resolved_names() {
    let server = MockServer::start().await;
    answer(
        &server,
        rein_forge::issues::LINEAR_MEMBER_QUERY,
        json!({"team": {"members": {"nodes": [{"id": "user_1"}]}}}),
        1,
    )
    .await;
    // The team's own label wins over a workspace label of the same name, and
    // a label group is never applied.
    answer(
        &server,
        rein_forge::issues::LINEAR_LABELS_QUERY,
        json!({"issueLabels": {"nodes": [
            {"id": "lab_group", "name": "bug", "isGroup": true, "team": {"id": "team_1"}},
            {"id": "lab_workspace", "name": "bug", "isGroup": false, "team": null},
            {"id": "lab_team", "name": "Bug", "isGroup": false, "team": {"id": "team_1"}}
        ]}}),
        1,
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_json(json!({
            "query": rein_forge::issues::LINEAR_CREATE_MUTATION,
            "variables": {"input": {
                "teamId": "team_1",
                "title": "Dark mode flickers",
                "description": "The list flashes.",
                "labelIds": ["lab_team"],
                "assigneeId": "user_1"
            }}
        })))
        .respond_with(ok(json!({
            "data": {"issueCreate": {"success": true, "issue": linear_issue("Todo", "unstarted")}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let issue = linear(&server)
        .create_issue("team_1", &new_issue(&["bug"], &["Bob"]))
        .await
        .unwrap();
    assert_eq!(issue.summary.identifier, "ENG-12");
    assert_eq!(issue.description, "The list flashes.");
    assert!(issue.comments.is_empty());
}

#[tokio::test]
async fn linear_refuses_a_name_it_cannot_resolve_before_filing() {
    let server = MockServer::start().await;
    answer(
        &server,
        rein_forge::issues::LINEAR_LABELS_QUERY,
        json!({"issueLabels": {"nodes": []}}),
        1,
    )
    .await;
    answer(
        &server,
        rein_forge::issues::LINEAR_MEMBER_QUERY,
        json!({"team": {"members": {"nodes": [{"id": "user_1"}, {"id": "user_2"}]}}}),
        1,
    )
    .await;
    answer(
        &server,
        rein_forge::issues::LINEAR_CREATE_MUTATION,
        json!({}),
        0,
    )
    .await;
    let client = linear(&server);
    let label = client
        .create_issue("team_1", &new_issue(&["nope"], &[]))
        .await
        .unwrap_err();
    assert!(
        label.to_string().contains("no label called nope"),
        "{label}"
    );
    let person = client
        .create_issue("team_1", &new_issue(&[], &["Bob"]))
        .await
        .unwrap_err();
    assert!(person.to_string().contains("email address"), "{person}");
}

#[tokio::test]
async fn linear_closes_with_the_teams_own_state() {
    let server = MockServer::start().await;
    answer(
        &server,
        rein_forge::issues::LINEAR_DETAIL_QUERY,
        json!({"issue": linear_issue("In Progress", "started")}),
        1,
    )
    .await;
    answer(
        &server,
        rein_forge::issues::LINEAR_STATES_QUERY,
        json!({"workflowStates": {"nodes": [
            {"id": "st_shipped", "type": "completed", "position": 9.0},
            {"id": "st_done", "type": "completed", "position": 4.0},
            {"id": "st_todo", "type": "unstarted", "position": 1.0}
        ]}}),
        1,
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_json(json!({
            "query": rein_forge::issues::LINEAR_STATE_MUTATION,
            "variables": {"id": "iss_1", "stateId": "st_done"}
        })))
        .respond_with(ok(json!({
            "data": {"issueUpdate": {"success": true, "issue": linear_issue("Done", "completed")}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (issue, changed) = linear(&server)
        .set_state("ENG-12", ForgeIssueState::Closed, None)
        .await
        .unwrap();
    assert!(changed);
    assert_eq!(issue.state_type, LinearStateType::Completed);
}

#[tokio::test]
async fn linear_leaves_an_issue_that_is_already_in_the_wanted_state() {
    let server = MockServer::start().await;
    answer(
        &server,
        rein_forge::issues::LINEAR_DETAIL_QUERY,
        json!({"issue": linear_issue("In Progress", "started")}),
        1,
    )
    .await;
    answer(
        &server,
        rein_forge::issues::LINEAR_STATE_MUTATION,
        json!({}),
        0,
    )
    .await;
    let client = linear(&server);
    // Reopening work in progress must not send it back to the start.
    let (issue, changed) = client
        .set_state("iss_1", ForgeIssueState::Open, None)
        .await
        .unwrap();
    assert!(!changed);
    assert_eq!(issue.state_name, "In Progress");
    let duplicate = client
        .set_state(
            "iss_1",
            ForgeIssueState::Closed,
            Some(ForgeIssueCloseReason::Duplicate),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(duplicate, ForgeError::Unsupported(_)),
        "{duplicate}"
    );
}
