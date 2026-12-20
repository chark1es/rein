//! The forge HTTP layer: where the account's token may go, what a poll costs,
//! how rate limits are budgeted, and how large reads are bounded.

use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient};
use rein_protocol::{ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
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

/// A token-shaped value built at runtime, so no credential literal lands in
/// the source.
fn token() -> String {
    ["fixture", "-token-", "5f2c9a"].concat()
}

fn commit(sha: &str) -> Value {
    json!({
        "sha": sha,
        "id": sha,
        "title": "Change",
        "message": "Change",
        "commit": {"message": "Change", "author": {"name": "A", "date": "2024-05-01T10:00:00Z"}},
        "author": {"login": "alice"},
        "author_name": "A",
        "created_at": "2024-05-01T10:00:00Z",
    })
}

/// Every header value the other host saw, lowercased names.
async fn headers_seen(server: &MockServer) -> Vec<(String, String)> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .flat_map(|request| {
            request
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_ascii_lowercase(),
                        value.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The token stays on the forge's own origin
// ---------------------------------------------------------------------------

#[tokio::test]
async fn github_never_follows_a_next_link_to_another_host() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7/commits"))
        .respond_with(json_body(json!([commit("a1")])).insert_header(
            "link",
            format!("<{}/steal?page=2>; rel=\"next\"", elsewhere.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(json_body(json!([commit("b2")])))
        .mount(&elsewhere)
        .await;

    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let error = client
        .list_commits(&repo(ForgeKind::GitHub, &server.uri()), 7)
        .await
        .expect_err("a list that points elsewhere is not complete");
    assert!(matches!(error, ForgeError::Parse(_)), "{error:?}");
    assert!(error.to_string().contains("another host"), "{error}");
    let seen = elsewhere.received_requests().await.unwrap_or_default();
    assert!(seen.is_empty(), "the other host was asked: {seen:?}");
}

#[tokio::test]
async fn gitlab_never_follows_a_next_link_to_another_host() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v4/projects/acme%2Fwidget/merge_requests/7/commits",
        ))
        .respond_with(json_body(json!([commit("a1")])).insert_header(
            "link",
            format!("<{}/api/v4/steal?page=2>; rel=\"next\"", elsewhere.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(json_body(json!([commit("b2")])))
        .mount(&elsewhere)
        .await;

    let client = GitLabClient::new(&server.uri(), &token(), 120).expect("client");
    let error = client
        .list_commits(&repo(ForgeKind::GitLab, &server.uri()), 7)
        .await
        .expect_err("a list that points elsewhere is not complete");
    assert!(error.to_string().contains("another host"), "{error}");
    let seen = headers_seen(&elsewhere).await;
    assert!(seen.is_empty(), "the other host was asked: {seen:?}");
}

/// reqwest strips `Authorization` on a cross-host redirect but not GitLab's
/// `PRIVATE-TOKEN`: the redirect must not be followed at all.
#[tokio::test]
async fn gitlab_private_token_never_follows_a_redirect_to_another_host() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/api/v4/user", elsewhere.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(json_body(json!({"username": "mallory", "id": 1})))
        .mount(&elsewhere)
        .await;

    let client = GitLabClient::new(&server.uri(), &token(), 120).expect("client");
    let error = client.viewer().await.expect_err("the redirect is refused");
    let message = error.to_string();
    assert!(message.contains("another host"), "{message}");
    assert!(!message.contains(&token()), "{message}");
    let seen = headers_seen(&elsewhere).await;
    assert!(
        !seen
            .iter()
            .any(|(name, value)| name == "private-token" || value.contains(&token())),
        "the token reached the other host: {seen:?}"
    );
    assert!(seen.is_empty(), "the redirect was followed: {seen:?}");
}

/// A redirect that stays on the forge's own origin (a renamed project) is
/// still followed, token and all.
#[tokio::test]
async fn a_same_origin_redirect_is_still_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(301).insert_header(
            "location",
            format!("{}/api/v4/moved-user", server.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/moved-user"))
        .and(wiremock::matchers::header(
            "private-token",
            token().as_str(),
        ))
        .respond_with(json_body(
            json!({"username": "alice", "name": "Alice", "id": 1}),
        ))
        .mount(&server)
        .await;

    let client = GitLabClient::new(&server.uri(), &token(), 120).expect("client");
    let viewer = client.viewer().await.expect("same-origin redirect");
    assert_eq!(viewer.login, "alice");
}
