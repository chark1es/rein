//! Reading a pull request stack from a fake GitHub, and moving a layer onto
//! another base branch.

use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient};
use rein_protocol::{ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, body_partial_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PULL: &str = "/api/v3/repos/acme/widget/pulls/2";

fn repo(forge: ForgeKind, server: &MockServer) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

fn sha(number: u32) -> String {
    format!("{number:040x}")
}

fn node(number: u32, head: &str, base: &str) -> Value {
    json!({
        "number": number, "title": format!("PR {number}"), "isDraft": number == 2,
        "isCrossRepository": false, "headRefName": head, "headRefOid": sha(number),
        "baseRefName": base,
        "headRef": {"target": {"oid": sha(number)}, "refUpdateRule": null},
    })
}

fn page(open: Vec<Value>, merged: Vec<Value>, next: Option<&str>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"data": {"repository": {
        "defaultBranchRef": {"name": "main"},
        "open": {"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}, "nodes": open},
        "merged": {"nodes": merged},
    }}}))
}

async fn mount_page(server: &MockServer, after: Option<&str>, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_string_contains("open: pullRequests"))
        .and(body_partial_json(json!({"variables": {"after": after}})))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn github() -> (MockServer, GitHubClient, ForgeRepoRef) {
    let server = MockServer::start().await;
    let client = GitHubClient::new(&server.uri(), "tok-test", 600).expect("client");
    let repo = repo(ForgeKind::GitHub, &server);
    (server, client, repo)
}

#[tokio::test]
async fn a_stack_is_found_across_pages_without_forks_and_release_branches() {
    let (server, client, repo) = github().await;
    let mut fork = node(8, "b", "main");
    fork["isCrossRepository"] = json!(true);
    let mut protected = node(9, "next", "main");
    protected["headRef"]["refUpdateRule"] = json!({"allowsForcePushes": false});
    mount_page(
        &server,
        None,
        page(
            vec![
                node(1, "a", "main"),
                fork,
                protected,
                node(7, "main", "production"),
            ],
            vec![node(5, "old", "main")],
            Some("cursor-1"),
        ),
    )
    .await;
    mount_page(
        &server,
        Some("cursor-1"),
        page(
            vec![node(2, "b", "a"), node(4, "d", "next")],
            Vec::new(),
            None,
        ),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_partial_json(
            json!({"variables": {"h0": "a", "h1": "b"}}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": {"repository": {
                "l0": {"baseRef": {"compare": {"behindBy": 3}}},
                "l1": {"baseRef": {"compare": {"behindBy": 0}}},
            }}})),
        )
        .mount(&server)
        .await;

    let read = client.pr_stack(&repo, 2).await.expect("stack");
    let stack = read.stack;
    assert!(stack.complete);
    assert_eq!(stack.base_branch, "main");
    let layers: Vec<_> = stack
        .layers
        .iter()
        .map(|layer| (layer.number, layer.parent, layer.draft, layer.behind))
        .collect();
    assert_eq!(
        layers,
        [
            (1, None, false, Some(true)),
            (2, Some(1), true, Some(false))
        ]
    );
    assert_eq!(read.merged_heads, [sha(5)]);

    let into_protected = client.pr_stack(&repo, 4).await.expect("stack");
    assert_eq!(into_protected.stack.layers.len(), 1);
    assert!(matches!(
        client.pr_stack(&repo, 8).await,
        Err(ForgeError::Unsupported(_))
    ));
}

#[tokio::test]
async fn a_stack_is_shown_without_the_freshness_hint() {
    let (server, client, repo) = github().await;
    mount_page(
        &server,
        None,
        page(
            vec![node(1, "a", "main"), node(2, "b", "a")],
            Vec::new(),
            None,
        ),
    )
    .await;
    let read = client.pr_stack(&repo, 1).await.expect("stack");
    assert_eq!(read.stack.layers.len(), 2);
    assert!(read.stack.layers.iter().all(|layer| layer.behind.is_none()));
}

fn pull(state: &str, base: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "number": 2, "state": state, "base": {"ref": base}
    }))
}

#[tokio::test]
async fn a_layer_moves_only_from_the_base_it_was_seen_on() {
    for (state, base, moves, fine) in [
        ("open", "a", true, true),
        ("open", "main", false, true),
        ("open", "elsewhere", false, false),
        ("closed", "a", false, false),
    ] {
        let (server, client, repo) = github().await;
        Mock::given(method("GET"))
            .and(path(PULL))
            .respond_with(pull(state, base))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(PULL))
            .and(body_json(json!({"base": "main"})))
            .respond_with(pull("open", "main"))
            .expect(u64::from(moves))
            .mount(&server)
            .await;
        let result = client.retarget_pr(&repo, 2, "a", "main").await;
        assert_eq!(result.is_ok(), fine, "{state} on {base}: {result:?}");
        assert_eq!(result.unwrap_or_default(), moves);
    }
}

#[tokio::test]
async fn a_forge_without_stacks_says_so() {
    let server = MockServer::start().await;
    let client = GitLabClient::new(&server.uri(), "tok-test", 600).expect("client");
    let repo = repo(ForgeKind::GitLab, &server);
    assert!(matches!(
        client.pr_stack(&repo, 1).await,
        Err(ForgeError::Unsupported(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}
