//! Wiremock tests for the Jira Cloud client. The ones that matter most: a
//! comment reaches only the audience that was chosen, and a refusal is never
//! answered by trying the endpoint that would make it public.

use rein_forge::ForgeError;
use rein_forge::jira::{JiraClient, JiraMove};
use rein_protocol::issues::{ForgeIssueFilter, ForgeIssueState, ForgeIssueUpdate, NewIssue};
use rein_protocol::jira::{JiraCommentVisibility, JiraStatusCategory};
use serde_json::{Value, json};
use wiremock::matchers::{basic_auth, body_json, body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SITE: &str = "https://acme.atlassian.net";
const REPLY: &str = "/rest/servicedeskapi/request/10001/comment";
const COMMENT: &str = "/rest/api/3/issue/10001/comment";

fn token() -> String {
    ["fixture", "jira", "token"].join("-")
}

fn client(server: &MockServer) -> JiraClient {
    JiraClient::with_endpoint(SITE, "alice@example.test", &token(), &server.uri()).unwrap()
}

/// An issue in a project of `kind`; `None` leaves the kind out.
fn issue(kind: Option<&str>) -> Value {
    let mut project = json!({"id": "10000", "key": "OPS"});
    if let Some(kind) = kind {
        project["projectTypeKey"] = json!(kind);
    }
    json!({
        "id": "10001",
        "key": "OPS-1",
        "fields": {
            "summary": "Printer is on fire",
            "status": {"name": "To Do", "statusCategory": {"key": "new"}},
            "issuetype": {"name": "Task"},
            "project": project,
            "assignee": {"displayName": "Bo Example"},
            "reporter": {"displayName": "Alice Example"},
            "labels": ["office"],
            "created": "2026-01-01T00:00:00.000+0000",
            "updated": "2026-01-02T00:00:00.000+0000",
            "description": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "It burns."}]}
            ]}
        }
    })
}

async fn answer(server: &MockServer, verb: &str, at: &str, status: u16, body: Value) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

/// The requests that would have changed something, as `VERB path`.
async fn writes(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

async fn desk(kind: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    answer(&server, "GET", "/rest/api/3/issue/10001", 200, issue(kind)).await;
    server
}

#[tokio::test]
async fn each_audience_is_sent_as_it_was_chosen() {
    for (visibility, public) in [
        (JiraCommentVisibility::Internal, false),
        (JiraCommentVisibility::Public, true),
    ] {
        let server = desk(Some("service_desk")).await;
        Mock::given(method("POST"))
            .and(path(REPLY))
            .and(basic_auth("alice@example.test", token()))
            .and(body_json(json!({"body": "On {*}it{*}", "public": public})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "7",
                "public": public,
                "author": {"displayName": "Alice Example"},
                "created": {"iso8601": "2026-01-03T00:00:00+0000"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let target = client.writable("10001").await.unwrap();
        let posted = client
            .comment(&target, "On **it**", Some(visibility))
            .await
            .unwrap();
        assert_eq!(posted.visibility, Some(visibility));
        assert_eq!(posted.body, "On **it**");
        assert_eq!(writes(&server).await, vec![format!("POST {REPLY}")]);
    }
}

#[tokio::test]
async fn a_refused_internal_comment_is_never_posted_another_way() {
    // The ordinary endpoint would accept it, and make it public.
    for status in [400, 401, 403, 404, 409, 429, 500, 503] {
        let server = desk(Some("service_desk")).await;
        answer(
            &server,
            "POST",
            REPLY,
            status,
            json!({"errorMessage": "Refused here"}),
        )
        .await;
        answer(&server, "POST", COMMENT, 201, json!({"id": "8"})).await;
        let client = client(&server);
        let target = client.writable("10001").await.unwrap();
        for visibility in [
            JiraCommentVisibility::Internal,
            JiraCommentVisibility::Public,
        ] {
            client
                .comment(&target, "Secret", Some(visibility))
                .await
                .expect_err("the refusal is final");
        }
        assert_eq!(
            writes(&server).await,
            vec![format!("POST {REPLY}"); 2],
            "status {status}: one attempt each, and only through the service desk"
        );
    }
}

#[tokio::test]
async fn an_audience_is_required_where_customers_read_and_refused_elsewhere() {
    let server = desk(Some("service_desk")).await;
    let jira = client(&server);
    let target = jira.writable("10001").await.unwrap();
    let error = jira.comment(&target, "Hi", None).await.unwrap_err();
    assert!(error.to_string().contains("internal or public"), "{error}");
    assert!(writes(&server).await.is_empty());

    let server = desk(Some("software")).await;
    let jira = client(&server);
    let target = jira.writable("10001").await.unwrap();
    for visibility in [
        JiraCommentVisibility::Internal,
        JiraCommentVisibility::Public,
    ] {
        jira.comment(&target, "Hi", Some(visibility))
            .await
            .expect_err("there is no such audience");
    }
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn an_unknown_project_kind_posts_nothing() {
    let server = desk(None).await;
    let error = client(&server).writable("10001").await.unwrap_err();
    assert!(error.to_string().contains("nothing was sent"), "{error}");
    // A list still shows the issue, on the careful side.
    let summary = client(&server).summary("10001").await.unwrap();
    assert!(summary.service_desk);
}

#[tokio::test]
async fn a_comment_stored_for_another_audience_is_a_failure() {
    for (answered, said) in [
        (json!({"id": "7", "public": true}), "PUBLIC"),
        (json!({"id": "7"}), "did not say who can read it"),
    ] {
        let server = desk(Some("service_desk")).await;
        answer(&server, "POST", REPLY, 201, answered).await;
        let client = client(&server);
        let target = client.writable("10001").await.unwrap();
        let error = client
            .comment(&target, "Secret", Some(JiraCommentVisibility::Internal))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(said), "{error}");
        assert!(error.contains("do not post it again"), "{error}");
    }
}

#[tokio::test]
async fn an_ordinary_comment_is_a_jira_document() {
    let server = desk(Some("software")).await;
    let body = json!({"type": "doc", "version": 1, "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Done."}]}
    ]});
    Mock::given(method("POST"))
        .and(path(COMMENT))
        .and(body_json(json!({"body": body})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "9",
            "author": {"displayName": "Alice Example"},
            "body": body,
            "jsdPublic": true,
            "created": "2026-01-03T00:00:00.000+0000"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let target = client.writable("10001").await.unwrap();
    let posted = client.comment(&target, "Done.", None).await.unwrap();
    assert_eq!(posted.body, "Done.");
    // Jira says `true` for every comment outside a service desk.
    assert_eq!(posted.visibility, None);
}

#[tokio::test]
async fn an_issue_is_read_with_who_can_read_each_comment() {
    let server = desk(Some("service_desk")).await;
    let comment = |id: &str, public: Value| {
        json!({
            "id": id,
            "author": {"displayName": "Bo Example"},
            "body": {"type": "doc", "version": 1, "content": []},
            "jsdPublic": public,
            "created": "2026-01-03T00:00:00.000+0000"
        })
    };
    Mock::given(method("GET"))
        .and(path(COMMENT))
        .and(query_param("startAt", "50"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "comments": [
                comment("1", json!(true)),
                comment("2", json!(false)),
                comment("3", Value::Null)
            ],
            "total": 60
        })))
        .mount(&server)
        .await;
    answer(
        &server,
        "GET",
        "/rest/api/3/issue/10001/transitions",
        200,
        json!({"transitions": [
            {"id": "31", "name": "Resolve", "to": {"name": "Done", "statusCategory": {"key": "done"}}}
        ]}),
    )
    .await;
    answer(
        &server,
        "GET",
        "/rest/api/3/issue/10001/remotelink",
        200,
        json!([
            {"object": {"title": "Fix", "url": "https://github.com/acme/widget/pull/4"}},
            {"object": {"title": "Doc", "url": "https://example.test/doc"}}
        ]),
    )
    .await;
    let read = client(&server)
        .get_issue("10001", Some("50"))
        .await
        .unwrap();
    assert_eq!(read.summary.url, "https://acme.atlassian.net/browse/OPS-1");
    assert_eq!(read.description, "It burns.");
    assert!(read.description_editable);
    assert_eq!(
        read.comments
            .iter()
            .map(|comment| comment.visibility)
            .collect::<Vec<_>>(),
        [
            Some(JiraCommentVisibility::Public),
            Some(JiraCommentVisibility::Internal),
            None
        ]
    );
    assert_eq!(read.comments_next_cursor.as_deref(), Some("53"));
    assert_eq!(
        read.transitions[0].status_category,
        JiraStatusCategory::Done
    );
    assert_eq!(read.linked_pull_requests.len(), 1);
}

#[tokio::test]
async fn a_list_stays_in_its_project_and_pages_by_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .and(body_partial_json(json!({
            "jql": "project = \"10000\" AND statusCategory = Done AND text ~ \"fire\" ORDER BY updated DESC",
            "nextPageToken": "page-2"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issues": [issue(Some("software"))],
            "nextPageToken": "page-3"
        })))
        .mount(&server)
        .await;
    let page = client(&server)
        .list_issues(
            "10000",
            ForgeIssueFilter::Closed,
            Some("page-2"),
            Some("fire"),
        )
        .await
        .unwrap();
    assert_eq!(page.issues[0].key, "OPS-1");
    assert!(!page.issues[0].service_desk);
    assert_eq!(page.next_cursor.as_deref(), Some("page-3"));
}

#[tokio::test]
async fn an_issue_is_filed_with_ids_and_an_unknown_name_files_nothing() {
    let server = desk(Some("software")).await;
    answer(
        &server,
        "GET",
        "/rest/api/3/issue/createmeta/10000/issuetypes",
        200,
        json!({"issueTypes": [
            {"id": "5", "name": "Sub-task", "subtask": true},
            {"id": "3", "name": "Task", "subtask": false}
        ]}),
    )
    .await;
    answer(
        &server,
        "GET",
        "/rest/api/3/user/assignable/search",
        200,
        json!([
            {"accountId": "bo", "displayName": "Bo Example"},
            {"accountId": "bob", "displayName": "Bo Example-Smith"}
        ]),
    )
    .await;
    for (at, body) in [
        (COMMENT, json!({"comments": [], "total": 0})),
        (
            "/rest/api/3/issue/10001/transitions",
            json!({"transitions": []}),
        ),
    ] {
        answer(&server, "GET", at, 200, body).await;
    }
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue"))
        .and(body_json(json!({"fields": {
            "project": {"id": "10000"},
            "issuetype": {"id": "3"},
            "summary": "Printer is on fire",
            "labels": ["office"],
            "assignee": {"accountId": "bo"}
        }})))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"id": "10001", "key": "OPS-1"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let wanted = |labels: &[&str], assignee: &str| NewIssue {
        title: " Printer is on fire ".into(),
        body: String::new(),
        labels: labels.iter().map(|label| (*label).into()).collect(),
        assignees: vec![assignee.into()],
    };
    for (refused, kind) in [
        (wanted(&["two words"], "Bo Example"), None),
        (wanted(&["office"], "Carol"), None),
        (wanted(&["office"], "Bo Example"), Some("Epic")),
    ] {
        client
            .create_issue("10000", &refused, kind)
            .await
            .expect_err("nothing is filed");
    }
    assert!(writes(&server).await.is_empty());
    let filed = client
        .create_issue("10000", &wanted(&["office"], "bo example"), None)
        .await
        .unwrap();
    assert_eq!(filed.summary.key, "OPS-1");
}

#[tokio::test]
async fn an_ambiguous_close_changes_nothing_not_even_the_fields() {
    let server = desk(Some("service_desk")).await;
    let to = |id: &str, name: &str| json!({"id": id, "name": name, "to": {"name": name, "statusCategory": {"key": "done"}}});
    answer(
        &server,
        "GET",
        "/rest/api/3/issue/10001/transitions",
        200,
        json!({"transitions": [to("31", "Resolved"), to("41", "Declined")]}),
    )
    .await;
    answer(
        &server,
        "POST",
        "/rest/api/3/issue/10001/transitions",
        204,
        Value::Null,
    )
    .await;
    let client = client(&server);
    let target = client.writable("10001").await.unwrap();
    let error = client
        .update_issue(
            &target,
            &ForgeIssueUpdate {
                title: Some("New".into()),
                state: Some(ForgeIssueState::Closed),
                ..ForgeIssueUpdate::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Resolved, Declined"), "{error}");
    assert!(writes(&server).await.is_empty());

    // Already open: nothing to do. A named status is taken.
    let open = JiraMove::State(ForgeIssueState::Open);
    assert!(!client.move_issue(&target, &open).await.unwrap());
    let declined = JiraMove::Status("declined".into());
    assert!(client.move_issue(&target, &declined).await.unwrap());
    assert_eq!(writes(&server).await.len(), 1);
}

#[tokio::test]
async fn a_description_that_would_lose_something_is_not_written() {
    let server = MockServer::start().await;
    let mut stored = issue(Some("software"));
    stored["fields"]["description"] = json!({"type": "doc", "version": 1, "content": [
        {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"id": "1"}}]}
    ]});
    answer(&server, "GET", "/rest/api/3/issue/10001", 200, stored).await;
    let client = client(&server);
    let target = client.writable("10001").await.unwrap();
    let error = client
        .update_issue(
            &target,
            &ForgeIssueUpdate {
                title: Some("New".into()),
                body: Some("Text only".into()),
                ..ForgeIssueUpdate::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Unsupported(_)), "{error}");
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn errors_never_carry_the_token() {
    let server = MockServer::start().await;
    answer(
        &server,
        "GET",
        "/rest/api/3/issue/10001",
        400,
        json!({"errorMessages": [format!("bad credential {}", token())]}),
    )
    .await;
    let error = client(&server).summary("10001").await.unwrap_err();
    assert!(!error.to_string().contains(&token()), "{error}");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "https://elsewhere.example.test/"),
        )
        .mount(&server)
        .await;
    // A site that moved is named as such; the token does not follow.
    let error = client(&server).viewer().await.unwrap_err();
    assert!(error.to_string().contains("another address"), "{error}");
}
