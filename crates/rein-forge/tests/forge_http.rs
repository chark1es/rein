//! The forge HTTP layer: where the account's token may go, what a poll costs,
//! how rate limits are budgeted, and how large reads are bounded.

use rein_forge::{BitbucketClient, Forge, ForgeError, GitHubClient, GitLabClient, GiteaClient};
use rein_protocol::{ForgeKind, ForgeNewPr, ForgePrFilter, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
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

/// A token imported from `glab` may be an OAuth token, which GitLab reads
/// only as Bearer; a pasted token keeps `PRIVATE-TOKEN`.
#[tokio::test]
async fn a_glab_token_is_sent_as_bearer_and_a_pasted_one_as_private_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(json_body(
            json!({"id": 1, "username": "alice", "name": "Alice"}),
        ))
        .mount(&server)
        .await;
    let account = |source| rein_protocol::ForgeAccount {
        account_id: "acct".into(),
        forge: ForgeKind::GitLab,
        base_url: server.uri(),
        username: Some("alice".into()),
        display_name: None,
        scopes: Vec::new(),
        source,
        created_at: chrono::Utc::now(),
    };
    let glab = rein_forge::client_for(
        &account(rein_protocol::ForgeCredentialSource::GlabCli),
        &token(),
    )
    .expect("client");
    glab.viewer().await.expect("viewer");
    let pasted = rein_forge::client_for(
        &account(rein_protocol::ForgeCredentialSource::Pat),
        &token(),
    )
    .expect("client");
    pasted.viewer().await.expect("viewer");
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    let header = |index: usize, name: &str| {
        requests[index]
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    };
    assert_eq!(
        header(0, "authorization"),
        Some(format!("Bearer {}", token()))
    );
    assert_eq!(header(0, "private-token"), None);
    assert_eq!(header(1, "private-token"), Some(token()));
    assert_eq!(header(1, "authorization"), None);
}

// ---------------------------------------------------------------------------
// What one poll costs
// ---------------------------------------------------------------------------

/// Answers `200` with an `ETag`, then `304` to a request that names it.
struct Revalidating {
    body: Value,
    etag: &'static str,
    link: Option<String>,
    /// How many `304`s it answered.
    not_modified: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl wiremock::Respond for Revalidating {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let matches = request
            .headers
            .get("if-none-match")
            .and_then(|value| value.to_str().ok())
            == Some(self.etag);
        if matches {
            self.not_modified
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return ResponseTemplate::new(304).insert_header("etag", self.etag);
        }
        let mut response = json_body(self.body.clone()).insert_header("etag", self.etag);
        if let Some(link) = &self.link {
            response = response.insert_header("link", link.as_str());
        }
        response
    }
}

async fn revalidating(server: &MockServer, at: &str, body: Value, etag: &'static str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(Revalidating {
            body,
            etag,
            link: None,
            not_modified: Default::default(),
        })
        .mount(server)
        .await;
}

fn github_pr() -> Value {
    json!({
        "number": 7,
        "title": "Fix the widget",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": "abc123", "repo": {"full_name": "acme/widget"}},
        "base": {"ref": "main", "sha": "def456"},
        "updated_at": "2024-05-01T12:00:00Z",
        "created_at": "2024-05-01T09:00:00Z",
        "html_url": "https://github.com/acme/widget/pull/7",
        "body": "Fixes the widget.",
        "mergeable": true,
        "additions": 1,
        "deletions": 1,
        "changed_files": 1,
        "commits": 1,
    })
}

async fn count(server: &MockServer, at: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.url.path() == at)
        .count()
}

async fn mount_github_pr(server: &MockServer) {
    let base = "/api/v3/repos/acme/widget";
    // GitHub's test merge, which GraphQL confirms below: the pull request is not
    // read a second time after its checks.
    let test_merge = "c".repeat(40);
    let mut pr = github_pr();
    pr["merge_commit_sha"] = json!(test_merge);
    revalidating(server, &format!("{base}/pulls/7"), pr, "\"pr\"").await;
    revalidating(
        server,
        &format!("{base}/pulls/7/reviews"),
        json!([{"id": 1, "user": {"login": "bob"}, "state": "APPROVED",
                "submitted_at": "2024-05-01T12:00:00Z", "body": ""}]),
        "\"reviews\"",
    )
    .await;
    revalidating(
        server,
        &format!("{base}/issues/7/comments"),
        json!([]),
        "\"general\"",
    )
    .await;
    revalidating(
        server,
        &format!("{base}/commits/abc123/check-runs"),
        json!({"total_count": 0, "check_runs": []}),
        "\"runs\"",
    )
    .await;
    revalidating(
        server,
        &format!("{base}/commits/abc123/status"),
        json!({"state": "success", "total_count": 0, "statuses": []}),
        "\"status\"",
    )
    .await;
    revalidating(
        server,
        &format!("{base}/rules/branches/main"),
        json!([]),
        "\"rules\"",
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{base}/branches/main/protection/required_status_checks"
        )))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({"message": "Branch not protected"})),
        )
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(json_body(json!({"data": {"repository": {"pullRequest": {
            "headRefOid": "abc123", "baseRefOid": "def456", "baseRefName": "main",
            "state": "OPEN", "isDraft": false,
            "potentialMergeCommit": {
                "oid": test_merge,
                "parents": {"nodes": [{"oid": "def456"}, {"oid": "abc123"}]},
                "statusCheckRollup": null,
            },
            "reviewThreads": {"pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": []}
        }}}})))
        .mount(server)
        .await;
}

#[tokio::test]
async fn opening_a_pr_after_a_watch_without_graphql_revalidates_inline_comments() {
    let server = MockServer::start().await;
    let base = "/api/v3/repos/acme/widget";
    let inline = format!("{base}/pulls/7/comments");
    for route in [
        &inline,
        &format!("{base}/pulls/7/reviews"),
        &format!("{base}/issues/7/comments"),
    ] {
        revalidating(&server, route, json!([]), "\"comments\"").await;
    }
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message":"Forbidden"})))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).unwrap();
    let repo = repo(ForgeKind::GitHub, &server.uri());
    rein_forge::background(client.list_comments(&repo, 7))
        .await
        .unwrap();
    // A second background read within ten seconds can reuse this page.
    // Opening the PR must ask again, with the REST fallback's ETag.
    client.list_comments(&repo, 7).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let reads: Vec<_> = requests.iter().filter(|r| r.url.path() == inline).collect();
    assert_eq!(reads.len(), 2);
    assert!(reads[1].headers.contains_key("if-none-match"));
}

/// One PR watch poll reads the PR, its reviews, its comments and its
/// checks. The PR and the reviews are each fetched once, a later poll
/// revalidates every list with its ETag, and a branch that has no
/// protection rule is not asked again on every poll.
#[tokio::test]
async fn a_watch_poll_reads_the_pr_and_reviews_once_and_revalidates_lists() {
    let server = MockServer::start().await;
    mount_github_pr(&server).await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let repo = repo(ForgeKind::GitHub, &server.uri());
    let base = "/api/v3/repos/acme/widget";

    let poll = || async {
        let pr = client.get_pr(&repo, 7).await.expect("pr");
        let comments = client.list_comments(&repo, 7).await.expect("comments");
        let checks = client.list_checks(&repo, 7).await.expect("checks");
        (pr, comments, checks)
    };
    let (pr, comments, _) = rein_forge::background(poll()).await;
    assert_eq!(pr.reviewers.len(), 1);
    assert_eq!(comments.reviews.len(), 1);
    assert_eq!(
        count(&server, &format!("{base}/pulls/7")).await,
        1,
        "the PR once"
    );
    assert_eq!(
        count(&server, &format!("{base}/pulls/7/reviews")).await,
        1,
        "reviews once"
    );

    // A person opens the PR: everything is asked again, conditionally.
    poll().await;
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(
        count(&server, &format!("{base}/pulls/7/comments")).await,
        0,
        "complete GraphQL threads need no second REST read",
    );
    let lists = [
        format!("{base}/pulls/7/reviews"),
        format!("{base}/issues/7/comments"),
        format!("{base}/rules/branches/main"),
    ];
    for list in &lists {
        let last = requests
            .iter()
            .rev()
            .find(|request| request.url.path() == list)
            .unwrap_or_else(|| panic!("{list} was read"));
        assert!(
            last.headers.get("if-none-match").is_some(),
            "{list} was not revalidated with its ETag"
        );
    }
    assert_eq!(
        count(
            &server,
            &format!("{base}/branches/main/protection/required_status_checks")
        )
        .await,
        1,
        "a missing protection rule is remembered"
    );
}

/// A `304` carries no `Link` header; the cached page's own `Link` must still
/// lead to the page after it.
#[tokio::test]
async fn a_revalidated_first_page_still_leads_to_the_next() {
    let server = MockServer::start().await;
    let page2 = format!(
        "{}/api/v3/repos/acme/widget/pulls/7/commits/page2",
        server.uri()
    );
    let page_one_304s = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7/commits"))
        .respond_with(Revalidating {
            body: json!([commit("a1")]),
            etag: "\"p1\"",
            link: Some(format!("<{page2}>; rel=\"next\"")),
            not_modified: std::sync::Arc::clone(&page_one_304s),
        })
        .mount(&server)
        .await;
    revalidating(
        &server,
        "/api/v3/repos/acme/widget/pulls/7/commits/page2",
        json!([commit("b2")]),
        "\"p2\"",
    )
    .await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let repo = repo(ForgeKind::GitHub, &server.uri());
    let first = client.list_commits(&repo, 7).await.expect("first");
    let second = client.list_commits(&repo, 7).await.expect("second");
    assert_eq!(first.commits.len(), 2);
    assert_eq!(
        page_one_304s.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "page one was revalidated with a 304"
    );
    assert_eq!(second.commits.len(), 2, "the 304 hid page two");
}

// ---------------------------------------------------------------------------
// Bitbucket and Gitea diffs
// ---------------------------------------------------------------------------

fn three_file_patch() -> String {
    ["a.rs", "b.rs", "c.rs"]
        .iter()
        .map(|file| {
            format!(
                "diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1 +1 @@\n-old\n+new\n"
            )
        })
        .collect()
}

fn bitbucket_pr(head: &str) -> Value {
    json!({
        "type": "pullrequest",
        "id": 7,
        "title": "Fix",
        "state": "OPEN",
        "draft": false,
        "author": {"display_name": "Alice", "nickname": "alice"},
        "source": {"branch": {"name": "alice/fix"}, "commit": {"hash": head}},
        "destination": {"branch": {"name": "main"}, "commit": {"hash": "bbbb1111"}},
        "created_on": "2024-05-01T09:00:00+00:00",
        "updated_on": "2024-05-01T12:00:00+00:00",
        "links": {"html": {"href": "https://bitbucket.org/acme/widget/pull-requests/7"}}
    })
}

/// Every Code-tab page of a Bitbucket PR used to download and parse the
/// whole patch; now the parsed patch is reused while the commits stay.
#[tokio::test]
async fn bitbucket_diff_pages_download_the_patch_once() {
    let server = MockServer::start().await;
    let api = "/2.0/repositories/acme/widget/pullrequests/7";
    Mock::given(method("GET"))
        .and(path(api))
        .respond_with(json_body(bitbucket_pr("aaaa1111")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/diff")))
        .respond_with(ResponseTemplate::new(200).set_body_string(three_file_patch()))
        .mount(&server)
        .await;
    let client = BitbucketClient::new(&server.uri(), &token(), None, 120).expect("client");
    let repo = repo(ForgeKind::Bitbucket, &server.uri());
    let mut paths = Vec::new();
    for page in 1..=3 {
        let diff = client.get_diff(&repo, 7, page, 1).await.expect("page");
        assert_eq!(diff.has_more, page < 3);
        paths.extend(diff.files.into_iter().map(|file| file.path));
    }
    assert_eq!(paths, ["a.rs", "b.rs", "c.rs"]);
    assert_eq!(count(&server, &format!("{api}/diff")).await, 1);
}

/// A patch over the body cap is never held: the files are listed from the
/// diffstat, without their lines.
#[tokio::test]
async fn bitbucket_an_oversized_patch_falls_back_to_the_diffstat() {
    let server = MockServer::start().await;
    let api = "/2.0/repositories/acme/widget/pullrequests/7";
    Mock::given(method("GET"))
        .and(path(api))
        .respond_with(json_body(bitbucket_pr("aaaa2222")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/diff")))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("x".repeat(rein_forge::MAX_BODY_BYTES + 1)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/diffstat")))
        .respond_with(json_body(json!({
            "values": [{
                "status": "modified",
                "lines_added": 900000,
                "lines_removed": 1,
                "old": {"path": "vendor/huge.sql"},
                "new": {"path": "vendor/huge.sql"}
            }],
            "page": 1,
            "pagelen": 30
        })))
        .mount(&server)
        .await;
    let client = BitbucketClient::new(&server.uri(), &token(), None, 120).expect("client");
    let diff = client
        .get_diff(&repo(ForgeKind::Bitbucket, &server.uri()), 7, 1, 30)
        .await
        .expect("listed from the diffstat");
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "vendor/huge.sql");
    assert_eq!(diff.files[0].additions, 900000);
    assert!(diff.files[0].patch.is_none());
    assert!(!diff.has_more);
}

#[tokio::test]
async fn gitea_diff_pages_download_the_patch_once() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/pulls/5";
    Mock::given(method("GET"))
        .and(path(api))
        .respond_with(json_body(json!({
            "number": 5, "title": "Fix", "state": "open", "user": {"login": "alice"},
            "head": {"ref": "alice/fix", "sha": "abc123"},
            "base": {"ref": "main", "sha": "def456"},
            "updated_at": "2024-05-01T12:00:00Z",
            "html_url": "https://gitea.example.test/acme/widget/pulls/5",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}.diff")))
        .respond_with(ResponseTemplate::new(200).set_body_string(three_file_patch()))
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let repo = repo(ForgeKind::Gitea, &server.uri());
    for page in 1..=3 {
        let diff = client.get_diff(&repo, 5, page, 1).await.expect("page");
        assert_eq!(diff.files.len(), 1);
    }
    assert_eq!(count(&server, &format!("{api}.diff")).await, 1);
}

// ---------------------------------------------------------------------------
// Gitea pagination follows the server's page size
// ---------------------------------------------------------------------------

fn gitea_commit(index: usize) -> Value {
    json!({
        "sha": format!("{index:040x}"),
        "commit": {"message": format!("change {index}"),
                   "author": {"name": "A", "date": "2024-05-01T10:00:00Z"}},
        "author": {"login": "alice"},
        "created": "2024-05-01T10:00:00Z",
    })
}

/// A server whose `MAX_RESPONSE_ITEMS` is 20 answers `limit=50` with 20
/// rows; the list goes on until the stated total, not until "fewer than 50".
#[tokio::test]
async fn gitea_lists_keep_paging_when_the_server_caps_the_page_size() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/pulls/5/commits";
    for (page, rows) in [(1usize, 0..20usize), (2, 20..40), (3, 40..45)] {
        Mock::given(method("GET"))
            .and(path(api))
            .and(query_param("page", page.to_string().as_str()))
            .respond_with(
                json_body(Value::Array(rows.map(gitea_commit).collect()))
                    .insert_header("x-total-count", "45"),
            )
            .mount(&server)
            .await;
    }
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let commits = client
        .list_commits(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .expect("commits");
    assert_eq!(commits.commits.len(), 45);
    assert_eq!(count(&server, api).await, 3);
}

/// A later page that fails leaves the list incomplete: an error, never a
/// shorter list that looks whole.
#[tokio::test]
async fn gitea_a_failed_later_page_is_an_error() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/pulls/5/commits";
    Mock::given(method("GET"))
        .and(path(api))
        .and(query_param("page", "1"))
        .respond_with(
            json_body(Value::Array((0..20).map(gitea_commit).collect()))
                .insert_header("x-total-count", "45"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(api))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    client
        .list_commits(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .expect_err("page two failed");
}

#[tokio::test]
async fn gitea_pr_lists_say_more_when_the_server_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/widget/pulls"))
        .respond_with(
            json_body(Value::Array(
                (1..=20)
                    .map(|number| {
                        json!({
                            "number": number, "title": "Fix", "state": "open",
                            "user": {"login": "alice"},
                            "head": {"ref": "alice/fix", "sha": "abc123"},
                            "base": {"ref": "main", "sha": "def456"},
                            "updated_at": "2024-05-01T12:00:00Z",
                            "html_url": "https://gitea.example.test/acme/widget/pulls/1",
                        })
                    })
                    .collect(),
            ))
            .insert_header("x-total-count", "45"),
        )
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let page = client
        .list_prs(
            &repo(ForgeKind::Gitea, &server.uri()),
            &ForgePrFilter::Open,
            1,
        )
        .await
        .expect("prs");
    assert_eq!(page.prs.len(), 20);
    assert!(page.has_more, "20 of 45 is not the whole list");
}

// ---------------------------------------------------------------------------
// Opening a PR is idempotent
// ---------------------------------------------------------------------------

async fn mount_existing_pr(server: &MockServer, base: &str) {
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [{"message": "A pull request already exists for acme:feature."}],
        })))
        .mount(server)
        .await;
    let mut pr = github_pr();
    pr["head"]["ref"] = json!("feature");
    pr["base"]["ref"] = json!(base);
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .and(query_param("head", "acme:feature"))
        .respond_with(json_body(json!([pr.clone()])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(json_body(pr))
        .mount(server)
        .await;
}

fn new_pr() -> ForgeNewPr {
    ForgeNewPr {
        title: "Fix".into(),
        body: String::new(),
        head: "feature".into(),
        head_repo: None,
        base: "main".into(),
        draft: false,
    }
}

/// The first attempt timed out after GitHub created the PR, and the retry is
/// refused with "already exists": the open PR for the same head and base is
/// the answer.
#[tokio::test]
async fn opening_a_pr_that_already_exists_reuses_it() {
    let server = MockServer::start().await;
    mount_existing_pr(&server, "main").await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let pr = rein_forge::open_pr_idempotent(
        &client,
        &repo(ForgeKind::GitHub, &server.uri()),
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("reused");
    assert_eq!(pr.summary.number, 7);
}

/// An open PR from the same branch into another base is left alone.
#[tokio::test]
async fn a_pr_into_another_base_is_not_reused() {
    let server = MockServer::start().await;
    mount_existing_pr(&server, "release").await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let error = rein_forge::open_pr_idempotent(
        &client,
        &repo(ForgeKind::GitHub, &server.uri()),
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect_err("not the same base");
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
}

/// A draft the first, timed-out attempt created is found by the retry's
/// lookup: drafts count as open.
#[tokio::test]
async fn a_draft_opened_by_a_timed_out_attempt_is_reused() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [{"message": "A pull request already exists for acme:feature."}],
        })))
        .mount(&server)
        .await;
    let mut pr = github_pr();
    pr["head"]["ref"] = json!("feature");
    pr["draft"] = json!(true);
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .and(query_param("head", "acme:feature"))
        .respond_with(json_body(json!([pr.clone()])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(json_body(pr))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let mut request = new_pr();
    request.draft = true;
    let pr = rein_forge::open_pr_idempotent(
        &client,
        &repo(ForgeKind::GitHub, &server.uri()),
        &request,
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("the draft is reused");
    assert_eq!(pr.summary.number, 7);
    assert_eq!(pr.summary.state, rein_protocol::ForgePrState::Draft);
}

fn gitlab_mr(iid: u64, sha: &str) -> Value {
    json!({
        "iid": iid, "title": "Fix", "state": "opened", "draft": false,
        "author": {"username": "someone"},
        "source_branch": "feature", "target_branch": "main", "sha": sha,
        "updated_at": "2024-05-01T12:00:00Z",
        "web_url": format!("https://gitlab.example.test/acme/widget/-/merge_requests/{iid}"),
    })
}

async fn mount_gitlab_conflict(server: &MockServer, listed: Value) {
    use wiremock::matchers::path_regex;
    Mock::given(method("POST"))
        .and(path_regex(
            r"^/api/v4/projects/acme(%2F|/)widget/merge_requests$",
        ))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "message": ["Another open merge request already exists for this source branch: !9"],
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v4/projects/acme(%2F|/)widget/merge_requests$",
        ))
        .and(query_param("source_branch", "feature"))
        .respond_with(json_body(listed))
        .mount(server)
        .await;
    for iid in [8u64, 9] {
        let sha = if iid == 8 { "abc123" } else { "f0f0f0" };
        Mock::given(method("GET"))
            .and(path_regex(format!(
                r"^/api/v4/projects/acme(%2F|/)widget/merge_requests/{iid}$"
            )))
            .respond_with(json_body(gitlab_mr(iid, sha)))
            .mount(server)
            .await;
    }
}

async fn reads_of_mr(server: &MockServer, iid: u64) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request.method.as_str() == "GET"
                && (request
                    .url
                    .path()
                    .ends_with(&format!("/merge_requests/{iid}")))
        })
        .count()
}

/// GitLab lists merge requests from any fork by branch name. Two forks
/// with a `feature` branch into `main`: only the one whose head is the
/// commit rein pushed is reused, never the other fork's.
#[tokio::test]
async fn a_forks_request_from_a_same_named_branch_is_never_reused() {
    let server = MockServer::start().await;
    mount_gitlab_conflict(&server, json!([gitlab_mr(9, "f0f0f0")])).await;
    let client = GitLabClient::new(&server.uri(), &token(), 120).expect("client");
    let gitlab = repo(ForgeKind::GitLab, &server.uri());
    let error = rein_forge::open_pr_idempotent(
        &client,
        &gitlab,
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect_err("someone else's merge request");
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
    assert_eq!(reads_of_mr(&server, 9).await, 0);

    let server = MockServer::start().await;
    mount_gitlab_conflict(
        &server,
        json!([gitlab_mr(9, "f0f0f0"), gitlab_mr(8, "abc123")]),
    )
    .await;
    let client = GitLabClient::new(&server.uri(), &token(), 120).expect("client");
    let pr = rein_forge::open_pr_idempotent(
        &client,
        &repo(ForgeKind::GitLab, &server.uri()),
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("ours is reused");
    assert_eq!(pr.summary.number, 8);
    assert_eq!(reads_of_mr(&server, 9).await, 0);
}

/// The detail read is checked again: a PR retargeted between the list and
/// the detail is not reused, and nothing is reused without the pushed commit.
#[tokio::test]
async fn a_pr_is_reused_only_when_its_detail_still_matches() {
    let server = MockServer::start().await;
    mount_existing_pr(&server, "main").await;
    let mut moved = github_pr();
    moved["head"]["ref"] = json!("feature");
    moved["base"]["ref"] = json!("release");
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(json_body(moved))
        .with_priority(1)
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let github = repo(ForgeKind::GitHub, &server.uri());
    let error = rein_forge::open_pr_idempotent(
        &client,
        &github,
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(10),
    )
    .await
    .expect_err("retargeted");
    assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");

    let server = MockServer::start().await;
    mount_existing_pr(&server, "main").await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    for pushed in [None, Some("0000000")] {
        let error = rein_forge::open_pr_idempotent(
            &client,
            &repo(ForgeKind::GitHub, &server.uri()),
            &new_pr(),
            pushed,
            std::time::Duration::from_secs(10),
        )
        .await
        .expect_err("not provably the same commit");
        assert!(matches!(error, ForgeError::Conflict(_)), "{error:?}");
    }
}

/// A POST that times out after the forge created the PR still leaves part
/// of the budget to find it, in the same call.
#[tokio::test]
async fn a_timed_out_open_finds_the_pr_it_created_in_the_same_call() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(github_pr())
                .set_delay(std::time::Duration::from_millis(3_500)),
        )
        .mount(&server)
        .await;
    let mut pr = github_pr();
    pr["head"]["ref"] = json!("feature");
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .and(query_param("head", "acme:feature"))
        .respond_with(json_body(json!([pr.clone()])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(json_body(pr))
        .mount(&server)
        .await;
    let client = GitHubClient::new(&server.uri(), &token(), 120).expect("client");
    let started = std::time::Instant::now();
    let pr = rein_forge::open_pr_idempotent(
        &client,
        &repo(ForgeKind::GitHub, &server.uri()),
        &new_pr(),
        Some("abc123"),
        std::time::Duration::from_secs(4),
    )
    .await
    .expect("found after the timeout");
    assert_eq!(pr.summary.number, 7);
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
}

// ---------------------------------------------------------------------------
// An oversized patch is downloaded once per commit pair
// ---------------------------------------------------------------------------

/// Serves `body` with the head commit `head` currently holds.
struct WithHead {
    head: std::sync::Arc<std::sync::Mutex<String>>,
    body: fn(&str) -> Value,
}

impl wiremock::Respond for WithHead {
    fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
        json_body((self.body)(&self.head.lock().unwrap()))
    }
}

/// Page two of an oversized Bitbucket patch goes straight to the diffstat;
/// a new head commit downloads the patch again.
#[tokio::test]
async fn bitbucket_an_oversized_patch_is_not_downloaded_again_for_page_two() {
    let server = MockServer::start().await;
    let api = "/2.0/repositories/acme/widget/pullrequests/7";
    let head = std::sync::Arc::new(std::sync::Mutex::new("aaaa3333".to_owned()));
    Mock::given(method("GET"))
        .and(path(api))
        .respond_with(WithHead {
            head: std::sync::Arc::clone(&head),
            body: bitbucket_pr,
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/diff")))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("x".repeat(rein_forge::MAX_BODY_BYTES + 1)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/diffstat")))
        .respond_with(json_body(json!({
            "values": [{
                "status": "modified", "lines_added": 1, "lines_removed": 1,
                "old": {"path": "a.sql"}, "new": {"path": "a.sql"}
            }],
            "page": 1, "pagelen": 1
        })))
        .mount(&server)
        .await;
    let client = BitbucketClient::new(&server.uri(), &token(), None, 120).expect("client");
    let repo = repo(ForgeKind::Bitbucket, &server.uri());
    client.get_diff(&repo, 7, 1, 1).await.expect("page one");
    client.get_diff(&repo, 7, 2, 1).await.expect("page two");
    assert_eq!(count(&server, &format!("{api}/diff")).await, 1);
    assert_eq!(count(&server, &format!("{api}/diffstat")).await, 2);
    *head.lock().unwrap() = "aaaa4444".into();
    client.get_diff(&repo, 7, 1, 1).await.expect("after a push");
    assert_eq!(
        count(&server, &format!("{api}/diff")).await,
        2,
        "a new head reads the patch again"
    );
}

fn gitea_pr_with(head: &str) -> Value {
    json!({
        "number": 5, "title": "Fix", "state": "open", "user": {"login": "alice"},
        "head": {"ref": "alice/fix", "sha": head},
        "base": {"ref": "main", "sha": "def456"},
        "updated_at": "2024-05-01T12:00:00Z",
        "html_url": "https://gitea.example.test/acme/widget/pulls/5",
    })
}

#[tokio::test]
async fn gitea_an_oversized_patch_is_not_downloaded_again_for_page_two() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/pulls/5";
    let head = std::sync::Arc::new(std::sync::Mutex::new("abc777".to_owned()));
    Mock::given(method("GET"))
        .and(path(api))
        .respond_with(WithHead {
            head: std::sync::Arc::clone(&head),
            body: gitea_pr_with,
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}.diff")))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("x".repeat(rein_forge::MAX_BODY_BYTES + 1)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{api}/files")))
        .respond_with(
            json_body(
                json!([{"filename": "a.sql", "status": "changed", "additions": 1, "deletions": 1}]),
            )
            .insert_header("x-total-count", "3"),
        )
        .mount(&server)
        .await;
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let repo = repo(ForgeKind::Gitea, &server.uri());
    client.get_diff(&repo, 5, 1, 1).await.expect("page one");
    client.get_diff(&repo, 5, 2, 1).await.expect("page two");
    assert_eq!(count(&server, &format!("{api}.diff")).await, 1);
    assert_eq!(count(&server, &format!("{api}/files")).await, 2);
    *head.lock().unwrap() = "abc888".into();
    client.get_diff(&repo, 5, 1, 1).await.expect("after a push");
    assert_eq!(count(&server, &format!("{api}.diff")).await, 2);
}

/// A server capped at 20 rows a page with 205 commits: the ten pages read
/// hold 200, and the list says it was cut.
#[tokio::test]
async fn gitea_a_capped_page_size_still_reports_a_cut_commit_list() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/pulls/5/commits";
    for page in 1..=11usize {
        let start = (page - 1) * 20;
        let rows = (start..(start + 20).min(205)).map(gitea_commit).collect();
        Mock::given(method("GET"))
            .and(path(api))
            .and(query_param("page", page.to_string().as_str()))
            .respond_with(json_body(Value::Array(rows)).insert_header("x-total-count", "205"))
            .mount(&server)
            .await;
    }
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let commits = client
        .list_commits(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .expect("commits");
    assert_eq!(commits.commits.len(), 200);
    assert!(commits.truncated, "200 of 205 is not the whole list");
    assert_eq!(count(&server, api).await, 10);

    // Exactly what ten capped pages hold is the whole list.
    let server = MockServer::start().await;
    for page in 1..=10usize {
        let start = (page - 1) * 20;
        Mock::given(method("GET"))
            .and(path(api))
            .and(query_param("page", page.to_string().as_str()))
            .respond_with(
                json_body(Value::Array(
                    (start..start + 20).map(gitea_commit).collect(),
                ))
                .insert_header("x-total-count", "200"),
            )
            .mount(&server)
            .await;
    }
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let commits = client
        .list_commits(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .expect("commits");
    assert_eq!(commits.commits.len(), 200);
    assert!(!commits.truncated);
}

#[tokio::test]
async fn gitea_a_capped_page_size_still_reports_more_comments() {
    let server = MockServer::start().await;
    let api = "/api/v1/repos/acme/widget/issues/5/comments";
    for page in 1..=6usize {
        let start = (page - 1) * 20;
        let rows = (start..(start + 20).min(105))
            .map(|id| {
                json!({
                    "id": id, "body": "note", "user": {"login": "alice"},
                    "created_at": "2024-05-01T10:00:00Z", "updated_at": "2024-05-01T10:00:00Z",
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(api))
            .and(query_param("page", page.to_string().as_str()))
            .respond_with(json_body(Value::Array(rows)).insert_header("x-total-count", "105"))
            .mount(&server)
            .await;
    }
    let client = GiteaClient::new(ForgeKind::Gitea, &server.uri(), &token(), 120).expect("client");
    let page = client
        .list_comments(&repo(ForgeKind::Gitea, &server.uri()), 5)
        .await
        .expect("comments");
    assert_eq!(page.comments.len(), 100);
    assert!(page.has_more, "100 of 105 is not the whole list");
}
