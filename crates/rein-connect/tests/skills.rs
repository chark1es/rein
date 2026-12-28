//! Postgres-backed skill sync tests.
//!
//! Two independent daemon registries share one real rein-connect account. The
//! test drives the same push/pull code the daemon uses, through the real axum
//! router and real Postgres schema, and proves that a version created on one
//! "machine" reaches the other and that concurrent edits surface a conflict.
//!
//! Ignored by default. Run it with `./scripts/test-connect.sh`, which starts
//! Postgres and sets `REIN_TEST_DATABASE_URL` (ADR-029).

use std::path::Path;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::Utc;
use ed25519_dalek::{Signer as _, SigningKey};
use http_body_util::BodyExt;
use rein_protocol::skills::{
    SkillManifest, SkillSyncPull, SkillSyncPullResponse, SkillSyncPush, SkillSyncPushResponse,
    SkillVersionVector,
};
use rein_protocol::{ConnectDeviceKind, LibrarySyncKind, RelayServerEvent};
use rein_skills::model::SKILL_FILE;
use rein_skills::store::Registry;
use rein_skills::{SkillBundle, SkillSyncApi};
use tower::ServiceExt as _;
use uuid::Uuid;

use rein_connect::api::{AppState, build_state, router};
use rein_connect::config::Config;
use rein_connect::crypto::{b64, random_b64, random_bytes};
use rein_connect::dpop::canonical_proof;

fn database_url() -> String {
    rein_protocol::legacy::env_var("REIN_TEST_DATABASE_URL").expect(
        "REIN_TEST_DATABASE_URL must be set; run ./scripts/test-connect.sh instead of cargo test directly",
    )
}

async fn test_state() -> AppState {
    let mut config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: database_url(),
        kek: random_b64(32),
        signing_key: Some(random_b64(32)),
        allow_insecure: true,
        ..Config::default()
    };
    config.rate_limits.per_ip_per_minute = 10_000;
    config.rate_limits.auth_per_minute = 10_000;
    build_state(config).await.expect("build relay state")
}

struct Actor {
    user_id: Uuid,
    device_id: Uuid,
    machine_id: Option<Uuid>,
    seed: [u8; 32],
    access: String,
}

impl Actor {
    fn headers(&self, method: Method, path: &str) -> Vec<(String, String)> {
        let timestamp = Utc::now().timestamp();
        let nonce = random_b64(16);
        let signature = SigningKey::from_bytes(&self.seed)
            .sign(canonical_proof(method.as_str(), path, timestamp, &nonce).as_bytes())
            .to_bytes();
        vec![
            (
                "authorization".to_string(),
                format!("Bearer {}", self.access),
            ),
            ("x-rein-proof".to_string(), b64(&signature)),
            ("x-rein-timestamp".to_string(), timestamp.to_string()),
            ("x-rein-nonce".to_string(), nonce),
        ]
    }
}

async fn actor(state: &AppState, subject: &str) -> Actor {
    actor_as(state, subject, ConnectDeviceKind::Daemon, "skill-host").await
}

async fn actor_as(
    state: &AppState,
    subject: &str,
    kind: ConnectDeviceKind,
    machine_name: &str,
) -> Actor {
    let seed_bytes = random_bytes(32);
    let seed: [u8; 32] = seed_bytes.as_slice().try_into().unwrap();
    let signing = SigningKey::from_bytes(&seed);
    let proof = signing.verifying_key().as_bytes().to_vec();
    let noise = random_bytes(32);
    let (user, device) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Skill Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind,
                name: format!("skill {}", kind.as_str()),
                proof_public_key: proof,
                noise_static_public_key: Some(noise),
                platform: Some("linux".to_string()),
                machine_name: (kind == ConnectDeviceKind::Daemon).then(|| machine_name.to_string()),
            },
        )
        .await
        .expect("complete login");
    let issued = state
        .store
        .issue_session(
            &state.keystore,
            &state.config,
            user.id,
            device.id,
            None,
            None,
        )
        .await
        .expect("issue session");
    Actor {
        user_id: user.id,
        device_id: device.id,
        machine_id: device.machine_id,
        seed,
        access: issued.tokens.access_token,
    }
}

fn request(
    method: Method,
    path: &str,
    actor: &Actor,
    body: Option<serde_json::Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    for (name, value) in actor.headers(method, path) {
        builder = builder.header(name, value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    builder.body(body).unwrap()
}

async fn send(state: &AppState, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router(state.clone())
        .oneshot(request)
        .await
        .expect("oneshot");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&bytes).to_string())
        })
    };
    (status, value)
}

/// A daemon-side sync API backed by the real connect router.
struct TestApi {
    state: AppState,
    actor: Actor,
}

impl TestApi {
    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> T {
        let value = serde_json::to_value(body).expect("serialise request");
        let (status, body) = send(
            &self.state,
            request(Method::POST, path, &self.actor, Some(value)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "unexpected connect body: {body}");
        serde_json::from_value(body).expect("decode connect response")
    }
}

#[async_trait::async_trait]
impl SkillSyncApi for TestApi {
    async fn push(
        &self,
        _session: &str,
        request: SkillSyncPush,
        revision: Option<i64>,
    ) -> Result<SkillSyncPushResponse, rein_skills::SkillError> {
        let (status, body) = send(&self.state, gated_push(&self.actor, &request, revision)).await;
        if status == StatusCode::FORBIDDEN && body["code"] == rein_protocol::LIBRARY_SYNC_OFF {
            return Err(rein_skills::SkillError::SyncOff);
        }
        assert_eq!(status, StatusCode::OK, "unexpected connect body: {body}");
        Ok(serde_json::from_value(body).expect("decode connect response"))
    }

    async fn library_sync(
        &self,
        _session: &str,
    ) -> Result<rein_skills::LibrarySwitch, rein_skills::SkillError> {
        let (status, body) = send(
            &self.state,
            request(Method::GET, "/v1/me/library-sync", &self.actor, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "unexpected connect body: {body}");
        Ok(rein_skills::LibrarySwitch {
            on: body["library_sync"].as_bool().expect("library_sync"),
            revision: body["revision"].as_i64(),
        })
    }

    async fn pull(
        &self,
        _session: &str,
        request: SkillSyncPull,
    ) -> Result<SkillSyncPullResponse, rein_skills::SkillError> {
        Ok(self.post("/v1/skills/sync/pull", &request).await)
    }
}

fn make_skill(dir: &Path, name: &str, note: &str) -> SkillBundle {
    let root = dir.join(format!("{name}-{note}"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(SKILL_FILE),
        format!("---\nname: {name}\ndescription: Demo {note}\n---\n\n{note}\n"),
    )
    .unwrap();
    std::fs::write(root.join("reference.md"), note).unwrap();
    rein_skills::read_bundle(&root).unwrap()
}

async fn registry() -> (tempfile::TempDir, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::open(dir.path()).await.unwrap();
    (dir, registry)
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_registries_sync_a_skill_and_surface_a_concurrent_edit() {
    let state = test_state().await;
    let subject = format!("skills-{}", Uuid::now_v7());
    let api_a = TestApi {
        state: state.clone(),
        actor: actor(&state, &subject).await,
    };
    let api_b = TestApi {
        state: state.clone(),
        actor: actor(&state, &subject).await,
    };

    let (_dir_a, registry_a) = registry().await;
    let (_dir_b, registry_b) = registry().await;
    let machine_a = registry_a.machine_id().await.unwrap();
    let machine_b = registry_b.machine_id().await.unwrap();

    let source = tempfile::tempdir().unwrap();
    let one = make_skill(source.path(), "demo", "one");
    let record = registry_a
        .insert(
            &one,
            &rein_protocol::SkillSource::LocalFolder {
                path: "/skills/demo".into(),
            },
            Utc::now(),
        )
        .await
        .unwrap();

    // Machine A publishes its version.
    let first = rein_skills::sync::sync_now(&registry_a, &api_a, &machine_a, None, true)
        .await
        .unwrap();
    assert_eq!(first.status.pushed, 1);
    let cursor_a = first.status.etag.clone();

    // Machine B starts empty, pulls A's version and stores the same hash.
    let second = rein_skills::sync::sync_now(&registry_b, &api_b, &machine_b, None, true)
        .await
        .unwrap();
    assert_eq!(second.status.pulled, 1);
    let remote = registry_b.get(&record.id).await.unwrap();
    assert_eq!(remote.version, one.version());

    // B edits the skill; its revision makes the outgoing vector concurrent
    // with A's, so last-writer-wins keeps B's newer timestamp.
    let two = make_skill(source.path(), "demo", "two");
    registry_b
        .update(
            &record.id,
            record.revision,
            &two,
            &rein_protocol::SkillSource::LocalFolder {
                path: "/skills/demo".into(),
            },
            Utc::now() + chrono::Duration::seconds(1),
        )
        .await
        .unwrap();
    let b_push = rein_skills::sync::sync_now(
        &registry_b,
        &api_b,
        &machine_b,
        second.status.etag.clone(),
        true,
    )
    .await
    .unwrap();
    assert_eq!(b_push.status.pushed, 1);

    // A still has the old version. Its push is stale and is rejected, then the
    // pull applies B's newer version and records the conflict.
    let a_sync = rein_skills::sync::sync_now(&registry_a, &api_a, &machine_a, cursor_a, true)
        .await
        .unwrap();
    assert_eq!(a_sync.status.pulled, 1);
    assert!(a_sync.status.conflicts >= 1);
    assert_eq!(
        registry_a.get(&record.id).await.unwrap().version,
        two.version()
    );

    // A removal is a tombstone, not a missing row: B must see it and drop the
    // skill instead of resurrecting it on the next push.
    registry_a
        .remove(&record.id, Utc::now() + chrono::Duration::seconds(2))
        .await
        .unwrap();
    let a_delete = rein_skills::sync::sync_now(
        &registry_a,
        &api_a,
        &machine_a,
        a_sync.status.etag.clone(),
        true,
    )
    .await
    .unwrap();
    assert_eq!(a_delete.status.pushed, 1);

    let b_delete = rein_skills::sync::sync_now(
        &registry_b,
        &api_b,
        &machine_b,
        b_push.status.etag.clone(),
        true,
    )
    .await
    .unwrap();
    assert!(b_delete.status.pulled >= 1);
    assert!(registry_b.get(&record.id).await.is_err());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_bundle_that_does_not_match_its_version_is_rejected() {
    let state = test_state().await;
    let api = TestApi {
        state: state.clone(),
        actor: actor(&state, &format!("skills-bad-{}", Uuid::now_v7())).await,
    };
    let source = tempfile::tempdir().unwrap();
    let bundle = make_skill(source.path(), "demo", "one");
    let mut vector = SkillVersionVector::default();
    vector.clocks.insert("machine-a".into(), 1);
    let request = SkillSyncPush {
        entries: vec![rein_protocol::SkillSyncEntry {
            skill_id: "sk_bad".into(),
            name: "demo".into(),
            description: "Demo".into(),
            version: "0".repeat(64),
            manifest: SkillManifest {
                name: "demo".into(),
                description: "Demo".into(),
                total_bytes: bundle.manifest.total_bytes,
                files: bundle.manifest.files.clone(),
            },
            files: bundle.wire_files(),
            vector,
            updated_at: Utc::now(),
            deleted: false,
            expected_etag: None,
            enabled: None,
        }],
    };
    let value = serde_json::to_value(&request).unwrap();
    let (status, body) = send(
        &state,
        request_with(Method::POST, "/v1/skills/sync/push", &api.actor, value),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "skill_version_mismatch");
}

/// A daemon's push carrying the switch revision it read as on.
fn gated_push(actor: &Actor, push: &SkillSyncPush, revision: Option<i64>) -> Request<Body> {
    let mut request = request(
        Method::POST,
        "/v1/skills/sync/push",
        actor,
        Some(serde_json::to_value(push).unwrap()),
    );
    if let Some(revision) = revision {
        request.headers_mut().insert(
            rein_protocol::LIBRARY_SYNC_REVISION_HEADER,
            revision.to_string().parse().unwrap(),
        );
    }
    request
}

/// An on/off choice of these harnesses, to the microsecond like Postgres.
fn choice(harnesses: &[(&str, bool)], at: chrono::DateTime<Utc>) -> rein_protocol::SkillEnablement {
    let updated_at = chrono::SubsecRound::trunc_subsecs(at, 6);
    rein_protocol::SkillEnablement {
        harnesses: harnesses
            .iter()
            .map(|(slug, on)| {
                (
                    (*slug).to_owned(),
                    rein_protocol::SkillHarnessChoice {
                        on: *on,
                        updated_at,
                    },
                )
            })
            .collect(),
    }
}

fn request_with(
    method: Method,
    path: &str,
    actor: &Actor,
    body: serde_json::Value,
) -> Request<Body> {
    request(method, path, actor, Some(body))
}

/// A push that lands after a pull read its rows must not be skipped by the
/// cursor that pull returned. The old code read the cursor with a second
/// `MAX(server_updated_at)` query, so a push between the two reads advanced the
/// cursor past a row the pull never returned.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_pull_cursor_never_skips_a_push_that_lands_after_the_read() {
    let state = test_state().await;
    let subject = format!("skills-cursor-{}", Uuid::now_v7());
    let api_a = TestApi {
        state: state.clone(),
        actor: actor(&state, &subject).await,
    };
    let api_b = TestApi {
        state: state.clone(),
        actor: actor(&state, &subject).await,
    };
    let (_dir_a, registry_a) = registry().await;
    let (_dir_b, registry_b) = registry().await;
    let machine_a = registry_a.machine_id().await.unwrap();
    let machine_b = registry_b.machine_id().await.unwrap();
    let source = tempfile::tempdir().unwrap();
    let source_of = |name: &str| rein_protocol::SkillSource::LocalFolder {
        path: format!("/skills/{name}"),
    };

    let one = make_skill(source.path(), "first", "one");
    registry_a
        .insert(&one, &source_of("first"), Utc::now())
        .await
        .unwrap();
    rein_skills::sync::sync_now(&registry_a, &api_a, &machine_a, None, true)
        .await
        .unwrap();

    // Pull 1 reads the first entry, then a second skill is pushed.
    let user = api_a.actor.user_id;
    let (rows, cursor) = state.store.skill_pull(user, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    let newest = rows.iter().map(|row| row.sync_seq).max();
    assert_eq!(
        cursor, newest,
        "the cursor is derived from the returned rows"
    );

    let two = make_skill(source.path(), "second", "two");
    registry_b
        .insert(&two, &source_of("second"), Utc::now())
        .await
        .unwrap();
    rein_skills::sync::sync_now(&registry_b, &api_b, &machine_b, None, true)
        .await
        .unwrap();

    // The table-wide maximum is now ahead of pull 1's cursor: the old
    // `skill_cursor` answer would have skipped the second skill.
    let newest = state.store.skill_cursor(user).await.unwrap().unwrap();
    assert!(newest > cursor.unwrap());
    let (later, _) = state.store.skill_pull(user, cursor).await.unwrap();
    assert_eq!(later.len(), 1, "the later push is still visible");
    assert_eq!(later[0].name, "second");

    // An empty pull keeps the caller's cursor instead of inventing one.
    let (none, same) = state
        .store
        .skill_pull(user, state.store.skill_cursor(user).await.unwrap())
        .await
        .unwrap();
    assert!(none.is_empty());
    assert_eq!(same, state.store.skill_cursor(user).await.unwrap());
}

/// Two concurrent transactions must receive commit-ordered sequences.
///
/// `now()` is the transaction start time, not the commit time, so the older
/// `server_updated_at` cursor could order a slow push before a fast one that
/// committed first. Here the first transaction holds its clock row lock while
/// the second tries to push: the second must block, and only after the first
/// commits may it take the next sequence.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn concurrent_pushes_are_sequenced_in_commit_order() {
    use rein_connect::crypto::SealedSecret;
    use rein_connect::store::{NewSkillEntry, Store};
    use std::time::Duration;

    let state = test_state().await;
    let subject = format!("skills-seq-{}", Uuid::now_v7());
    let api = TestApi {
        state: state.clone(),
        actor: actor(&state, &subject).await,
    };
    let user = api.actor.user_id;

    let entry = |skill_id: &'static str, name: &'static str| NewSkillEntry {
        skill_id,
        name,
        description: "demo",
        version: "0000000000000000000000000000000000000000000000000000000000000000",
        vector_json: "{}",
        etag: "0000000000000000000000000000000000000000000000000000000000000000",
        deleted: false,
        sealed: SealedSecret {
            dek_nonce: vec![0; 24],
            wrapped_dek: vec![0; 48],
            nonce: vec![0; 24],
            ciphertext: vec![0; 16],
        },
        updated_at: Utc::now(),
    };

    let mut first = state.store.pool().begin().await.unwrap();
    Store::upsert_skill_entry_in(&mut first, user, None, &entry("first", "first"))
        .await
        .unwrap();

    // The second push races the first. It cannot take a sequence until the
    // first transaction commits and releases the clock row lock.
    let store = state.store.clone();
    let mut second = store.pool().begin().await.unwrap();
    let mut blocked = tokio::spawn(async move {
        Store::upsert_skill_entry_in(&mut second, user, None, &entry("second", "second"))
            .await
            .unwrap();
        second.commit().await.unwrap();
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut blocked)
            .await
            .is_err(),
        "the second push must wait for the first transaction to commit"
    );

    first.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), blocked)
        .await
        .expect("the second push unblocks once the first commits")
        .expect("the second push task panics");

    let (rows, cursor) = store.skill_pull(user, None).await.unwrap();
    let ids: Vec<&str> = rows.iter().map(|row| row.skill_id.as_str()).collect();
    assert_eq!(
        ids,
        ["first", "second"],
        "rows are returned in commit order"
    );
    assert_eq!(rows[1].sync_seq, rows[0].sync_seq + 1);
    assert_eq!(cursor, Some(rows[1].sync_seq));

    let (after_first, _) = store
        .skill_pull(user, Some(rows[0].sync_seq))
        .await
        .unwrap();
    assert_eq!(after_first.len(), 1);
    assert_eq!(after_first[0].skill_id, "second");
}

/// Registers `actor`'s socket on the relay, as a connected daemon or app.
async fn connect_socket(
    state: &AppState,
    actor: &Actor,
    kind: &str,
) -> rein_connect::relay::outbox::Outbox {
    let (tx, rx) = rein_connect::relay::outbox(1 << 20, 64);
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: actor.device_id,
            connection_id: Uuid::now_v7(),
            announces_hello: false,
            user_id: actor.user_id,
            machine_id: actor.machine_id,
            kind: kind.to_string(),
            tx,
            connected_at: Utc::now(),
        })
        .await;
    rx
}

/// The next sync notice on a socket, waiting briefly for the relay's task.
async fn notice(rx: &mut rein_connect::relay::outbox::Outbox) -> Option<RelayServerEvent> {
    tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .ok()
        .flatten()
}

/// Nothing arrives on a socket for a short while.
async fn quiet(rx: &mut rein_connect::relay::outbox::Outbox) -> bool {
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    rx.try_recv().is_err()
}

// ADR-135: a push is announced at once to the same account's other daemons,
// never to the pusher, an app, another account, or a machine switched off;
// the account switch stops sync and is announced to every daemon; the on/off
// choice travels with the entry and an older daemon's push does not wipe it.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_push_is_announced_to_the_other_machines_and_on_off_syncs() {
    let state = test_state().await;
    let subject = format!("skills-notify-{}", Uuid::now_v7());
    let a = TestApi {
        state: state.clone(),
        actor: actor_as(&state, &subject, ConnectDeviceKind::Daemon, "laptop").await,
    };
    let b = TestApi {
        state: state.clone(),
        actor: actor_as(&state, &subject, ConnectDeviceKind::Daemon, "desktop").await,
    };
    let app = actor_as(&state, &subject, ConnectDeviceKind::Desktop, "").await;
    let stranger = actor(&state, &format!("skills-other-{}", Uuid::now_v7())).await;
    let mut a_rx = connect_socket(&state, &a.actor, "daemon").await;
    let mut b_rx = connect_socket(&state, &b.actor, "daemon").await;
    let mut app_rx = connect_socket(&state, &app, "desktop").await;
    let mut stranger_rx = connect_socket(&state, &stranger, "daemon").await;

    let (_dir_a, registry_a) = registry().await;
    let (_dir_b, registry_b) = registry().await;
    let machine_a = registry_a.machine_id().await.unwrap();
    let machine_b = registry_b.machine_id().await.unwrap();
    let source = tempfile::tempdir().unwrap();
    let bundle = make_skill(source.path(), "lint", "one");
    let record = registry_a
        .insert(
            &bundle,
            &rein_protocol::SkillSource::LocalFolder {
                path: "/skills/lint".into(),
            },
            Utc::now(),
        )
        .await
        .unwrap();

    // 1. A pushes: B hears it, nobody else does.
    let pushed = rein_skills::sync::sync_now(&registry_a, &a, &machine_a, None, true)
        .await
        .unwrap();
    match notice(&mut b_rx).await {
        Some(RelayServerEvent::SyncChanged {
            kind,
            seq,
            library_sync,
            revision,
        }) => {
            assert_eq!(kind, LibrarySyncKind::Skills);
            assert_eq!(seq, pushed.status.etag);
            assert_eq!(library_sync, None, "a push is not a switch move");
            assert_eq!(revision, None);
        }
        other => panic!("B was not told: {other:?}"),
    }
    assert!(quiet(&mut a_rx).await, "the pusher is not told");
    assert!(quiet(&mut app_rx).await, "apps are not told");
    assert!(quiet(&mut stranger_rx).await, "another account is not told");

    // 2. A switches the skill off; B pulls the choice with the skill.
    let off = choice(&[("claude-code", false), ("codex", false)], Utc::now());
    registry_a.set_enablement(&record.id, &off).await.unwrap();
    let cursor_a = pushed.status.etag.clone();
    rein_skills::sync::sync_now(&registry_a, &a, &machine_a, cursor_a.clone(), true)
        .await
        .unwrap();
    assert!(matches!(
        notice(&mut b_rx).await,
        Some(RelayServerEvent::SyncChanged { .. })
    ));
    let pulled = rein_skills::sync::sync_now(&registry_b, &b, &machine_b, None, false)
        .await
        .unwrap();
    assert_eq!(pulled.switched, vec![record.id.clone()]);
    assert_eq!(
        registry_b.enablement(&record.id).await.unwrap(),
        Some(off.clone())
    );

    // 3. An older daemon pushes the entry without a choice: it stays.
    let mut vector = SkillVersionVector::default();
    vector.clocks.insert(machine_a.clone(), record.revision);
    let old_daemon = SkillSyncPush {
        entries: vec![rein_protocol::SkillSyncEntry {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            description: record.description.clone(),
            version: record.version.clone(),
            manifest: bundle.manifest.clone(),
            files: bundle.wire_files(),
            vector,
            updated_at: record.updated_at,
            deleted: false,
            expected_etag: None,
            enabled: None,
        }],
    };
    let answer: SkillSyncPushResponse = a.post("/v1/skills/sync/push", &old_daemon).await;
    assert!(
        answer.enablement,
        "the relay says it stores on/off choices, so a daemon may stop sending them"
    );
    let (rows, _) = state.store.skill_pull(a.actor.user_id, None).await.unwrap();
    assert!(rows[0].enablement_json.is_some(), "the choice is kept");
    // A stale choice does not win either.
    let stale = choice(
        &[("codex", true)],
        off.latest().unwrap() - chrono::Duration::minutes(1),
    );
    assert!(
        !state
            .store
            .set_skill_enablement(a.actor.user_id, &record.id, &stale, None)
            .await
            .unwrap()
    );
    while b_rx.try_recv().is_ok() {}

    // 4. B's machine is switched off (ADR-057): it is not told any more.
    let machine = b.actor.machine_id.expect("B's machine");
    let (hosts, _) = state
        .store
        .replace_hosts(
            machine,
            &[(
                "desktop".to_owned(),
                rein_protocol::MachineHostKind::Host,
                None,
            )],
        )
        .await
        .unwrap();
    state
        .store
        .set_host_enabled(machine, hosts[0].id, false)
        .await
        .unwrap();
    registry_a
        .set_enablement(
            &record.id,
            &choice(&[("claude-code", true), ("codex", true)], Utc::now()),
        )
        .await
        .unwrap();
    rein_skills::sync::sync_now(&registry_a, &a, &machine_a, cursor_a, true)
        .await
        .unwrap();
    assert!(quiet(&mut b_rx).await, "a switched-off machine is not told");
    state
        .store
        .set_host_enabled(machine, hosts[0].id, true)
        .await
        .unwrap();

    // 5. The account switch, on its own endpoint: off is announced to every
    // daemon, and sync is refused until it is on again. It never touches
    // the approval setting, whatever the app last read of it.
    let (status, _) = send(
        &state,
        request_with(
            Method::PUT,
            "/v1/account/settings",
            &app,
            serde_json::json!({"require_device_approval": true}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, me) = send(&state, request(Method::GET, "/v1/me", &app, None)).await;
    assert_eq!(me["library_sync"], true, "the relay says it has the switch");
    // A daemon cannot move it.
    let (status, _) = send(
        &state,
        request_with(
            Method::PUT,
            "/v1/me/library-sync",
            &b.actor,
            serde_json::json!({"library_sync": false}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = send(
        &state,
        request_with(
            Method::PUT,
            "/v1/me/library-sync",
            &app,
            serde_json::json!({"library_sync": false}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["library_sync"], false,
        "the answer carries what was stored"
    );
    let off_revision = body["revision"].as_i64().expect("a revision");
    for rx in [&mut a_rx, &mut b_rx] {
        assert!(matches!(
            notice(rx).await,
            Some(RelayServerEvent::SyncChanged {
                library_sync: Some(false),
                revision: Some(revision),
                ..
            }) if revision == off_revision
        ));
    }
    // A daemon reads the same switch and revision right before a push.
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/me/library-sync", &b.actor, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["library_sync"], false);
    assert_eq!(body["revision"], off_revision);
    let (status, body) = send(
        &state,
        request_with(
            Method::POST,
            "/v1/skills/sync/pull",
            &b.actor,
            serde_json::json!({"since": null}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], rein_protocol::LIBRARY_SYNC_OFF);
    let (_, me) = send(&state, request(Method::GET, "/v1/me", &app, None)).await;
    assert_eq!(me["library_sync"], false);
    assert_eq!(
        me["require_device_approval"], true,
        "the switch never changes device approval"
    );
    // The account settings body has no switch: a write there cannot carry
    // one, and one that tries is refused rather than half applied.
    let (status, _) = send(
        &state,
        request_with(
            Method::PUT,
            "/v1/account/settings",
            &app,
            serde_json::json!({"library_sync": true}),
        ),
    )
    .await;
    assert!(status.is_client_error(), "got {status}");
    let (_, me) = send(&state, request(Method::GET, "/v1/me", &app, None)).await;
    assert_eq!(me["library_sync"], false);
    assert_eq!(me["require_device_approval"], true);
    let (status, body) = send(
        &state,
        request_with(
            Method::PUT,
            "/v1/me/library-sync",
            &app,
            serde_json::json!({"library_sync": true}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["library_sync"], true);
    let on_revision = body["revision"].as_i64().expect("a revision");
    assert!(on_revision > off_revision, "every write moves the revision");
    let (_, me) = send(&state, request(Method::GET, "/v1/me", &app, None)).await;
    assert_eq!(me["library_sync"], true);
    assert_eq!(me["library_sync_revision"], on_revision);
    assert_eq!(me["require_device_approval"], true);

    // 6. A push carries the revision its daemon read as on: one read before
    // the off-and-on is refused (before its body is read), one at the
    // current revision goes through.
    let push = SkillSyncPush {
        entries: Vec::new(),
    };
    let (status, body) = send(&state, gated_push(&a.actor, &push, Some(off_revision))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], rein_protocol::LIBRARY_SYNC_OFF);
    let (status, _) = send(&state, gated_push(&a.actor, &push, Some(on_revision))).await;
    assert_eq!(status, StatusCode::OK);
    // Every write checks it again in its own transaction: a write from a
    // push whose revision went stale while it ran stores nothing.
    let late = choice(&[("codex", false)], Utc::now());
    assert!(
        state
            .store
            .set_skill_enablement(a.actor.user_id, &record.id, &late, Some(off_revision))
            .await
            .is_err(),
        "a stale revision writes nothing"
    );
    assert!(
        state
            .store
            .set_skill_enablement(a.actor.user_id, &record.id, &late, Some(on_revision))
            .await
            .unwrap()
    );

    // 7. (Round 4.) A pull names the switch revision it was served under,
    // read with its entries, so a daemon can drop an answer that belongs to
    // another revision than the one it read. The read itself refuses once
    // the switch is off, whatever the request was admitted under.
    let (status, body) = send(
        &state,
        request_with(
            Method::POST,
            "/v1/skills/sync/pull",
            &a.actor,
            serde_json::json!({"since": null}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["library_sync"]["library_sync"], true);
    assert_eq!(body["library_sync"]["revision"], on_revision);
    let user = a.actor.user_id;
    let (_, off_again) = state.store.set_library_sync(user, false).await.unwrap();
    assert!(off_again > on_revision);
    assert!(
        state.store.skill_pull_served(user, None).await.is_err(),
        "an off switch serves nothing"
    );
    let (_, back_on) = state.store.set_library_sync(user, true).await.unwrap();
    let served = state.store.skill_pull_served(user, None).await.unwrap();
    assert_eq!(served.revision, back_on);
}

// GPT round 3 P1: two machines switch different harnesses of one skill
// before either has seen the other's change. rein-connect merges them
// harness by harness, so a third machine gets both, and so do they.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn choices_for_different_harnesses_from_two_machines_merge() {
    let state = test_state().await;
    let subject = format!("skills-merge-{}", Uuid::now_v7());
    let mut apis = Vec::new();
    for name in ["a", "b", "c"] {
        apis.push(TestApi {
            state: state.clone(),
            actor: actor_as(&state, &subject, ConnectDeviceKind::Daemon, name).await,
        });
    }
    let (_dir_a, registry_a) = registry().await;
    let (_dir_b, registry_b) = registry().await;
    let (_dir_c, registry_c) = registry().await;
    let machine_a = registry_a.machine_id().await.unwrap();
    let machine_b = registry_b.machine_id().await.unwrap();
    let machine_c = registry_c.machine_id().await.unwrap();
    let source = tempfile::tempdir().unwrap();
    let bundle = make_skill(source.path(), "lint", "one");
    let record = registry_a
        .insert(
            &bundle,
            &rein_protocol::SkillSource::LocalFolder {
                path: "/skills/lint".into(),
            },
            Utc::now(),
        )
        .await
        .unwrap();
    let first = rein_skills::sync::sync_now(&registry_a, &apis[0], &machine_a, None, true)
        .await
        .unwrap();
    let cursor_b = rein_skills::sync::sync_now(&registry_b, &apis[1], &machine_b, None, false)
        .await
        .unwrap()
        .status
        .etag;

    // A turns Codex off; a moment later B, which has not seen that, turns
    // Claude Code off. Each pushes its own whole choice.
    let now = Utc::now();
    registry_a
        .set_enablement(&record.id, &choice(&[("codex", false)], now))
        .await
        .unwrap();
    registry_b
        .set_enablement(
            &record.id,
            &choice(
                &[("claude-code", false)],
                now + chrono::Duration::milliseconds(5),
            ),
        )
        .await
        .unwrap();
    rein_skills::sync::sync_now(&registry_a, &apis[0], &machine_a, first.status.etag, true)
        .await
        .unwrap();
    rein_skills::sync::sync_now(&registry_b, &apis[1], &machine_b, cursor_b, true)
        .await
        .unwrap();

    rein_skills::sync::sync_now(&registry_c, &apis[2], &machine_c, None, false)
        .await
        .unwrap();
    let on_c = registry_c.enablement(&record.id).await.unwrap().unwrap();
    assert_eq!(on_c.on_for("codex"), Some(false), "A's change survives");
    assert_eq!(
        on_c.on_for("claude-code"),
        Some(false),
        "B's change survives"
    );
    rein_skills::sync::sync_now(&registry_a, &apis[0], &machine_a, None, false)
        .await
        .unwrap();
    assert_eq!(registry_a.enablement(&record.id).await.unwrap(), Some(on_c));
}

/// A push entry for `bundle` with machine-a's clock at `clock`.
fn push_entry(skill_id: &str, bundle: &SkillBundle, clock: i64) -> rein_protocol::SkillSyncEntry {
    let mut vector = SkillVersionVector::default();
    vector.clocks.insert("machine-a".into(), clock);
    rein_protocol::SkillSyncEntry {
        skill_id: skill_id.into(),
        name: bundle.manifest.name.clone(),
        description: bundle.manifest.description.clone(),
        version: bundle.version(),
        manifest: bundle.manifest.clone(),
        files: bundle.wire_files(),
        vector,
        updated_at: Utc::now(),
        deleted: false,
        expected_etag: None,
        enabled: None,
    }
}

// GPT + DeepSeek round 4: a push is admitted at the switch revision its
// daemon read, and the switch moves (off and on again) while its body is
// still arriving. The conflict that push would record is decided in the
// same transaction that holds the switch, so it records none, like the
// content it would write.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_push_whose_switch_revision_went_stale_records_no_conflict() {
    let state = test_state().await;
    let a = actor(&state, &format!("skills-stale-conflict-{}", Uuid::now_v7())).await;
    let user = a.user_id;
    let (_, revision) = state.store.library_sync(user).await.unwrap();
    let source = tempfile::tempdir().unwrap();
    let newer = make_skill(source.path(), "demo", "two");
    let older = make_skill(source.path(), "demo", "one");
    let stored = SkillSyncPush {
        entries: vec![push_entry("sk_stale", &newer, 2)],
    };
    let (status, _) = send(&state, gated_push(&a, &stored, Some(revision))).await;
    assert_eq!(status, StatusCode::OK);

    // An older version than the stored one: on its own it would record
    // "the server already has a newer version".
    let stale = serde_json::to_vec(&SkillSyncPush {
        entries: vec![push_entry("sk_stale", &older, 1)],
    })
    .unwrap();
    let (reading_tx, reading_rx) = tokio::sync::oneshot::channel::<()>();
    let (body_tx, body_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let body = Body::from_stream(futures::stream::once(async move {
        // Polled only once connect passed the header check and reads the
        // body.
        let _ = reading_tx.send(());
        Ok::<_, std::io::Error>(body_rx.await.unwrap_or_default())
    }));
    let mut request = request(Method::POST, "/v1/skills/sync/push", &a, None);
    *request.body_mut() = body;
    request
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    request.headers_mut().insert(
        rein_protocol::LIBRARY_SYNC_REVISION_HEADER,
        revision.to_string().parse().unwrap(),
    );
    let pushing = tokio::spawn({
        let state = state.clone();
        async move { send(&state, request).await }
    });
    reading_rx.await.expect("connect reads the body");
    state.store.set_library_sync(user, false).await.unwrap();
    let (_, now) = state.store.set_library_sync(user, true).await.unwrap();
    assert!(now > revision);
    body_tx.send(stale).unwrap();
    let (status, body) = pushing.await.unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], rein_protocol::LIBRARY_SYNC_OFF);
    assert!(
        state.store.skill_conflicts(user).await.unwrap().is_empty(),
        "a push whose revision went stale records no conflict"
    );

    // The same push at the current revision records it.
    let stale = SkillSyncPush {
        entries: vec![push_entry("sk_stale", &older, 1)],
    };
    let (status, _) = send(&state, gated_push(&a, &stale, Some(now))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state.store.skill_conflicts(user).await.unwrap().len(), 1);
}

// GPT round 5 P2 (ADR-135): a pull read its conflicts after the
// transaction that holds the switch had committed, so the switch could
// move in between and the answer named a revision its conflicts did not
// belong to. The conflicts are now read in that transaction: while the
// pull is still reading them, a switch write waits.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_pull_reads_its_conflicts_under_the_switch_it_names() {
    let state = test_state().await;
    let a = actor(&state, &format!("skills-pull-conflicts-{}", Uuid::now_v7())).await;
    let user = a.user_id;
    let (_, revision) = state.store.library_sync(user).await.unwrap();
    let source = tempfile::tempdir().unwrap();
    let newer = make_skill(source.path(), "demo", "two");
    let older = make_skill(source.path(), "demo", "one");
    for (bundle, counter) in [(&newer, 2), (&older, 1)] {
        let push = SkillSyncPush {
            entries: vec![push_entry("sk_pull_conflict", bundle, counter)],
        };
        let (status, _) = send(&state, gated_push(&a, &push, Some(revision))).await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(state.store.skill_conflicts(user).await.unwrap().len(), 1);

    // Every read of the conflicts waits while this is held.
    let mut hold = state.store.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE skill_sync_conflicts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let pulling = tokio::spawn({
        let state = state.clone();
        let pull = request(
            Method::POST,
            "/v1/skills/sync/pull",
            &a,
            Some(serde_json::json!({})),
        );
        async move { send(&state, pull).await }
    });
    // Wait until the pull holds the switch (the user row) while it waits
    // for its conflicts; give up after a while and let the write decide.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let mut probe = state.store.pool().begin().await.unwrap();
        let free = sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(user)
            .execute(&mut *probe)
            .await
            .is_ok();
        probe.rollback().await.unwrap();
        if !free {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let write = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        state.store.set_library_sync(user, false),
    )
    .await;
    assert!(
        write.is_err(),
        "the switch moved while the pull was still reading its answer"
    );
    hold.commit().await.unwrap();

    let (status, body) = pulling.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["library_sync"]["revision"], revision);
    assert_eq!(body["conflicts"].as_array().map(Vec::len), Some(1));
}
