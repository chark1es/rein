//! CI artifacts against a fake GitHub and GitLab.
//!
//! The guards are the point: an artifact of another commit is not downloaded,
//! and the account's token never reaches the file storage a forge redirects
//! to.

use rein_forge::{Forge, ForgeError, GitHubClient, GitLabClient};
use rein_protocol::{ForgeKind, ForgeRepoRef};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const EARLIER: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "0000000000000000000000000000000000000000";
const GITHUB: &str = "/api/v3/repos/acme/widget";
const TOKEN: &str = "tok-test";

fn repo(forge: ForgeKind, base_url: &str) -> ForgeRepoRef {
    ForgeRepoRef {
        forge,
        base_url: base_url.to_owned(),
        owner: "acme".into(),
        repo: "widget".into(),
    }
}

async fn get(server: &MockServer, route: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// A GitHub whose pull request #42 has two commits and whose head has two
/// runs.
async fn github() -> (MockServer, GitHubClient, ForgeRepoRef) {
    let server = MockServer::start().await;
    get(
        &server,
        &format!("{GITHUB}/pulls/42"),
        json!({"number": 42, "head": {"ref": "fix", "sha": HEAD}}),
    )
    .await;
    let commit = |sha: &str| {
        json!({"sha": sha, "commit": {
            "message": "Work", "author": {"name": "Alice", "date": "2026-11-12T09:00:00Z"}
        }})
    };
    get(
        &server,
        &format!("{GITHUB}/pulls/42/commits"),
        json!([commit(EARLIER), commit(HEAD)]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{GITHUB}/actions/runs")))
        .and(query_param("head_sha", HEAD))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "workflow_runs": [
                {"id": 502, "name": "E2E", "html_url": "https://github.com/acme/widget/actions/runs/502"},
                {"id": 501, "name": "Unit"}
            ]
        })))
        .mount(&server)
        .await;
    get(
        &server,
        &format!("{GITHUB}/actions/runs/502/artifacts"),
        json!({"total_count": 1, "artifacts": [{
            "id": 9001, "name": "playwright-report", "size_in_bytes": 2048, "expired": false,
            "created_at": "2026-11-12T10:00:00Z", "expires_at": "2026-12-12T10:00:00Z"
        }]}),
    )
    .await;
    get(
        &server,
        &format!("{GITHUB}/actions/runs/501/artifacts"),
        json!({"total_count": 1, "artifacts": [
            {"id": 9000, "name": "coverage", "size_in_bytes": 10, "expired": true}
        ]}),
    )
    .await;
    let client = GitHubClient::new(&server.uri(), TOKEN, 600).expect("client");
    let repo = repo(ForgeKind::GitHub, &server.uri());
    (server, client, repo)
}

/// Artifact 9001, made from `sha`.
async fn mount_artifact(server: &MockServer, sha: &str, size: u64) {
    get(
        server,
        &format!("{GITHUB}/actions/artifacts/9001"),
        json!({
            "id": 9001, "size_in_bytes": size, "expired": false, "workflow_run": {"head_sha": sha}
        }),
    )
    .await;
}

async fn mount_redirect(server: &MockServer, route: &str, location: &str) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location))
        .mount(server)
        .await;
}

#[tokio::test]
async fn github_lists_the_artifacts_of_every_run_of_the_commit() {
    let (_server, client, repo) = github().await;
    let listed = client.list_artifacts(&repo, 42, None).await.expect("list");
    assert_eq!(listed.revision, HEAD);
    assert!(!listed.truncated);
    let names: Vec<_> = listed
        .artifacts
        .iter()
        .map(|artifact| (artifact.name.as_str(), artifact.source.as_deref()))
        .collect();
    assert_eq!(
        names,
        [
            ("playwright-report", Some("E2E")),
            ("coverage", Some("Unit"))
        ]
    );
    assert_eq!(listed.artifacts[0].artifact_id, "9001");
    assert!(listed.artifacts[0].expires_at.is_some());
    assert!(listed.artifacts[1].expired);
}

#[tokio::test]
async fn only_a_commit_of_the_pull_request_has_artifacts_to_list() {
    let (server, client, repo) = github().await;
    Mock::given(method("GET"))
        .and(path(format!("{GITHUB}/actions/runs")))
        .and(query_param("head_sha", EARLIER))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"total_count": 0, "workflow_runs": []})),
        )
        .mount(&server)
        .await;
    let earlier = client
        .list_artifacts(&repo, 42, Some(EARLIER))
        .await
        .expect("an earlier commit");
    assert_eq!(earlier.revision, EARLIER);
    assert!(earlier.artifacts.is_empty());
    assert!(matches!(
        client.list_artifacts(&repo, 42, Some(OTHER)).await,
        Err(ForgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn the_token_stays_with_the_forge_when_storage_is_elsewhere() {
    let (server, client, repo) = github().await;
    let storage = MockServer::start().await;
    mount_artifact(&server, HEAD, 3).await;
    mount_redirect(
        &server,
        &format!("{GITHUB}/actions/artifacts/9001/zip"),
        &format!("{}/first?sig=secret", storage.uri()),
    )
    .await;
    // The storage sends the client back to the forge's own host, which must
    // not bring the token back.
    mount_redirect(&storage, "/first", &format!("{}/blob", server.uri())).await;
    Mock::given(method("GET"))
        .and(path("/blob"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0x50, 0xff, 0x00]))
        .mount(&server)
        .await;

    let bytes = client
        .download_artifact(&repo, 42, HEAD, "9001")
        .await
        .expect("download");
    assert_eq!(bytes, [0x50, 0xff, 0x00], "bytes are not read as text");
    for request in storage.received_requests().await.expect("requests") {
        assert!(!request.headers.contains_key("authorization"));
    }
    for request in server.received_requests().await.expect("requests") {
        assert_eq!(
            request.headers.contains_key("authorization"),
            request.url.path() != "/blob",
            "{}",
            request.url.path()
        );
    }
}

#[tokio::test]
async fn a_refused_storage_link_is_not_shown() {
    let (server, client, repo) = github().await;
    let storage = MockServer::start().await;
    mount_artifact(&server, HEAD, 3).await;
    mount_redirect(
        &server,
        &format!("{GITHUB}/actions/artifacts/9001/zip"),
        &format!("{}/gone?sig=secret", storage.uri()),
    )
    .await;
    let error = client
        .download_artifact(&repo, 42, HEAD, "9001")
        .await
        .expect_err("storage has no such file");
    assert!(matches!(error, ForgeError::Http { status: 404, .. }));
    assert!(!error.to_string().contains("secret"));
}

#[tokio::test]
async fn another_commits_artifact_and_an_oversized_one_are_not_downloaded() {
    for (sha, size) in [(OTHER, 3), (HEAD, 65 * 1024 * 1024)] {
        let (server, client, repo) = github().await;
        mount_artifact(&server, sha, size).await;
        let error = client
            .download_artifact(&repo, 42, HEAD, "9001")
            .await
            .expect_err("refused");
        match size {
            3 => assert!(matches!(error, ForgeError::NotFound(_))),
            _ => assert!(matches!(error, ForgeError::TooLarge(_))),
        }
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .iter()
                .all(|request| !request.url.path().ends_with("/zip"))
        );
        assert!(matches!(
            client.download_artifact(&repo, 42, HEAD, "../9001").await,
            Err(ForgeError::InvalidRequest(_))
        ));
    }
}

#[tokio::test]
async fn gitlab_lists_and_downloads_only_the_merge_requests_own_jobs() {
    // The client asks for `acme%2Fwidget`; the fake server matches it undecoded.
    let project = "/api/v4/projects/acme%2Fwidget";
    let server = MockServer::start().await;
    get(
        &server,
        &format!("{project}/merge_requests/7"),
        json!({"iid": 7, "sha": HEAD}),
    )
    .await;
    get(
        &server,
        &format!("{project}/merge_requests/7/pipelines"),
        json!([
            {"id": 78, "sha": HEAD, "project_id": 5, "ref": "fix"},
            {"id": 77, "sha": EARLIER, "project_id": 5, "ref": "fix"}
        ]),
    )
    .await;
    // The pipeline ran in the fork's project.
    get(
        &server,
        "/api/v4/projects/5/pipelines/78/jobs",
        json!([
            {"id": 301, "name": "pages", "web_url": "https://gitlab.com/f/w/-/jobs/301",
             "artifacts_file": {"filename": "artifacts.zip", "size": 1000},
             "artifacts_expire_at": "2026-12-12T10:00:00Z"},
            {"id": 302, "name": "lint"}
        ]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/5/jobs/301/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1, 2, 3]))
        .mount(&server)
        .await;

    let client = GitLabClient::new(&server.uri(), TOKEN, 600).expect("client");
    let repo = repo(ForgeKind::GitLab, &server.uri());
    let listed = client.list_artifacts(&repo, 7, None).await.expect("list");
    assert_eq!(
        listed.artifacts.len(),
        1,
        "a job without files is no artifact"
    );
    let artifact = &listed.artifacts[0];
    assert_eq!(artifact.name, "pages");
    assert_eq!(artifact.source.as_deref(), Some("#78"));
    assert_eq!(artifact.size_bytes, Some(1000));

    let bytes = client
        .download_artifact(&repo, 7, HEAD, &artifact.artifact_id)
        .await
        .expect("download");
    assert_eq!(bytes, [1, 2, 3]);
    assert!(matches!(
        client.download_artifact(&repo, 7, HEAD, "999").await,
        Err(ForgeError::NotFound(_))
    ));
}
