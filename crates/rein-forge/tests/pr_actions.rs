//! Acting on pull requests against a mock of each forge: what each write
//! sends, that a moved head sends nothing, and which methods and actions a
//! forge's answers leave.

use rein_forge::{
    AzureDevOpsClient, BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient,
    act_on_pr,
};
use rein_protocol::{
    ForgeActionBlock, ForgeKind, ForgeMergeMethod, ForgePrAction, ForgePrNotice, ForgePrState,
    ForgeRepoRef, ForgeReviewVerdict,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SEEN: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555";
const MOVED: &str = "ffff1111bbbb2222cccc3333dddd4444eeee5555";

fn repo(forge: ForgeKind, server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

async fn on(server: &MockServer, verb: &str, route: &str, body: Value) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// The writes a server got, as method, path and body.
async fn writes(server: &MockServer) -> Vec<(String, String, Value)> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .map(|request| {
            (
                request.method.to_string(),
                request.url.path().to_owned(),
                serde_json::from_slice(&request.body).unwrap_or(Value::Null),
            )
        })
        .collect()
}

fn merge(method: ForgeMergeMethod) -> ForgePrAction {
    ForgePrAction::Merge { method }
}

fn review(verdict: ForgeReviewVerdict, body: &str) -> ForgePrAction {
    ForgePrAction::Review {
        verdict,
        body: body.into(),
    }
}

/// Every action but a merge, which reads more first.
fn plain_actions() -> Vec<ForgePrAction> {
    vec![
        review(ForgeReviewVerdict::Approve, ""),
        ForgePrAction::Close,
        ForgePrAction::Reopen,
        ForgePrAction::MarkReady,
        ForgePrAction::ResolveThread {
            thread_id: "11".into(),
            resolved: true,
        },
    ]
}

/// A head that moved is a conflict that says so, and nothing is written.
async fn refuses_a_moved_head(client: &dyn Forge, repo: &ForgeRepoRef, server: &MockServer) {
    let mut actions = plain_actions();
    actions.push(merge(ForgeMergeMethod::Merge));
    for action in actions {
        let error = act_on_pr(client, repo, 7, SEEN, &action).await.unwrap_err();
        let ForgeError::Conflict(message) = error else {
            panic!("{action:?}: {error:?}");
        };
        assert!(
            message.contains("new commits were pushed"),
            "{action:?}: {message}"
        );
    }
    assert_eq!(writes(server).await, Vec::new());
}

// ---------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------

const GITHUB: &str = "/api/v3/repos/acme/widget";

fn github_pr(sha: &str, change: Value) -> Value {
    let mut pr = json!({
        "number": 7,
        "node_id": "PR_node",
        "title": "Fix the widget",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": sha, "repo": {"full_name": "acme/widget"}},
        "base": {"ref": "main", "sha": "bbbb"},
        "mergeable": true,
        "mergeable_state": "clean",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "html_url": "https://github.com/acme/widget/pull/7"
    });
    for (key, value) in change.as_object().unwrap() {
        pr[key] = value.clone();
    }
    pr
}

async fn github(pr: Value, repository: Value, rules: Value) -> (MockServer, GitHubClient) {
    let server = MockServer::start().await;
    on(&server, "GET", &format!("{GITHUB}/pulls/7"), pr).await;
    on(&server, "GET", GITHUB, repository).await;
    on(&server, "GET", "/api/v3/user", json!({"login": "bob"})).await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/rules/branches/main"),
        rules,
    )
    .await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/pulls/7/reviews"),
        json!([]),
    )
    .await;
    let client = GitHubClient::new(&server.uri(), "fixture-token", 600).unwrap();
    (server, client)
}

fn github_repository() -> Value {
    json!({
        "private": true,
        "allow_merge_commit": true,
        "allow_squash_merge": true,
        "allow_rebase_merge": true,
        "permissions": {"admin": false, "push": true, "pull": true}
    })
}

#[tokio::test]
async fn github_merges_the_commit_that_was_seen() {
    let (server, client) = github(github_pr(SEEN, json!({})), github_repository(), json!([])).await;
    on(
        &server,
        "PUT",
        &format!("{GITHUB}/pulls/7/merge"),
        json!({"merged": true}),
    )
    .await;
    let repo = repo(ForgeKind::GitHub, &server);
    act_on_pr(&client, &repo, 7, SEEN, &merge(ForgeMergeMethod::Squash))
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        vec![(
            "PUT".to_owned(),
            format!("{GITHUB}/pulls/7/merge"),
            json!({"sha": SEEN, "merge_method": "squash"})
        )]
    );
}

#[tokio::test]
async fn github_refuses_a_head_that_moved() {
    let (server, client) =
        github(github_pr(MOVED, json!({})), github_repository(), json!([])).await;
    refuses_a_moved_head(&client, &repo(ForgeKind::GitHub, &server), &server).await;
}

/// The push lands between rein's read and the merge: GitHub's own check of
/// `sha` is what catches it.
#[tokio::test]
async fn a_push_during_the_merge_is_named_as_one() {
    let server = MockServer::start().await;
    // Two reads before the merge see the old head, the one after it the new.
    Mock::given(method("GET"))
        .and(path(format!("{GITHUB}/pulls/7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(github_pr(SEEN, json!({}))))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/pulls/7"),
        github_pr(MOVED, json!({})),
    )
    .await;
    on(&server, "GET", GITHUB, github_repository()).await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/pulls/7/reviews"),
        json!([]),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path(format!("{GITHUB}/pulls/7/merge")))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"message": "Head branch was modified."})),
        )
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "fixture-token", 600).unwrap();
    let error = act_on_pr(
        &client,
        &repo(ForgeKind::GitHub, &server),
        7,
        SEEN,
        &merge(ForgeMergeMethod::Merge),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, ForgeError::Conflict(message) if message.contains("new commits were pushed")),
        "{error:?}"
    );
}

#[tokio::test]
async fn github_keeps_review_and_close_when_a_later_page_fails_or_never_ends() {
    for truncated in [false, true] {
        let (server, client) =
            github(github_pr(SEEN, json!({})), github_repository(), json!([])).await;
        let repo = repo(ForgeKind::GitHub, &server);
        let link = format!(
            "<{}{GITHUB}/pulls/7/reviews?page=2>; rel=\"next\"",
            server.uri()
        );
        Mock::given(method("GET"))
            .and(path(format!("{GITHUB}/pulls/7/reviews")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Link", link.as_str())
                    .set_body_json(json!([{
                        "state":"APPROVED","user":{"login":"bob"},"commit_id":SEEN
                    }])),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        if !truncated {
            Mock::given(method("GET"))
                .and(path(format!("{GITHUB}/pulls/7/reviews")))
                .and(wiremock::matchers::query_param("page", "2"))
                .respond_with(ResponseTemplate::new(403))
                .with_priority(1)
                .mount(&server)
                .await;
        }
        let actions = client.pr_actions(&repo, 7).await.unwrap();
        assert!(
            actions.approve.available
                && actions.request_changes.available
                && actions.close.available
        );
        assert_eq!(actions.merge.block, Some(ForgeActionBlock::Checking));
        assert!(
            act_on_pr(&client, &repo, 7, SEEN, &merge(ForgeMergeMethod::Merge))
                .await
                .is_err()
        );
        assert!(writes(&server).await.is_empty());
    }
}

#[tokio::test]
async fn github_says_why_a_merge_is_unavailable_and_never_sends_it() {
    for (change, block) in [
        (
            json!({"mergeable_state": "blocked"}),
            ForgeActionBlock::Rules,
        ),
        (
            json!({"mergeable_state": "behind"}),
            ForgeActionBlock::Behind,
        ),
        (
            json!({"mergeable": false, "mergeable_state": "dirty"}),
            ForgeActionBlock::Conflicts,
        ),
        (
            json!({"mergeable": null, "mergeable_state": "unknown"}),
            ForgeActionBlock::Checking,
        ),
        (json!({"draft": true}), ForgeActionBlock::Draft),
        (json!({"state": "closed"}), ForgeActionBlock::NotApplicable),
    ] {
        let (server, client) =
            github(github_pr(SEEN, change), github_repository(), json!([])).await;
        let repo = repo(ForgeKind::GitHub, &server);
        let actions = client.pr_actions(&repo, 7).await.unwrap();
        assert_eq!(actions.merge.block, Some(block));
        let error = act_on_pr(&client, &repo, 7, SEEN, &merge(ForgeMergeMethod::Merge))
            .await
            .unwrap_err();
        assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
        assert_eq!(writes(&server).await, Vec::new(), "{block:?}");
    }
}

#[tokio::test]
async fn github_offers_only_the_methods_repository_and_rules_allow() {
    let mut repository = github_repository();
    repository["allow_rebase_merge"] = json!(false);
    let (server, client) = github(
        github_pr(SEEN, json!({})),
        repository.clone(),
        json!([{"type": "required_linear_history"}]),
    )
    .await;
    let target = repo(ForgeKind::GitHub, &server);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert_eq!(actions.merge_methods, vec![ForgeMergeMethod::Squash]);
    let error = act_on_pr(&client, &target, 7, SEEN, &merge(ForgeMergeMethod::Merge))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("merge method"), "{error}");

    let (server, client) = github(
        github_pr(SEEN, json!({})),
        repository,
        json!([
            {"type": "pull_request", "parameters": {"allowed_merge_methods": ["merge"]}},
            {"type": "merge_queue"}
        ]),
    )
    .await;
    let actions = client
        .pr_actions(&repo(ForgeKind::GitHub, &server), 7)
        .await
        .unwrap();
    assert_eq!(actions.merge_methods, vec![ForgeMergeMethod::Merge]);
    assert_eq!(actions.merge.block, Some(ForgeActionBlock::MergeQueue));
}

#[tokio::test]
async fn github_permissions_and_scopes_decide_the_actions() {
    let mut reader = github_repository();
    reader["permissions"] = json!({"admin": false, "push": false, "pull": true});
    let (server, client) = github(github_pr(SEEN, json!({})), reader, json!([])).await;
    let actions = client
        .pr_actions(&repo(ForgeKind::GitHub, &server), 7)
        .await
        .unwrap();
    assert_eq!(actions.merge.block, Some(ForgeActionBlock::NotPermitted));
    assert_eq!(actions.close.block, Some(ForgeActionBlock::NotPermitted));
    assert!(actions.approve.available, "a reader may review");

    let own = github_pr(SEEN, json!({"user": {"login": "bob"}}));
    let (server, client) = github(own, github_repository(), json!([])).await;
    let actions = client
        .pr_actions(&repo(ForgeKind::GitHub, &server), 7)
        .await
        .unwrap();
    assert_eq!(
        actions.approve.block,
        Some(ForgeActionBlock::OwnPullRequest)
    );
    assert!(actions.merge.available && actions.close.available);

    // A classic token names its scopes on every answer.
    let server = MockServer::start().await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/pulls/7"),
        github_pr(SEEN, json!({})),
    )
    .await;
    on(
        &server,
        "GET",
        &format!("{GITHUB}/pulls/7/reviews"),
        json!([]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(GITHUB))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-oauth-scopes", "public_repo, read:user")
                .set_body_json(github_repository()),
        )
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), "fixture-token", 600).unwrap();
    let actions = client
        .pr_actions(&repo(ForgeKind::GitHub, &server), 7)
        .await
        .unwrap();
    for support in [actions.merge, actions.approve, actions.close] {
        assert_eq!(support.block, Some(ForgeActionBlock::TokenScope));
    }
}

#[tokio::test]
async fn github_reviews_close_ready_and_threads() {
    let (server, client) = github(
        github_pr(SEEN, json!({"draft": true})),
        github_repository(),
        json!([]),
    )
    .await;
    let target = repo(ForgeKind::GitHub, &server);
    on(
        &server,
        "POST",
        &format!("{GITHUB}/pulls/7/reviews"),
        json!({"id": 1}),
    )
    .await;
    on(&server, "PATCH", &format!("{GITHUB}/pulls/7"), json!({})).await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_partial_json(json!({"variables": {"number": 7}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"repository": {"pullRequest": {"reviewThreads": {
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "nodes": [{
                    "id": "PRRT_1", "isResolved": false, "isOutdated": false,
                    "path": "src/lib.rs", "line": 1, "originalLine": 1, "diffSide": "RIGHT",
                    "comments": {"pageInfo": {"hasNextPage": false}, "nodes": [{
                        "id": "PRRC_1", "databaseId": 1, "body": "hm",
                        "createdAt": "2026-01-01T00:00:00Z", "updatedAt": null, "url": "https://x",
                        "author": {"__typename": "User", "login": "bob"}, "replyTo": null
                    }]}
                }]
            }}}}
        })))
        .mount(&server)
        .await;
    on(&server, "POST", "/api/graphql", json!({"data": {}})).await;

    let blank = act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &review(ForgeReviewVerdict::RequestChanges, "  "),
    )
    .await
    .unwrap_err();
    assert!(matches!(blank, ForgeError::InvalidRequest(_)), "{blank:?}");

    for action in [
        review(ForgeReviewVerdict::RequestChanges, "Add a test."),
        ForgePrAction::Close,
        ForgePrAction::MarkReady,
        ForgePrAction::ResolveThread {
            thread_id: "PRRT_1".into(),
            resolved: false,
        },
    ] {
        act_on_pr(&client, &target, 7, SEEN, &action).await.unwrap();
    }
    let foreign = act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &ForgePrAction::ResolveThread {
            thread_id: "PRRT_of_another_pr".into(),
            resolved: true,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(foreign, ForgeError::NotFound(_)), "{foreign:?}");

    let sent = writes(&server).await;
    assert_eq!(
        sent[0].2,
        json!({"commit_id": SEEN, "event": "REQUEST_CHANGES", "body": "Add a test."})
    );
    assert_eq!(sent[1].0, "PATCH");
    assert_eq!(sent[1].2, json!({"state": "closed"}));
    let mutations: Vec<_> = sent
        .iter()
        .filter(|(.., body)| {
            body["query"]
                .as_str()
                .is_some_and(|query| query.starts_with("mutation"))
        })
        .map(|(.., body)| body.clone())
        .collect();
    assert_eq!(mutations.len(), 2, "the foreign thread sent none");
    assert!(
        mutations[0]["query"]
            .as_str()
            .unwrap()
            .contains("markPullRequestReadyForReview")
    );
    assert_eq!(mutations[0]["variables"], json!({"id": "PR_node"}));
    assert!(
        mutations[1]["query"]
            .as_str()
            .unwrap()
            .contains("unresolveReviewThread")
    );
    assert_eq!(mutations[1]["variables"], json!({"id": "PRRT_1"}));
}

#[tokio::test]
async fn a_closed_github_draft_reads_as_closed() {
    let (server, client) = github(
        github_pr(SEEN, json!({"draft": true, "state": "closed"})),
        github_repository(),
        json!([]),
    )
    .await;
    let target = repo(ForgeKind::GitHub, &server);
    let pr = client.get_pr(&target, 7).await.unwrap();
    assert_eq!(pr.summary.state, ForgePrState::Closed);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert!(actions.reopen.available && !actions.mark_ready.available);
}

// ---------------------------------------------------------------------------
// GitLab
// ---------------------------------------------------------------------------

const GITLAB: &str = "/api/v4/projects/acme%2Fwidget";

fn gitlab_mr(sha: &str, change: Value) -> Value {
    let mut mr = json!({
        "iid": 7,
        "title": "Draft: Fix the widget",
        "state": "opened",
        "draft": false,
        "author": {"id": 1, "username": "alice"},
        "source_branch": "alice/fix",
        "target_branch": "main",
        "source_project_id": 5,
        "target_project_id": 5,
        "sha": sha,
        "detailed_merge_status": "mergeable",
        "user": {"can_merge": true},
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "web_url": "https://gitlab.com/acme/widget/-/merge_requests/7"
    });
    for (key, value) in change.as_object().unwrap() {
        mr[key] = value.clone();
    }
    mr
}

async fn gitlab(mr: Value) -> (MockServer, GitLabClient) {
    let server = MockServer::start().await;
    on(&server, "GET", &format!("{GITLAB}/merge_requests/7"), mr).await;
    on(
        &server,
        "GET",
        GITLAB,
        json!({
            "merge_method": "ff",
            "squash_option": "default_on",
            "permissions": {"project_access": {"access_level": 30}, "group_access": null}
        }),
    )
    .await;
    on(
        &server,
        "GET",
        "/api/v4/user",
        json!({"id": 2, "username": "bob"}),
    )
    .await;
    let client = GitLabClient::new(&server.uri(), "fixture-token", 600).unwrap();
    (server, client)
}

#[tokio::test]
async fn gitlab_pins_the_merge_and_the_approval() {
    let (server, client) = gitlab(gitlab_mr(SEEN, json!({}))).await;
    let target = repo(ForgeKind::GitLab, &server);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert_eq!(
        actions.merge_methods,
        vec![ForgeMergeMethod::Squash, ForgeMergeMethod::FastForward]
    );
    assert_eq!(
        actions.request_changes.block,
        Some(ForgeActionBlock::Unsupported)
    );
    let mr = format!("{GITLAB}/merge_requests/7");
    on(&server, "PUT", &format!("{mr}/merge"), json!({})).await;
    on(&server, "POST", &format!("{mr}/approve"), json!({})).await;
    on(&server, "PUT", &mr, json!({})).await;
    on(&server, "PUT", &format!("{mr}/discussions/ab12"), json!({})).await;

    act_on_pr(&client, &target, 7, SEEN, &merge(ForgeMergeMethod::Squash))
        .await
        .unwrap();
    // The verdict counts although its note finds no endpoint here.
    let approved = act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &review(ForgeReviewVerdict::Approve, "Nice."),
    )
    .await
    .unwrap();
    assert_eq!(approved.notice, Some(ForgePrNotice::CommentNotPosted));
    act_on_pr(&client, &target, 7, SEEN, &ForgePrAction::MarkReady)
        .await
        .unwrap();
    act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &ForgePrAction::ResolveThread {
            thread_id: "ab12".into(),
            resolved: true,
        },
    )
    .await
    .unwrap();
    let bodies: Vec<_> = writes(&server)
        .await
        .into_iter()
        .filter(|(_, path, _)| !path.ends_with("/notes"))
        .map(|(.., body)| body)
        .collect();
    assert_eq!(
        bodies,
        vec![
            json!({"sha": SEEN, "squash": true}),
            json!({"sha": SEEN}),
            json!({"title": "Fix the widget"}),
            json!({"resolved": true}),
        ]
    );
    let escape = act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &ForgePrAction::ResolveThread {
            thread_id: "../../7/merge".into(),
            resolved: true,
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(escape, ForgeError::InvalidRequest(_)),
        "{escape:?}"
    );
}

#[tokio::test]
async fn gitlab_refuses_a_head_that_moved() {
    let (server, client) = gitlab(gitlab_mr(MOVED, json!({}))).await;
    refuses_a_moved_head(&client, &repo(ForgeKind::GitLab, &server), &server).await;
}

#[tokio::test]
async fn gitlab_statuses_become_reasons_and_a_refused_merge_is_a_permission() {
    for (status, block) in [
        ("ci_must_pass", ForgeActionBlock::RequiredChecks),
        ("not_approved", ForgeActionBlock::Rules),
        ("need_rebase", ForgeActionBlock::Behind),
        ("conflict", ForgeActionBlock::Conflicts),
        ("checking", ForgeActionBlock::Checking),
        ("something_newer", ForgeActionBlock::NotMergeable),
    ] {
        let (server, client) =
            gitlab(gitlab_mr(SEEN, json!({"detailed_merge_status": status}))).await;
        let actions = client
            .pr_actions(&repo(ForgeKind::GitLab, &server), 7)
            .await
            .unwrap();
        assert_eq!(actions.merge.block, Some(block), "{status}");
    }

    // GitLab says 401 for "you may not", which must not read as a bad token.
    let (server, client) = gitlab(gitlab_mr(SEEN, json!({}))).await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"message": "401"})))
        .mount(&server)
        .await;
    let error = act_on_pr(
        &client,
        &repo(ForgeKind::GitLab, &server),
        7,
        SEEN,
        &merge(ForgeMergeMethod::Squash),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ForgeError::Forbidden { .. }), "{error:?}");
}

// ---------------------------------------------------------------------------
// Gitea and Forgejo
// ---------------------------------------------------------------------------

const GITEA: &str = "/api/v1/repos/acme/widget";

async fn gitea(sha: &str, change: Value) -> (MockServer, GiteaClient) {
    let server = MockServer::start().await;
    let mut pr = json!({
        "number": 7,
        "title": "WIP: Fix the widget",
        "state": "open",
        "draft": false,
        "mergeable": true,
        "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": sha, "repo": {"full_name": "alice/widget"}},
        "base": {"ref": "main", "sha": "bbbb"},
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "html_url": "https://forge.test/acme/widget/pulls/7"
    });
    for (key, value) in change.as_object().unwrap() {
        pr[key] = value.clone();
    }
    on(&server, "GET", &format!("{GITEA}/pulls/7"), pr).await;
    on(
        &server,
        "GET",
        GITEA,
        json!({
            "allow_merge_commits": true,
            "allow_squash_merge": false,
            "allow_rebase": true,
            "allow_rebase_explicit": true,
            "default_merge_style": "rebase",
            "permissions": {"admin": false, "push": true, "pull": true}
        }),
    )
    .await;
    on(&server, "GET", "/api/v1/user", json!({"login": "bob"})).await;
    on(
        &server,
        "GET",
        &format!("{GITEA}/pulls/7/reviews"),
        json!([{"user": {"login": "bob"}, "state": "APPROVED", "commit_id": SEEN}]),
    )
    .await;
    let client = GiteaClient::new(ForgeKind::Forgejo, &server.uri(), "token", 600).unwrap();
    (server, client)
}

#[tokio::test]
async fn gitea_pins_the_merge_and_names_its_styles() {
    let (server, client) = gitea(SEEN, json!({})).await;
    let target = repo(ForgeKind::Forgejo, &server);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert_eq!(
        actions.merge_methods,
        vec![
            ForgeMergeMethod::Rebase,
            ForgeMergeMethod::Merge,
            ForgeMergeMethod::RebaseMerge
        ],
        "the repository's default comes first"
    );
    assert_eq!(actions.head_repo.as_deref(), Some("alice/widget"));
    assert!(actions.start.available, "a fork has a ref on this forge");
    assert_eq!(
        actions.approve.block,
        Some(ForgeActionBlock::AlreadyApproved)
    );
    assert_eq!(
        actions.resolve_threads.block,
        Some(ForgeActionBlock::Unsupported)
    );
    on(
        &server,
        "POST",
        &format!("{GITEA}/pulls/7/merge"),
        json!({}),
    )
    .await;
    on(&server, "PATCH", &format!("{GITEA}/pulls/7"), json!({})).await;
    act_on_pr(
        &client,
        &target,
        7,
        SEEN,
        &merge(ForgeMergeMethod::RebaseMerge),
    )
    .await
    .unwrap();
    act_on_pr(&client, &target, 7, SEEN, &ForgePrAction::MarkReady)
        .await
        .unwrap();
    let bodies: Vec<_> = writes(&server)
        .await
        .into_iter()
        .map(|(.., body)| body)
        .collect();
    assert_eq!(
        bodies,
        vec![
            json!({"Do": "rebase-merge", "head_commit_id": SEEN}),
            json!({"title": "Fix the widget"}),
        ]
    );
}

#[tokio::test]
async fn gitea_refuses_a_head_that_moved_and_an_unmergeable_request() {
    let (server, client) = gitea(MOVED, json!({})).await;
    refuses_a_moved_head(&client, &repo(ForgeKind::Forgejo, &server), &server).await;

    let (server, client) = gitea(SEEN, json!({})).await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(405).set_body_json(json!({"message": "Not enough approvals"})),
        )
        .mount(&server)
        .await;
    let error = act_on_pr(
        &client,
        &repo(ForgeKind::Forgejo, &server),
        7,
        SEEN,
        &merge(ForgeMergeMethod::Merge),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, ForgeError::Conflict(message) if message == "Not enough approvals"),
        "{error:?}"
    );
}

// ---------------------------------------------------------------------------
// Bitbucket Cloud
// ---------------------------------------------------------------------------

const BITBUCKET: &str = "/2.0/repositories/acme/widget";

async fn bitbucket(sha: &str, change: Value) -> (MockServer, BitbucketClient) {
    let server = MockServer::start().await;
    let mut pr: Value =
        serde_json::from_str(include_str!("fixtures/bitbucket_pr_42.json")).unwrap();
    pr["id"] = json!(7);
    pr["source"]["commit"]["hash"] = json!(sha);
    for (key, value) in change.as_object().unwrap() {
        pr[key] = value.clone();
    }
    on(&server, "GET", &format!("{BITBUCKET}/pullrequests/7"), pr).await;
    on(
        &server,
        "GET",
        &format!("{BITBUCKET}/refs/branches/main"),
        json!({
            "name": "main",
            "merge_strategies": ["merge_commit", "squash", "squash_fast_forward"],
            "default_merge_strategy": "squash"
        }),
    )
    .await;
    on(&server, "GET", "/2.0/user", json!({"uuid": "{carol-uuid}"})).await;
    let client = BitbucketClient::new(&server.uri(), "token", None, 600).unwrap();
    (server, client)
}

#[tokio::test]
async fn bitbucket_reads_the_head_before_every_write() {
    // Bitbucket abbreviates commits.
    let short = &SEEN[..12];
    let (server, client) = bitbucket(short, json!({"draft": true})).await;
    let target = repo(ForgeKind::Bitbucket, &server);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert_eq!(
        actions.merge_methods,
        vec![ForgeMergeMethod::Squash, ForgeMergeMethod::Merge]
    );
    assert_eq!(
        actions.approve.block,
        Some(ForgeActionBlock::AlreadyApproved)
    );
    assert_eq!(
        actions.reopen.block,
        Some(ForgeActionBlock::Unsupported),
        "declining is final, which is said before it happens"
    );
    let pr = format!("{BITBUCKET}/pullrequests/7");
    on(&server, "PUT", &pr, json!({})).await;
    on(&server, "POST", &format!("{pr}/request-changes"), json!({})).await;
    on(&server, "POST", &format!("{pr}/decline"), json!({})).await;
    Mock::given(method("DELETE"))
        .and(path(format!("{pr}/comments/11/resolve")))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    for action in [
        ForgePrAction::MarkReady,
        review(ForgeReviewVerdict::RequestChanges, "Add a test."),
        ForgePrAction::Close,
        ForgePrAction::ResolveThread {
            thread_id: "11".into(),
            resolved: false,
        },
    ] {
        act_on_pr(&client, &target, 7, short, &action)
            .await
            .unwrap();
    }
    let sent = writes(&server).await;
    assert_eq!(sent[0].2["draft"], json!(false));
    assert_eq!(
        sent[0].2["reviewers"],
        json!([{"uuid": "{bob-uuid}"}]),
        "a PUT must not drop the reviewers"
    );
    assert_eq!(sent[1].1, format!("{pr}/request-changes"));
    assert_eq!(sent[2].1, format!("{pr}/comments"));
    assert_eq!(sent[3].1, format!("{pr}/decline"));
    assert_eq!(sent[4].0, "DELETE");
}

#[tokio::test]
async fn bitbucket_merges_and_says_when_it_is_still_merging() {
    let (server, client) = bitbucket(SEEN, json!({})).await;
    let target = repo(ForgeKind::Bitbucket, &server);
    on(
        &server,
        "POST",
        &format!("{BITBUCKET}/pullrequests/7/merge"),
        json!({}),
    )
    .await;
    let acted = act_on_pr(&client, &target, 7, SEEN, &merge(ForgeMergeMethod::Squash))
        .await
        .unwrap();
    assert_eq!(acted.notice, Some(ForgePrNotice::StillMerging));
    assert_eq!(
        writes(&server).await[0].2,
        json!({"type": "pullrequest", "merge_strategy": "squash", "close_source_branch": true})
    );
}

#[tokio::test]
async fn bitbucket_refuses_a_head_that_moved_and_cannot_start_on_a_fork() {
    let (server, client) = bitbucket(MOVED, json!({})).await;
    refuses_a_moved_head(&client, &repo(ForgeKind::Bitbucket, &server), &server).await;

    let fork = json!({"source": {
        "branch": {"name": "main"},
        "commit": {"hash": SEEN},
        "repository": {"full_name": "alice/widget"}
    }});
    let (server, client) = bitbucket(SEEN, fork).await;
    let actions = client
        .pr_actions(&repo(ForgeKind::Bitbucket, &server), 7)
        .await
        .unwrap();
    assert_eq!(actions.start.block, Some(ForgeActionBlock::Unsupported));
}

// ---------------------------------------------------------------------------
// Azure DevOps
// ---------------------------------------------------------------------------

const AZURE: &str = "/acme/platform/_apis/git/repositories/widget/pullrequests/7";

async fn azure(sha: &str, change: Value, policies: Value) -> (MockServer, AzureDevOpsClient) {
    let server = MockServer::start().await;
    let mut pr: Value = serde_json::from_str(include_str!("fixtures/azure_pr_7.json")).unwrap();
    pr["lastMergeSourceCommit"]["commitId"] = json!(sha);
    for (key, value) in change.as_object().unwrap() {
        pr[key] = value.clone();
    }
    on(&server, "GET", AZURE, pr).await;
    on(
        &server,
        "GET",
        "/acme/platform/_apis/policy/evaluations",
        json!({"value": policies}),
    )
    .await;
    on(
        &server,
        "GET",
        "/acme/_apis/connectionData",
        json!({"authenticatedUser": {"id": "bob-guid"}}),
    )
    .await;
    let client =
        AzureDevOpsClient::new(&format!("{}/acme", server.uri()), "fixture-pat", 600).unwrap();
    (server, client)
}

fn azure_repo(server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge: ForgeKind::AzureDevOps,
        base_url: format!("{}/acme", server.uri()),
        owner: "platform".into(),
        repo: "widget".into(),
    }
}

fn azure_policy(status: &str, type_id: &str, settings: Value) -> Value {
    json!({
        "status": status,
        "configuration": {"isBlocking": true, "type": {"id": type_id}, "settings": settings}
    })
}

#[tokio::test]
async fn azure_completes_the_seen_commit_and_never_bypasses_a_policy() {
    let strategy = azure_policy(
        "approved",
        "fa4e907d-c16b-4a4c-9dfa-4916e5d171ab",
        json!({"allowSquash": true, "allowNoFastForward": false}),
    );
    let (server, client) = azure(
        SEEN,
        json!({"completionOptions": {
            "bypassPolicy": true, "bypassReason": "hurry", "deleteSourceBranch": true
        }}),
        json!([strategy]),
    )
    .await;
    let target = azure_repo(&server);
    let actions = client.pr_actions(&target, 7).await.unwrap();
    assert_eq!(actions.merge_methods, vec![ForgeMergeMethod::Squash]);
    assert!(actions.merge.available, "{:?}", actions.merge);
    assert_eq!(
        actions.approve.block,
        Some(ForgeActionBlock::AlreadyApproved)
    );
    on(&server, "PATCH", AZURE, json!({})).await;
    on(&server, "PATCH", &format!("{AZURE}/threads/11"), json!({})).await;
    on(
        &server,
        "PUT",
        &format!("{AZURE}/reviewers/bob-guid"),
        json!({}),
    )
    .await;
    act_on_pr(&client, &target, 7, SEEN, &merge(ForgeMergeMethod::Squash))
        .await
        .unwrap();
    for action in plain_actions() {
        act_on_pr(&client, &target, 7, SEEN, &action).await.unwrap();
    }
    let bodies: Vec<_> = writes(&server)
        .await
        .into_iter()
        .map(|(.., body)| body)
        .collect();
    assert_eq!(
        bodies,
        vec![
            json!({
                "status": "completed",
                "lastMergeSourceCommit": {"commitId": SEEN},
                "completionOptions": {
                    "bypassPolicy": false, "deleteSourceBranch": true, "mergeStrategy": "squash"
                }
            }),
            json!({"vote": 10}),
            json!({"status": "abandoned"}),
            json!({"status": "active"}),
            json!({"isDraft": false}),
            json!({"status": "fixed"}),
        ]
    );
}

#[tokio::test]
async fn azure_names_the_missing_check_before_other_policies() {
    let review = azure_policy(
        "running",
        "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd",
        json!({"minimumApproverCount": 1}),
    );
    let build = azure_policy(
        "queued",
        "0609b952-1397-4640-95ec-e00a01b2f659",
        json!({"buildDefinitionId": 1}),
    );
    for (policies, block) in [
        (json!([review, build]), ForgeActionBlock::RequiredChecks),
        (json!([build, review]), ForgeActionBlock::RequiredChecks),
        (json!([review]), ForgeActionBlock::Rules),
    ] {
        let (server, client) = azure(SEEN, json!({}), policies).await;
        let actions = client.pr_actions(&azure_repo(&server), 7).await.unwrap();
        assert_eq!(actions.merge.block, Some(block));
    }
}

#[tokio::test]
async fn azure_refuses_a_head_that_moved() {
    let (server, client) = azure(MOVED, json!({}), json!([])).await;
    refuses_a_moved_head(&client, &azure_repo(&server), &server).await;
}

/// A merge whose answer was lost is looked up, not reported as a failure. It
/// counts only for the commit it named.
#[tokio::test]
async fn a_merge_with_a_lost_answer_is_checked() {
    let route = format!("{GITLAB}/merge_requests/7");
    for (after, head, merged) in [
        ("merged", SEEN, true),
        ("merged", MOVED, false),
        ("opened", SEEN, false),
    ] {
        let server = MockServer::start().await;
        // The two reads before the merge, then the one that looks it up.
        Mock::given(method("GET"))
            .and(path(route.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(gitlab_mr(SEEN, json!({}))))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        on(
            &server,
            "GET",
            &route,
            gitlab_mr(head, json!({"state": after})),
        )
        .await;
        on(&server, "GET", GITLAB, json!({"merge_method": "merge"})).await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;
        let client = GitLabClient::new(&server.uri(), "fixture-token", 600).unwrap();
        let target = repo(ForgeKind::GitLab, &server);
        let result = act_on_pr(&client, &target, 7, SEEN, &merge(ForgeMergeMethod::Merge)).await;
        if merged {
            let pr = result.unwrap().pr.unwrap();
            assert_eq!(pr.summary.state, ForgePrState::Merged);
        } else {
            let error = result.unwrap_err();
            assert!(matches!(error, ForgeError::Unanswered(_)), "{error:?}");
            let told = error.to_string();
            assert_eq!(told.contains("merged now"), after == "merged", "{told}");
        }
    }
}

/// Only a write that may have arrived leaves its outcome open.
#[tokio::test]
async fn a_failure_before_the_write_is_not_an_open_question() {
    let route = format!("{GITLAB}/merge_requests/7");
    let close = ForgePrAction::Close;

    // The read before the write fails.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    let client = GitLabClient::new(&server.uri(), "fixture-token", 600).unwrap();
    let target = repo(ForgeKind::GitLab, &server);
    let error = act_on_pr(&client, &target, 7, SEEN, &close)
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Network(_)), "{error:?}");
    assert!(writes(&server).await.is_empty());

    // The write is answered with something that is no answer.
    for answer in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_string("<html>gateway</html>"),
    ] {
        let server = MockServer::start().await;
        on(&server, "GET", &route, gitlab_mr(SEEN, json!({}))).await;
        Mock::given(method("PUT"))
            .respond_with(answer)
            .mount(&server)
            .await;
        let client = GitLabClient::new(&server.uri(), "fixture-token", 600).unwrap();
        let target = repo(ForgeKind::GitLab, &server);
        let error = act_on_pr(&client, &target, 7, SEEN, &close)
            .await
            .unwrap_err();
        assert!(matches!(error, ForgeError::Unanswered(_)), "{error:?}");
    }

    // Nothing listens: a write that found no connection never left.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let http = rein_forge::ForgeHttp::new(
        ForgeKind::GitLab,
        &format!("http://127.0.0.1:{port}"),
        None,
        "",
        600,
    )
    .unwrap();
    let error = http
        .post_json(&format!("http://127.0.0.1:{port}/x"), &json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, ForgeError::Network(_)), "{error:?}");
}
