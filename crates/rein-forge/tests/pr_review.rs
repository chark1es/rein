//! Pull request discussion writes against fake forges.
//!
//! The promises tested here: the read offers what the account may do and no
//! more, a write decided from an older text or commit sends nothing, and a
//! review is published once and whole.

use rein_forge::{BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient};
use rein_protocol::{
    ForgeDraftReviewVerdict, ForgeKind, ForgeLineComment, ForgePrChoiceKind, ForgePrSubject,
    ForgePrWrite, ForgeReaction, ForgeReactionCount, ForgeRepoRef, ForgeReviewer,
    ForgeReviewerKind, ForgeTextEdit,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, body_partial_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const OTHER: &str = "0000000000000000000000000000000000000001";
const GITHUB: &str = "/api/v3/repos/acme/widget";
const GITLAB: &str = "/api/v4/projects/acme%2Fwidget/merge_requests/42";
const GITEA: &str = "/api/v1/repos/acme/widget";

fn repo(forge: ForgeKind, server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn github(server: &MockServer) -> (GitHubClient, ForgeRepoRef) {
    let client = GitHubClient::new(&server.uri(), "tok-test", 600).expect("client");
    (client, repo(ForgeKind::GitHub, server))
}

fn gitlab(server: &MockServer) -> (GitLabClient, ForgeRepoRef) {
    let client = GitLabClient::new(&server.uri(), "tok-test", 600).expect("client");
    (client, repo(ForgeKind::GitLab, server))
}

fn gitea(server: &MockServer) -> (GiteaClient, ForgeRepoRef) {
    let client =
        GiteaClient::new(ForgeKind::Forgejo, &server.uri(), "tok-test", 600).expect("client");
    (client, repo(ForgeKind::Forgejo, server))
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn mount(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

/// The requests that could have changed something. A GraphQL query is a POST
/// that only reads.
async fn writes(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .filter(|request| {
            !request.url.path().ends_with("/graphql")
                || String::from_utf8_lossy(&request.body).contains("\"mutation")
        })
        .collect()
}

fn text(before: &str, after: &str) -> ForgeTextEdit {
    ForgeTextEdit {
        before: before.into(),
        after: after.into(),
    }
}

fn edit_comment(before: &str) -> ForgePrWrite {
    ForgePrWrite::EditComment {
        subject: comment("5"),
        text: text(before, "New"),
    }
}

fn comment(id: &str) -> ForgePrSubject {
    ForgePrSubject::Comment {
        comment_id: id.into(),
    }
}

fn review_comment(id: &str) -> ForgePrSubject {
    ForgePrSubject::ReviewComment {
        comment_id: id.into(),
    }
}

fn user(id: &str) -> ForgeReviewer {
    ForgeReviewer {
        kind: ForgeReviewerKind::User,
        id: id.into(),
        name: None,
    }
}

fn review(verdict: ForgeDraftReviewVerdict, body: &str, head: &str) -> ForgePrWrite {
    ForgePrWrite::SubmitReview {
        verdict,
        body: body.into(),
        comments: vec![ForgeLineComment {
            path: "a.rs".into(),
            previous_path: Some("old.rs".into()),
            old_line: Some(3),
            new_line: Some(4),
            body: "here".into(),
        }],
        expected_head: head.into(),
    }
}

/// Answers GitHub's three reads of what can be done.
async fn github_tools(server: &MockServer, pull: Value) {
    let answer = |pull: Value| {
        ok(json!({"data": {"repository": {
            "isArchived": false, "viewerPermission": "READ", "pullRequest": pull
        }}}))
    };
    let page = |nodes: Value| json!({"pageInfo": {"hasNextPage": false}, "nodes": nodes});
    for (query, pull) in [
        ("viewerDidAuthor", pull),
        (
            "comments(first: 100, after",
            json!({"comments": page(json!([
                {"databaseId": 5, "viewerCanUpdate": true, "viewerCanReact": true,
                 "reactionGroups": [
                    {"content": "HEART", "viewerHasReacted": true, "reactors": {"totalCount": 2}},
                    {"content": "EYES", "viewerHasReacted": false, "reactors": {"totalCount": 0}}
                 ]}
            ]))}),
        ),
        (
            "reviewThreads(first: 100, after",
            json!({"reviewThreads": page(json!([
                {"id": "T1", "isResolved": false, "viewerCanResolve": true,
                 "comments": {"nodes": [{"databaseId": 7, "viewerCanUpdate": false}]}},
                {"id": "T2", "isResolved": true, "viewerCanUnresolve": true,
                 "comments": {"nodes": []}},
                {"id": "T3", "isResolved": false, "viewerCanResolve": false,
                 "comments": {"nodes": []}}
            ]))}),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .and(body_string_contains(query))
            .respond_with(answer(pull))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn github_offers_what_its_own_flags_allow() {
    let server = MockServer::start().await;
    github_tools(
        &server,
        json!({
            "state": "OPEN", "headRefOid": HEAD, "viewerCanUpdate": true,
            "viewerDidAuthor": true,
            "reviewRequests": {"nodes": [
                {"requestedReviewer": {"__typename": "User", "login": "bob", "name": null}},
                {"requestedReviewer": {"__typename": "Team", "slug": "core", "name": "Core"}},
                {"requestedReviewer": null}
            ]}
        }),
    )
    .await;
    let (client, repo) = github(&server);
    let tools = client.pr_review_tools(&repo, 42).await.expect("tools");
    assert_eq!(tools.head_sha, HEAD);
    assert_eq!(tools.resolvable_threads, ["T1"]);
    assert_eq!(tools.reopenable_threads, ["T2"]);
    // An author can only comment, and a reader sets no labels or reviewers.
    assert_eq!(tools.verdicts, [ForgeDraftReviewVerdict::Comment]);
    assert!(!tools.can_label && !tools.can_request_reviewers);
    let asked: Vec<_> = tools
        .requested_reviewers
        .iter()
        .map(|reviewer| (reviewer.kind, reviewer.id.as_str()))
        .collect();
    assert_eq!(
        asked,
        [
            (ForgeReviewerKind::User, "bob"),
            (ForgeReviewerKind::Team, "core")
        ]
    );
    let find = |subject| {
        tools
            .subjects
            .iter()
            .find(|item| item.subject == subject)
            .expect("subject")
    };
    assert!(find(ForgePrSubject::PullRequest).can_edit);
    assert!(!find(review_comment("7")).can_edit);
    assert_eq!(
        find(comment("5")).reactions,
        [ForgeReactionCount {
            reaction: ForgeReaction::Heart,
            count: 2,
            mine: true
        }]
    );
}

/// rein's own GitHub sign-in has no `read:org`, and GitHub refuses a whole query
/// that names a team without it. Everything else still loads.
#[tokio::test]
async fn github_tools_load_with_a_token_that_may_not_read_teams() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_string_contains("on Team"))
        .respond_with(ok(json!({"errors": [{
            "type": "INSUFFICIENT_SCOPES",
            "message": "Your token has not been granted the required scopes: read:org"
        }]})))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    github_tools(
        &server,
        json!({
            "state": "OPEN", "headRefOid": "a".repeat(40), "viewerCanUpdate": true,
            "viewerCanReact": true, "viewerDidAuthor": false, "reactionGroups": [],
            "reviewRequests": {"nodes": [
                {"requestedReviewer": {"__typename": "User", "login": "bob", "name": null}},
                {"requestedReviewer": {"__typename": "Team"}}
            ]}
        }),
    )
    .await;
    let (client, repo) = github(&server);
    let tools = client.pr_review_tools(&repo, 42).await.expect("tools");
    let asked: Vec<_> = tools
        .requested_reviewers
        .iter()
        .map(|reviewer| reviewer.id.as_str())
        .collect();
    assert_eq!(asked, ["bob"]);
}

#[tokio::test]
async fn an_edit_over_a_newer_text_sends_nothing() {
    let server = MockServer::start().await;
    let newer = json!({
        "id": 5, "body": "Theirs", "issue_url": "https://x/issues/42",
        "title": "Theirs", "node_id": "IC_5"
    });
    for route in ["/issues/comments/5", "/pulls/42"] {
        mount(
            &server,
            "GET",
            &format!("{GITHUB}{route}"),
            ok(newer.clone()),
        )
        .await;
    }
    let (client, repo) = github(&server);
    let title = ForgePrWrite::Edit {
        title: Some(text("Mine", "Better")),
        body: None,
    };
    for write in [edit_comment("Mine"), title] {
        assert!(matches!(
            client.write_pr(&repo, 42, &write).await,
            Err(ForgeError::Conflict(_))
        ));
    }
    // The comment is another pull request's.
    assert!(matches!(
        client.write_pr(&repo, 4, &edit_comment("Theirs")).await,
        Err(ForgeError::NotFound(_))
    ));
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn a_github_comment_is_edited_and_reacted_to() {
    let server = MockServer::start().await;
    let route = format!("{GITHUB}/pulls/comments/7");
    mount(
        &server,
        "GET",
        &route,
        ok(json!({
            "id": 7, "body": "Old", "node_id": "PRRC_7", "pull_request_url": "https://x/pulls/42"
        })),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path(&route))
        .and(body_json(json!({"body": "New"})))
        .respond_with(ok(json!({"id": 7, "body": "New"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_string_contains("removeReaction(input"))
        .and(body_partial_json(json!({
            "variables": {"input": {"subjectId": "PRRC_7", "content": "ROCKET"}}
        })))
        .respond_with(ok(
            json!({"data": {"removeReaction": {"subject": {"id": "PRRC_7"}}}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = github(&server);
    let edit = ForgePrWrite::EditComment {
        subject: review_comment("7"),
        text: text("Old", "New"),
    };
    let react = ForgePrWrite::React {
        subject: review_comment("7"),
        reaction: ForgeReaction::Rocket,
        on: false,
    };
    for write in [edit, react] {
        assert!(
            client
                .write_pr(&repo, 42, &write)
                .await
                .expect("done")
                .changed
        );
    }
}

#[tokio::test]
async fn github_labels_must_exist_and_a_removed_one_is_no_error() {
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        &format!("{GITHUB}/labels/good%20first%20issue"),
        ok(json!({"name": "good first issue"})),
    )
    .await;
    mount(
        &server,
        "POST",
        &format!("{GITHUB}/issues/42/labels"),
        ok(json!([])),
    )
    .await;
    let (client, repo) = github(&server);
    let labels = |add: &str, remove: &[&str]| ForgePrWrite::SetLabels {
        add: vec![add.into()],
        remove: remove.iter().map(|name| (*name).into()).collect(),
    };
    // Unmounted routes answer 404.
    assert!(matches!(
        client.write_pr(&repo, 42, &labels("typo", &[])).await,
        Err(ForgeError::InvalidRequest(_))
    ));
    assert!(writes(&server).await.is_empty());
    let done = client
        .write_pr(&repo, 42, &labels("good first issue", &["gone"]))
        .await
        .expect("labels");
    assert!(done.changed && done.problem.is_none(), "{done:?}");
}

#[tokio::test]
async fn a_half_done_reviewer_change_says_so() {
    let server = MockServer::start().await;
    let route = format!("{GITHUB}/pulls/42/requested_reviewers");
    Mock::given(method("POST"))
        .and(path(&route))
        .and(body_json(
            json!({"reviewers": ["bob"], "team_reviewers": ["core"]}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "DELETE",
        &route,
        ResponseTemplate::new(422).set_body_json(json!({"message": "no"})),
    )
    .await;
    let (client, repo) = github(&server);
    let write = ForgePrWrite::SetReviewers {
        add: vec![
            user("bob"),
            ForgeReviewer {
                kind: ForgeReviewerKind::Team,
                ..user("core")
            },
        ],
        remove: vec![user("carol")],
    };
    let done = client.write_pr(&repo, 42, &write).await.expect("partly");
    assert!(done.changed);
    assert!(done.problem.is_some_and(|why| why.contains("not removed")));
}

/// A GitLab merge request by alice, read by the account `me`.
async fn gitlab_server() -> MockServer {
    let server = MockServer::start().await;
    let refs = json!({"base_sha": OTHER, "start_sha": OTHER, "head_sha": HEAD});
    mount(
        &server,
        "GET",
        GITLAB,
        ok(json!({
            "sha": HEAD, "diff_refs": refs, "title": "Fix", "description": "",
            "author": {"username": "alice"},
            "reviewers": [{"id": 1, "username": "bob"}]
        })),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v4/user",
        ok(json!({"username": "me"})),
    )
    .await;
    server
}

#[tokio::test]
async fn gitlab_maps_note_permissions_and_discussions() {
    let server = MockServer::start().await;
    let award = |name: &str, login: &str| json!({"name": name, "user": {"username": login}});
    let note = |id: &str, mine: bool, awards: Value| {
        json!({
            "id": format!("gid://gitlab/{id}"), "system": false,
            "userPermissions": {"adminNote": mine, "awardEmoji": true},
            "awardEmoji": {"nodes": awards}
        })
    };
    let discussion = |id: &str, resolved: bool, notes: Value| {
        json!({
            "id": format!("gid://gitlab/Discussion/{id}"), "resolvable": true,
            "resolved": resolved, "userPermissions": {"resolveNote": true},
            "notes": {"nodes": notes}
        })
    };
    mount(
        &server,
        "POST",
        "/api/graphql",
        ok(json!({"data": {
            "currentUser": {"username": "me"},
            "project": {"archived": false, "mergeRequest": {
                "state": "opened", "diffHeadSha": HEAD, "author": {"username": "alice"},
                "userPermissions": {
                    "updateMergeRequest": true, "adminMergeRequest": true,
                    "canApprove": true, "createNote": true
                },
                "awardEmoji": {"nodes": [award("thumbsup", "me"), award("parrot", "bob")]},
                "reviewers": {"nodes": [{"username": "bob", "name": "Bob"}]},
                "discussions": {"pageInfo": {"hasNextPage": false}, "nodes": [
                    discussion("aaa", false, json!([
                        note("DiffNote/11", false, json!([])),
                        note("DiffNote/12", true, json!([award("tada", "bob")]))
                    ])),
                    discussion("bbb", true, json!([note("DiscussionNote/13", true, json!([]))])),
                ]}
            }}
        }})),
    )
    .await;
    let (client, repo) = gitlab(&server);
    let tools = client.pr_review_tools(&repo, 42).await.expect("tools");
    assert_eq!(tools.resolvable_threads, ["aaa"]);
    assert_eq!(tools.reopenable_threads, ["bbb"]);
    assert_eq!(tools.verdicts.len(), 3);
    let editable: Vec<_> = tools
        .subjects
        .iter()
        .filter(|item| item.can_edit)
        .map(|item| item.subject.clone())
        .collect();
    assert_eq!(
        editable,
        [
            ForgePrSubject::PullRequest,
            review_comment("12"),
            comment("13")
        ]
    );
    assert_eq!(tools.subjects[0].reactions.len(), 1, "a parrot is left out");
    assert!(tools.subjects[0].reactions[0].mine);
}

#[tokio::test]
async fn a_gitlab_review_is_drafted_then_published_together() {
    let server = gitlab_server().await;
    let drafts = format!("{GITLAB}/draft_notes");
    mount(&server, "GET", &drafts, ok(json!([]))).await;
    Mock::given(method("POST"))
        .and(path(&drafts))
        .and(body_json(json!({"note": "Rename it"})))
        .respond_with(ok(json!({"id": 1})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(&drafts))
        .and(body_json(json!({"note": "here", "position": {
            "position_type": "text", "base_sha": OTHER, "start_sha": OTHER, "head_sha": HEAD,
            "old_path": "old.rs", "new_path": "a.rs", "old_line": 3, "new_line": 4
        }})))
        .respond_with(ok(json!({"id": 2})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{drafts}/bulk_publish")))
        .and(body_json(json!({"reviewer_state": "requested_changes"})))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "GET",
        &format!("{GITLAB}/reviewers"),
        ok(json!([{"user": {"username": "me"}, "state": "reviewed"}])),
    )
    .await;
    let (client, repo) = gitlab(&server);
    let write = review(ForgeDraftReviewVerdict::RequestChanges, "Rename it", HEAD);
    let done = client.write_pr(&repo, 42, &write).await.expect("published");
    // GitLab published it and dropped the verdict, which must not read as given.
    assert!(done.changed);
    assert!(
        done.problem
            .is_some_and(|why| why.contains("did not record"))
    );
}

#[tokio::test]
async fn a_gitlab_review_that_cannot_be_drafted_leaves_nothing_behind() {
    let server = gitlab_server().await;
    let drafts = format!("{GITLAB}/draft_notes");
    mount(&server, "GET", &drafts, ok(json!([]))).await;
    Mock::given(method("POST"))
        .and(path(&drafts))
        .and(body_json(json!({"note": "Hello"})))
        .respond_with(ok(json!({"id": 1})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(&drafts))
        .and(body_string_contains("position"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"message": "bad line"})))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{drafts}/1")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = gitlab(&server);
    let write = review(ForgeDraftReviewVerdict::Comment, "Hello", HEAD);
    let error = client
        .write_pr(&repo, 42, &write)
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("bad line"), "{error}");
    assert_eq!(writes(&server).await.len(), 3, "nothing was published");
}

#[tokio::test]
async fn a_started_review_or_a_newer_head_stops_a_review() {
    let server = gitlab_server().await;
    let drafts = format!("{GITLAB}/draft_notes");
    mount(&server, "GET", &drafts, ok(json!([{"id": 9}]))).await;
    let pull = json!({"head": {"sha": HEAD}, "state": "open"});
    mount(&server, "GET", &format!("{GITEA}/pulls/42"), ok(pull)).await;
    mount(
        &server,
        "GET",
        &format!("{GITEA}/pulls/42/reviews"),
        ok(json!([{"id": 3, "state": "PENDING"}])),
    )
    .await;
    let (gitlab, gitlab_repo) = gitlab(&server);
    let (gitea, gitea_repo) = gitea(&server);
    for (head, why) in [(HEAD, "unfinished review"), (OTHER, "head is now")] {
        let write = review(ForgeDraftReviewVerdict::Approve, "", head);
        for (client, repo) in [
            (&gitlab as &dyn Forge, &gitlab_repo),
            (&gitea as &dyn Forge, &gitea_repo),
        ] {
            let error = client.write_pr(repo, 42, &write).await.expect_err(why);
            assert!(matches!(error, ForgeError::Conflict(_)), "{error}");
            assert!(error.to_string().contains(why), "{error}");
        }
    }
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn a_gitlab_approval_names_its_commit() {
    let server = gitlab_server().await;
    let approve = |status: u16| {
        Mock::given(method("POST"))
            .and(path(format!("{GITLAB}/approve")))
            .and(body_json(json!({"sha": HEAD})))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({})))
            .up_to_n_times(1)
    };
    approve(201).mount(&server).await;
    approve(401).mount(&server).await;
    let (client, repo) = gitlab(&server);
    let write = ForgePrWrite::SubmitReview {
        verdict: ForgeDraftReviewVerdict::Approve,
        body: String::new(),
        comments: Vec::new(),
        expected_head: HEAD.into(),
    };
    client.write_pr(&repo, 42, &write).await.expect("approved");
    // Not `Unauthorized`: the token works, and must not be replaced.
    assert!(matches!(
        client.write_pr(&repo, 42, &write).await,
        Err(ForgeError::Forbidden { .. })
    ));
}

#[tokio::test]
async fn gitlab_keeps_the_other_reviewers_and_says_who_was_dropped() {
    let server = gitlab_server().await;
    mount(
        &server,
        "GET",
        "/api/v4/users",
        ok(json!([{"id": 2, "username": "carol"}])),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path(GITLAB))
        .and(body_json(json!({"reviewer_ids": [1, 2]})))
        .respond_with(ok(json!({"reviewers": [{"id": 1, "username": "bob"}]})))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = gitlab(&server);
    let write = ForgePrWrite::SetReviewers {
        add: vec![user("carol")],
        remove: Vec::new(),
    };
    let done = client.write_pr(&repo, 42, &write).await.expect("sent");
    assert!(done.problem.is_some_and(|why| why.contains("carol")));
}

#[tokio::test]
async fn gitlab_takes_back_only_its_own_reaction() {
    let server = gitlab_server().await;
    let awards = format!("{GITLAB}/notes/11/award_emoji");
    mount(
        &server,
        "GET",
        &awards,
        ok(json!([
            {"id": 70, "name": "heart", "user": {"username": "bob"}},
            {"id": 71, "name": "heart", "user": {"username": "me"}}
        ])),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{awards}/71")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let (client, repo) = gitlab(&server);
    let react = |on| ForgePrWrite::React {
        subject: comment("11"),
        reaction: ForgeReaction::Heart,
        on,
    };
    let again = client.write_pr(&repo, 42, &react(true)).await.expect("on");
    assert!(!again.changed, "it is there already");
    let off = client
        .write_pr(&repo, 42, &react(false))
        .await
        .expect("off");
    assert!(off.changed);
}

#[tokio::test]
async fn a_forgejo_review_goes_in_one_request() {
    let server = MockServer::start().await;
    let pull = json!({"head": {"sha": HEAD}, "state": "open"});
    mount(&server, "GET", &format!("{GITEA}/pulls/42"), ok(pull)).await;
    let reviews = format!("{GITEA}/pulls/42/reviews");
    mount(&server, "GET", &reviews, ok(json!([]))).await;
    Mock::given(method("POST"))
        .and(path(&reviews))
        .and(body_json(json!({
            "body": "", "event": "APPROVED", "commit_id": HEAD,
            "comments": [{"path": "a.rs", "body": "here", "new_position": 4}]
        })))
        .respond_with(ok(json!({"id": 8, "html_url": "https://x/r/8"})))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    mount(&server, "POST", &reviews, ResponseTemplate::new(502)).await;
    let (client, repo) = gitea(&server);
    let write = review(ForgeDraftReviewVerdict::Approve, "", HEAD);
    let done = client.write_pr(&repo, 42, &write).await.expect("submitted");
    assert_eq!(done.web_url.as_deref(), Some("https://x/r/8"));
    let error = client.write_pr(&repo, 42, &write).await.expect_err("lost");
    assert!(
        error.to_string().contains("before submitting again"),
        "{error}"
    );
}

#[tokio::test]
async fn forgejo_offers_an_author_their_own_comments_and_no_resolving() {
    let server = MockServer::start().await;
    let said = |id: u32, login: &str| {
        json!({
            "id": id, "body": "Hi", "user": {"login": login},
            "created_at": "2026-11-12T09:00:00Z"
        })
    };
    for (route, body) in [
        (
            "/pulls/42",
            json!({
                "head": {"sha": HEAD}, "state": "open", "user": {"login": "me"},
                "requested_reviewers": [{"login": "bob"}],
                "requested_reviewers_teams": [{"name": "core"}]
            }),
        ),
        ("", json!({"permissions": {"push": false, "admin": false}})),
        (
            "/issues/42/comments",
            json!([said(5, "bob"), said(6, "me")]),
        ),
        ("/pulls/42/reviews", json!([])),
        ("/pulls/42/comments", json!([])),
        (
            "/issues/42/reactions",
            json!([{"content": "+1", "user": {"login": "me"}}]),
        ),
        ("/issues/comments/6/reactions", json!([])),
    ] {
        mount(&server, "GET", &format!("{GITEA}{route}"), ok(body)).await;
    }
    mount(&server, "GET", "/api/v1/user", ok(json!({"login": "me"}))).await;
    let (client, repo) = gitea(&server);
    let tools = client.pr_review_tools(&repo, 42).await.expect("tools");
    let row: Vec<_> = tools
        .subjects
        .iter()
        .map(|item| (item.subject.clone(), item.can_edit, item.can_react))
        .collect();
    assert_eq!(
        row,
        [
            (ForgePrSubject::PullRequest, true, true),
            // Its reactions could not be read, so none are offered.
            (comment("5"), false, false),
            (comment("6"), true, true),
        ]
    );
    assert_eq!(tools.verdicts, [ForgeDraftReviewVerdict::Comment]);
    assert_eq!(tools.requested_reviewers.len(), 2);
    assert!(tools.resolvable_threads.is_empty() && tools.reopenable_threads.is_empty());
    let resolve = ForgePrWrite::ResolveThread {
        thread_id: "3".into(),
        resolved: true,
    };
    assert!(matches!(
        client.write_pr(&repo, 42, &resolve).await,
        Err(ForgeError::Unsupported(_))
    ));
}

#[tokio::test]
async fn a_forge_without_these_tools_asks_nothing() {
    let server = MockServer::start().await;
    // Bitbucket is only its cloud address, so this one is never contacted.
    let client =
        BitbucketClient::new("https://bitbucket.org", "tok-test", None, 600).expect("client");
    let repo = ForgeRepoRef {
        base_url: "https://bitbucket.org".into(),
        ..repo(ForgeKind::Bitbucket, &server)
    };
    assert!(!client.capabilities().pull_request_review);
    for refusal in [
        client.pr_review_tools(&repo, 42).await.map(drop),
        client
            .pr_choices(&repo, 42, ForgePrChoiceKind::Labels, "")
            .await
            .map(drop),
        client
            .write_pr(&repo, 42, &edit_comment("Old"))
            .await
            .map(drop),
    ] {
        assert!(matches!(refusal, Err(ForgeError::Unsupported(_))));
    }
}
