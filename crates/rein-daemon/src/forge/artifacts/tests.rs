use base64::Engine as _;
use chrono::Utc;
use rein_protocol::{ForgeAccount, ForgeCredentialSource, ForgeKind, ProtoErrorCode};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::archive::tests::zip;
use super::*;

const HEAD: &str = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const BASE: &str = "/api/v3/repos/acme/widget";

/// A service with one account on a fake GitHub whose PR #42 has artifact
/// 9001. The archive may be downloaded `downloads` times.
async fn service(
    archive: Vec<u8>,
    downloads: u64,
) -> (
    tempfile::TempDir,
    Arc<ForgeService>,
    MockServer,
    ForgeRepoRef,
) {
    let data = tempfile::tempdir().expect("data dir");
    let service = ForgeService::open(data.path()).expect("forge service");
    service.shutdown();
    let server = MockServer::start().await;
    for (route, body) in [
        (
            format!("{BASE}/pulls/42"),
            json!({"number": 42, "head": {"ref": "fix", "sha": HEAD}}),
        ),
        (
            format!("{BASE}/actions/artifacts/9001"),
            json!({"id": 9001, "expired": false, "workflow_run": {"head_sha": HEAD}}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("{BASE}/actions/artifacts/9001/zip")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
        .expect(downloads)
        .mount(&server)
        .await;
    // Handed in as a ready client, so no test token reaches the keychain.
    let client = rein_forge::GitHubClient::new(&server.uri(), "tok-test", 600).expect("client");
    service
        .clients
        .write()
        .unwrap()
        .insert("acct".into(), Arc::new(client));
    service
        .insert_account(ForgeAccount {
            account_id: "acct".into(),
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            username: Some("alice".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        })
        .expect("insert account");
    let repo = ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    };
    (data, service, server, repo)
}

fn artifact(repo: &ForgeRepoRef) -> ArtifactRef<'_> {
    ArtifactRef {
        account_id: Some("acct"),
        repo,
        number: 42,
        revision: HEAD,
        artifact_id: "9001",
    }
}

#[tokio::test]
async fn an_archive_is_downloaded_once_and_read_in_parts() {
    let page: Vec<u8> = (0..CHUNK_BYTES + 10).map(|at| (at % 251) as u8).collect();
    let (_data, service, _server, repo) = service(zip(&[("index.html", &page)]), 1).await;

    // Two at once share the download.
    let (first, second) = tokio::join!(
        service.artifact_contents(artifact(&repo)),
        service.artifact_contents(artifact(&repo)),
    );
    assert_eq!(first.expect("contents"), second.expect("contents"));

    let mut read = Vec::new();
    let mut next = Some(0);
    while let Some(offset) = next {
        let part = service
            .read_artifact(artifact(&repo), "index.html", offset)
            .await
            .expect("part");
        assert_eq!(part.size_bytes, page.len() as u64);
        assert!(part.data_base64.len() < 400 * 1024, "one part fits a frame");
        read.extend(
            base64::engine::general_purpose::STANDARD
                .decode(part.data_base64)
                .expect("base64"),
        );
        next = part.next_offset;
    }
    assert_eq!(read, page);
    let past = service
        .read_artifact(artifact(&repo), "index.html", page.len() as u64 + 1)
        .await
        .expect_err("past the end");
    assert_eq!(past.into_proto().code, ProtoErrorCode::InvalidRequest);
}

#[tokio::test]
async fn a_removed_account_no_longer_reads_an_open_archive() {
    let (_data, service, _server, repo) = service(zip(&[("index.html", b"<p>")]), 1).await;
    service
        .artifact_contents(artifact(&repo))
        .await
        .expect("contents");
    service.accounts.write().unwrap().clear();
    let refused = service
        .read_artifact(artifact(&repo), "index.html", 0)
        .await
        .expect_err("no account");
    assert_eq!(refused.into_proto().code, ProtoErrorCode::NotFound);
}

#[tokio::test(start_paused = true)]
async fn the_cache_keeps_the_archives_read_last_and_drops_idle_ones() {
    let cache = ArtifactCache::default();
    let key = |id: &str| ArchiveKey {
        account: "acct".into(),
        repo: ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "acme".into(),
            repo: "widget".into(),
        },
        number: 42,
        revision: HEAD.into(),
        artifact_id: id.into(),
    };
    let first = cache.slot(&key("1"));
    tokio::time::advance(Duration::from_secs(1)).await;
    let second = cache.slot(&key("2"));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(Arc::ptr_eq(&first, &cache.slot(&key("1"))));
    tokio::time::advance(Duration::from_secs(1)).await;
    cache.slot(&key("3"));
    assert_eq!(lock(&cache.slots).len(), MAX_ARCHIVES);
    assert!(Arc::ptr_eq(&first, &cache.slot(&key("1"))), "read last");
    assert!(!Arc::ptr_eq(&second, &cache.slot(&key("2"))), "made room");
    // Each live expiry task owns one weak reference, even across evictions.
    assert_eq!(Arc::weak_count(&cache.slots), 1);
    tokio::time::advance(ARCHIVE_TTL).await;
    // Let the expiry task finish before another lookup can prune the cache.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(lock(&cache.slots).is_empty());
    assert_eq!(Arc::weak_count(&cache.slots), 0);
    assert!(
        !Arc::ptr_eq(&first, &cache.slot(&key("1"))),
        "idle too long"
    );
    assert_eq!(Arc::weak_count(&cache.slots), 1, "expiry restarted");
}
