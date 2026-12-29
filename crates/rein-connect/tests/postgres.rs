//! Postgres-backed integration tests for the relay.
//!
//! These are `#[ignore]`d so `cargo test --workspace` stays hermetic. The
//! `scripts/test-connect.sh` helper starts Postgres in Docker, sets
//! `REIN_TEST_DATABASE_URL`, and runs them with `--ignored`. They exercise the
//! real schema, real transactions and the real router; nothing is mocked.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::Utc;
use ed25519_dalek::{Signer as _, SigningKey};
use http_body_util::BodyExt;
use rein_protocol::{ConnectDeviceKind, PairingPayload};
use rsa::RsaPrivateKey;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt as _;
use uuid::Uuid;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use rein_connect::alerts::AlertService;
use rein_connect::api::{AppState, build_state, router};
use rein_connect::config::Config;
use rein_connect::crypto::{b64, random_b64, random_bytes};
use rein_connect::dpop::canonical_proof;
use rein_connect::push::FcmClient;

fn database_url() -> String {
    rein_protocol::legacy::env_var("REIN_TEST_DATABASE_URL").expect(
        "REIN_TEST_DATABASE_URL must be set; run ./scripts/test-connect.sh instead of cargo test directly",
    )
}

async fn test_state() -> AppState {
    test_state_with(|_| {}).await
}

async fn test_state_with(tweak: impl FnOnce(&mut Config)) -> AppState {
    let mut config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: database_url(),
        kek: random_b64(32),
        signing_key: Some(random_b64(32)),
        allow_insecure: true,
        // A test drives the push outbox itself; a loop running beside it
        // would take its rows (ADR-219).
        push_outbox_loop: false,
        ..Config::default()
    };
    config.rate_limits.per_ip_per_minute = 10_000;
    config.rate_limits.auth_per_minute = 10_000;
    config.rate_limits.pairing_per_hour = 10_000;
    tweak(&mut config);
    build_state(config).await.expect("build relay state")
}

struct Actor {
    user: rein_connect::store::UserRow,
    device: rein_connect::store::DeviceRow,
    seed: [u8; 32],
    access: String,
    refresh: String,
}

async fn actor(state: &AppState, kind: ConnectDeviceKind, machine_name: Option<&str>) -> Actor {
    let subject = Uuid::now_v7().to_string();
    actor_with_subject(state, kind, machine_name, &subject).await
}

async fn actor_with_subject(
    state: &AppState,
    kind: ConnectDeviceKind,
    machine_name: Option<&str>,
    subject: &str,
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
            Some("Integration Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind,
                name: format!("{} device", kind.as_str()),
                proof_public_key: proof,
                noise_static_public_key: Some(noise),
                platform: Some("linux".to_string()),
                machine_name: machine_name.map(ToOwned::to_owned),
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
        user,
        device,
        seed,
        access: issued.tokens.access_token,
        refresh: issued.tokens.refresh_token,
    }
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

fn request(
    method: Method,
    path: &str,
    actor: Option<&Actor>,
    body: Option<serde_json::Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(actor) = actor {
        for (name, value) in actor.headers(method, path.split('?').next().unwrap_or(path)) {
            builder = builder.header(name, value);
        }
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
    let (status, _, value) = send_with_headers(state, request).await;
    (status, value)
}

/// Like [`send`], but also hands back the response headers.
async fn send_with_headers(
    state: &AppState,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    let response = router(state.clone())
        .oneshot(request)
        .await
        .expect("oneshot");
    let status = response.status();
    let headers = response.headers().clone();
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
    (status, headers, value)
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn health_ready_and_authentication_envelope() {
    let state = test_state().await;
    let (status, body) = send(&state, request(Method::GET, "/healthz", None, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::Value::String("ok".to_string()));

    let (status, body) = send(&state, request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ready");

    let (status, body) = send(&state, request(Method::GET, "/v1/me", None, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "token_required");
    assert!(body["message"].is_string());

    let actor = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&actor), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"]["id"], actor.user.id.to_string());

    // Replaying the same proof is rejected.
    let headers = actor.headers(Method::GET, "/v1/me");
    let repeated = || {
        let mut builder = Request::builder().method(Method::GET).uri("/v1/me");
        for (name, value) in &headers {
            builder = builder.header(name, value);
        }
        builder.body(Body::empty()).unwrap()
    };
    let (status, _) = send(&state, repeated()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(&state, repeated()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "proof_replayed");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn refresh_rotation_replays_within_grace_then_revokes_the_family() {
    let state = test_state().await;
    let actor = actor(&state, ConnectDeviceKind::Desktop, None).await;

    let (status, first) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": actor.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rotated = first["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(rotated, actor.refresh);

    // A retry of the old token inside the grace window returns the same
    // successor instead of revoking the family (ADR-011).
    let (status, replay) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": actor.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["refresh_token"], rotated);

    // Outside the window, reuse is treated as theft and the family dies.
    let old = rein_connect::crypto::hash_refresh_token(&actor.refresh);
    sqlx::query(
        "UPDATE sessions SET rotated_at = now() - interval '1 hour' WHERE refresh_hash = $1",
    )
    .bind(&old)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": actor.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "refresh_reused");

    let revoked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE refresh_hash = $1 AND revoked_at IS NOT NULL",
    )
    .bind(rein_connect::crypto::hash_refresh_token(&rotated))
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(revoked, 1, "the successor must be revoked with the family");

    // Routine refreshes leave no audit row (ADR-127); the reuse that revoked
    // the family does.
    let audited = |action: &'static str| {
        let state = &state;
        let device = actor.device.id;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM audit_log WHERE actor_device_id = $1 AND action = $2",
            )
            .bind(device)
            .bind(action)
            .fetch_one(state.store.pool())
            .await
            .unwrap()
        }
    };
    assert_eq!(audited("auth.refreshed").await, 0);
    assert_eq!(audited("auth.refresh_reused").await, 1);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_pool_is_sized_by_config_and_cancels_a_hung_statement() {
    let state = test_state_with(|config| {
        config.database_max_connections = 3;
        config.database_statement_timeout_secs = 1;
    })
    .await;
    let pool = state.store.pool();
    assert_eq!(pool.options().get_max_connections(), 3);
    let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(timeout, "1s");
    let hung = sqlx::query("SELECT pg_sleep(3)").execute(pool).await;
    assert!(hung.is_err(), "a statement past the timeout is cancelled");
    // The connection is usable again at once.
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(one, 1);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_rotated_token_is_slimmed_but_still_catches_a_replay_until_it_expires() {
    use chrono::TimeZone as _;

    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let pool = state.store.pool();
    let refresh = |token: String| {
        let state = &state;
        async move {
            send(
                state,
                request(
                    Method::POST,
                    "/v1/auth/refresh",
                    None,
                    Some(serde_json::json!({"refresh_token": token})),
                ),
            )
            .await
        }
    };

    // A thief who copied the phone's refresh token uses it first.
    let (status, stolen) = refresh(phone.refresh.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let thief = stolen["refresh_token"].as_str().unwrap().to_owned();
    let old_hash = rein_connect::crypto::hash_refresh_token(&phone.refresh);
    // Eight days pass; the rotated row still carries what it was written with.
    sqlx::query(
        "UPDATE sessions SET rotated_at = now() - interval '8 days',
                ip = '192.0.2.1', user_agent = 'rotation-test'
         WHERE refresh_hash = $1",
    )
    .bind(&old_hash)
    .execute(pool)
    .await
    .unwrap();

    // The sweep's own cut-off; the whole sweep would also delete far-past rows
    // other tests plant while they run.
    let cut = rein_connect::retention::Cutoffs::at(Utc::now(), &state.config);
    let tombstoned = state
        .store
        .tombstone_rotated_sessions(cut.tombstone_before)
        .await
        .unwrap();
    assert!(tombstoned >= 1);
    // A tombstone: the hash, family and expiry stay; the successor token, the
    // address and the user agent are gone.
    let (secret, ip, user_agent, still_valid): (
        Option<Vec<u8>>,
        Option<String>,
        Option<String>,
        bool,
    ) = sqlx::query_as(
        "SELECT successor_secret, ip, user_agent, expires_at > now()
             FROM sessions WHERE refresh_hash = $1",
    )
    .bind(&old_hash)
    .fetch_one(pool)
    .await
    .expect("a rotated row stays while its token could still be presented");
    assert_eq!((secret, ip, user_agent), (None, None, None));
    assert!(still_valid);

    // On day eight the real phone presents its old token: that is a replay,
    // and the thief's session family is revoked rather than the phone being
    // told quietly that its token is unknown.
    let (status, body) = refresh(phone.refresh.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "refresh_reused");
    let (status, _) = refresh(thief).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the thief's token is dead"
    );

    // A rotated row whose own token has expired goes with the expiry sweep,
    // like any session; `the_retention_sweep_deletes_only_expired_state...`
    // covers that.

    let marker = Uuid::now_v7().to_string();
    let rotated_long_ago = Utc.with_ymd_and_hms(1999, 6, 1, 0, 0, 0).unwrap();
    let grace_cutoff = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    // Push de-duplication rows go after a month untouched.
    sqlx::query(
        "INSERT INTO push_thread_states (user_id, thread_id, state, transition, updated_at)
         VALUES ($1, $2, 'completed', 't', $3), ($1, $4, 'completed', 't', now())",
    )
    .bind(phone.user.id)
    .bind(format!("{marker}-stale"))
    .bind(rotated_long_ago)
    .bind(format!("{marker}-fresh"))
    .execute(pool)
    .await
    .unwrap();
    assert!(
        state
            .store
            .sweep_push_thread_states(grace_cutoff)
            .await
            .unwrap()
            >= 1
    );
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT thread_id FROM push_thread_states WHERE thread_id LIKE $1 ORDER BY thread_id",
    )
    .bind(format!("{marker}%"))
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(left, vec![format!("{marker}-fresh")]);

    // The indexes the sweep leans on exist and are valid.
    for index in [
        "sessions_expires_idx",
        "sessions_replaced_by_idx",
        "sessions_untombstoned_idx",
        "device_authorizations_session_idx",
        "audit_log_actor_device_idx",
        "push_thread_states_updated_idx",
    ] {
        let valid: Option<bool> = sqlx::query_scalar(
            "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
             WHERE c.relname = $1",
        )
        .bind(index)
        .fetch_optional(pool)
        .await
        .unwrap();
        assert_eq!(valid, Some(true), "{index} must exist and be valid");
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_pairing_naming_the_relay_s_old_domain_is_claimed_there_too() {
    // A relay renamed from h4rn.example to rein.example serves both. A QR whose
    // connect_url names the old domain (a 1.x daemon signed in there) or the
    // new one is this relay's; a QR for some other relay is not (ADR-066).
    let state = test_state_with(|config| {
        config.public_base_url_aliases = vec!["http://127.0.0.1:8787/".to_string()];
    })
    .await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("renamed-relay-machine"),
        &subject,
    )
    .await;
    let client = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");

    for (connect_url, accepted) in [
        ("https://other-relay.example", false),
        ("http://127.0.0.1:8787", true),
        ("http://localhost:8787/", true),
    ] {
        let (status, body) = send(
            &state,
            request(
                Method::POST,
                "/v1/pairings",
                Some(&daemon),
                Some(serde_json::json!({"machine_id": machine_id.to_string()})),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut payload = PairingPayload::parse(body["qr"].as_str().unwrap()).unwrap();
        // Links the relay hands out always name its primary URL.
        assert_eq!(payload.connect_url, "http://localhost:8787");
        payload.connect_url = connect_url.to_string();
        let (status, body) = send(
            &state,
            request(
                Method::POST,
                "/v1/pairings/claim",
                Some(&client),
                Some(serde_json::json!({
                    "payload": payload.to_url(),
                    "device_public_key": b64(
                        SigningKey::from_bytes(&client.seed).verifying_key().as_bytes()
                    ),
                })),
            ),
        )
        .await;
        if accepted {
            assert_eq!(status, StatusCode::OK, "{connect_url}: {body}");
            assert_eq!(body["pairing"]["state"], "claimed");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{connect_url}: {body}");
            assert_eq!(body["code"], "pairing_wrong_relay");
        }
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn pairing_is_single_use_and_scoped_to_the_machine_owner() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("test-machine"),
        &subject,
    )
    .await;
    let client = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let machine = state
        .store
        .machine(daemon.device.machine_id.expect("daemon machine"))
        .await
        .unwrap();

    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({"machine_id": machine.id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let qr = body["qr"].as_str().unwrap();
    let payload = PairingPayload::parse(qr).unwrap();
    assert_eq!(payload.machine_id, machine.id.to_string());
    assert_eq!(payload.connect_url, "http://localhost:8787");

    let claim_body = serde_json::json!({
        "payload": qr,
        "device_public_key": b64(SigningKey::from_bytes(&client.seed).verifying_key().as_bytes()),
        "noise_static_public_key": b64(&random_bytes(32)),
        "device_name": "Claimed desktop",
    });
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim",
            Some(&client),
            Some(claim_body.clone()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pairing"]["state"], "claimed");
    assert_eq!(body["machine"]["id"], machine.id.to_string());

    // The same QR cannot be claimed twice.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim",
            Some(&client),
            Some(claim_body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "pairing_invalid");

    // A different user's device cannot claim a pairing for this machine.
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({"machine_id": machine.id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stranger_claim = serde_json::json!({
        "payload": created["qr"],
        "device_public_key": b64(SigningKey::from_bytes(&stranger.seed).verifying_key().as_bytes()),
    });
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim",
            Some(&stranger),
            Some(stranger_claim),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "machine_forbidden");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_report_that_says_nothing_new_writes_nothing() {
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("atlas")).await;
    let machine_id = daemon.device.machine_id.expect("machine");
    let pool = sqlx::PgPool::connect(&database_url()).await.expect("pool");
    let audited = async |action: &str| -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = $1 AND target_id = $2")
            .bind(action)
            .bind(machine_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("count")
    };
    let report = async |what: &str, body: serde_json::Value| {
        let route = format!("/v1/machines/{machine_id}/{what}");
        let (status, body) = send(
            &state,
            request(Method::PUT, &route, Some(&daemon), Some(body)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let host = |name: &str| serde_json::json!({"name": name, "kind": "host", "distro": null});
    let wsl = serde_json::json!({"name": "Ubuntu", "kind": "wsl", "distro": "Ubuntu"});

    // A daemon reports every minute: the same list again is not news.
    let hosts = serde_json::json!({"hosts": [host("atlas"), wsl]});
    let first = report("hosts", hosts.clone()).await;
    assert_eq!(audited("machine.hosts_updated").await, 1);
    for _ in 0..3 {
        assert_eq!(report("hosts", hosts.clone()).await, first);
    }
    assert_eq!(audited("machine.hosts_updated").await, 1);
    let fewer = report("hosts", serde_json::json!({"hosts": [host("atlas")]})).await;
    assert_eq!(fewer.as_array().map(Vec::len), Some(1));
    assert_eq!(audited("machine.hosts_updated").await, 2);

    let addresses = serde_json::json!({"addresses": [" 10.0.0.2:47800 ", "10.0.0.3:47800"]});
    for _ in 0..3 {
        assert_eq!(
            report("addresses", addresses.clone()).await,
            serde_json::json!(["10.0.0.2:47800", "10.0.0.3:47800"])
        );
    }
    assert_eq!(audited("machine.addresses_updated").await, 1);
    // The order is the daemon's preference, so a new one is a change.
    let turned = serde_json::json!({"addresses": ["10.0.0.3:47800", "10.0.0.2:47800"]});
    assert_eq!(
        report("addresses", turned.clone()).await,
        turned["addresses"]
    );
    assert_eq!(audited("machine.addresses_updated").await, 2);
}

/// Alerts find an account's phones by the text form of a device id; that must
/// not read every device the relay knows.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_phones_device_is_found_through_an_index() {
    let _state = test_state().await;
    let pool = sqlx::PgPool::connect(&database_url()).await.expect("pool");
    let mut connection = pool.acquire().await.expect("connection");
    // A handful of rows is always scanned; ask what the planner could do.
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *connection)
        .await
        .expect("set");
    let plan: Vec<String> =
        sqlx::query_scalar("EXPLAIN SELECT 1 FROM devices d WHERE d.id::text = 'x'")
            .fetch_all(&mut *connection)
            .await
            .expect("plan");
    let plan = plan.join("\n");
    assert!(plan.contains("devices_id_text_idx"), "{plan}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn secrets_audit_hosts_and_device_revocation_work_through_the_store() {
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("host-machine")).await;
    let machine = state
        .store
        .machine(daemon.device.machine_id.expect("daemon machine"))
        .await
        .unwrap();

    state
        .store
        .put_secret(daemon.user.id, "test", "token", "s3cr3t", &state.envelope)
        .await
        .unwrap();
    let secret = state
        .store
        .get_secret(daemon.user.id, "test", "token", &state.envelope)
        .await
        .unwrap();
    assert_eq!(secret.as_deref(), Some("s3cr3t"));
    let rows: Vec<(Vec<u8>,)> = sqlx::query_as(
        "SELECT ciphertext FROM encrypted_secrets WHERE user_id = $1 AND purpose = 'test'",
    )
    .bind(daemon.user.id)
    .fetch_all(state.store.pool())
    .await
    .unwrap();
    assert_ne!(
        rows[0].0, b"s3cr3t",
        "secrets must not be stored in plaintext"
    );

    let hosts = serde_json::json!({
        "hosts": [
            {"name": "windows", "kind": "host", "distro": null},
            {"name": "Ubuntu-24.04", "kind": "wsl", "distro": "Ubuntu-24.04"}
        ]
    });
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            &format!("/v1/machines/{}/hosts", machine.id),
            Some(&daemon),
            Some(hosts),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 2);

    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/audit", Some(&daemon), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["entries"].as_array().unwrap().is_empty());

    let machines = state
        .store
        .machines(daemon.user.id, &std::collections::HashMap::new())
        .await
        .unwrap();
    assert!(machines.iter().any(|row| row.id == machine.id.to_string()));

    // Revoking the daemon kills its sessions.
    let (status, _) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", daemon.device.id),
            Some(&daemon),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let live: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE device_id = $1 AND revoked_at IS NULL",
    )
    .bind(daemon.device.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(live, 0);
}

fn usage_row(row_id: &str, started: &str, output: u64, deduped: bool) -> serde_json::Value {
    serde_json::json!({
        "row_id": row_id,
        "thread_id": "th_meter",
        "run_id": format!("run_{row_id}"),
        "workspace": "/repo",
        "machine": "host",
        "account": null,
        "harness": "claude-code",
        "model": "claude-sonnet-5",
        "provider": "anthropic",
        "credential": null,
        "source": if deduped { "proxy_reported" } else { "self_metered" },
        "correlation_id": format!("req_{row_id}"),
        "tokens_in": 100,
        "tokens_out": output,
        "tokens_cached_read": 50,
        "tokens_cached_creation": 10,
        "cost_micros": 1234,
        "cost_source": "price_table",
        "price_table": "2026-11",
        "ttft_ms": 100,
        "tps": 20.0,
        "generation_ms": 10_000,
        "wall_ms": 12_000,
        "started_at": started,
        "completed_at": started,
        "ts": started,
        "raw": {"source": "test"},
        "deduped": deduped
    })
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn usage_sync_is_idempotent_and_aggregates_by_bucket() {
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("meter-machine")).await;

    let first = usage_row("usage_1", "2026-11-13T12:05:00Z", 200, false);
    let second = usage_row("usage_2", "2026-11-13T12:35:00Z", 6, false);
    let deduped = usage_row("usage_3", "2026-11-13T12:40:00Z", 9_999, true);
    let batch = serde_json::json!({"rows": [first, second]});

    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/usage",
            Some(&daemon),
            Some(batch.clone()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 2);
    assert_eq!(body["duplicates"], 0);

    // A retried batch must not double count.
    let (status, body) = send(
        &state,
        request(Method::POST, "/v1/usage", Some(&daemon), Some(batch)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 0);
    assert_eq!(body["duplicates"], 2);

    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/usage",
            Some(&daemon),
            Some(serde_json::json!({"rows": [deduped]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1);

    let (status, report) = send(
        &state,
        request(
            Method::GET,
            "/v1/usage/aggregate?scope=thread&scope_id=th_meter&group_by=model&bucket=hour&since=2026-11-13T00:00:00Z&until=2026-11-14T00:00:00Z",
            Some(&daemon),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["totals"]["turns"], 2);
    assert_eq!(report["totals"]["input_tokens"], 200);
    assert_eq!(report["totals"]["output_tokens"], 206);
    assert_eq!(report["totals"]["cached_input_tokens"], 100);
    assert_eq!(report["totals"]["cost_micros"], 2_468);
    assert_eq!(report["groups"].as_array().unwrap().len(), 1);
    assert_eq!(report["groups"][0]["key"], "claude-sonnet-5");
    let buckets = report["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 1, "both turns are in the same hour");
    assert_eq!(buckets[0]["totals"]["turns"], 2);

    // Another account cannot see the first account's rows.
    let stranger = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (status, report) = send(
        &state,
        request(
            Method::GET,
            "/v1/usage/aggregate?scope=global",
            Some(&stranger),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["totals"]["turns"], 0);

    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_events WHERE user_id = $1 AND row_id LIKE 'usage_%'",
    )
    .bind(daemon.user.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(stored, 3, "idempotent retries store one row per row_id");
}

fn claim_code_body(code: &str, actor: &Actor) -> serde_json::Value {
    serde_json::json!({
        "code": code,
        "device_public_key": b64(SigningKey::from_bytes(&actor.seed).verifying_key().as_bytes()),
        "noise_static_public_key": b64(&random_bytes(32)),
        "device_name": "Typed-code phone",
    })
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn short_code_pairing_grants_exactly_the_chosen_scopes() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("scoped"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");

    // Nobody narrowed the phone yet, so it holds everything, like any other
    // app of the account: the kind of device plays no part (ADR-289). A
    // pairing that names no scopes grants everything too.
    assert_eq!(
        state.store.token_scopes(phone.device.id).await.unwrap(),
        default_scopes()
    );
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&phone),
            Some(serde_json::json!({"machine_id": machine_id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["pairing"]["scopes"],
        serde_json::json!(default_scopes())
    );

    // The daemon mints a pairing that grants `approve` (and the implied view).
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({
                "machine_id": machine_id.to_string(),
                "scopes": ["approve"],
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        created["pairing"]["scopes"],
        serde_json::json!(["view", "approve"])
    );
    let code = created["short_code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 8);
    assert!(
        code.bytes()
            .all(|b| rein_protocol::SHORT_CODE_ALPHABET.contains(&b))
    );

    // A typed code is forgiving about case and separators.
    let typed = format!("{}-{}", code[..4].to_lowercase(), code[4..].to_lowercase());
    let (status, claimed) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(&typed, &phone)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["pairing"]["state"], "claimed");
    assert_eq!(claimed["machine"]["id"], machine_id.to_string());
    assert!(
        claimed["daemon_noise_public_key"]
            .as_str()
            .is_some_and(|k| !k.is_empty())
    );

    // Single use.
    let (status, again) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(&code, &phone)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{again}");
    assert_eq!(again["code"], "pairing_invalid");

    // The link, the token and the daemon's snapshot all carry exactly the
    // granted scopes.
    use rein_protocol::PairScope::{Approve, View};
    assert_eq!(
        state
            .store
            .link_scopes(machine_id, phone.device.id)
            .await
            .unwrap(),
        vec![View, Approve]
    );
    let issued = state
        .store
        .issue_session(
            &state.keystore,
            &state.config,
            phone.user.id,
            phone.device.id,
            None,
            None,
        )
        .await
        .unwrap();
    let claims = rein_connect::jwt::verify_access_token(
        &state.keystore,
        &issued.tokens.access_token,
        Utc::now(),
    )
    .unwrap();
    assert_eq!(claims.scp, vec!["view".to_string(), "approve".to_string()]);
    let wires = state.store.paired_device_wires(machine_id).await.unwrap();
    let wire = wires
        .iter()
        .find(|device| device.id == phone.device.id.to_string())
        .expect("phone in the snapshot");
    assert_eq!(wire.scopes, vec![View, Approve]);

    // Having claimed without `admin`, the phone can no longer mint pairings.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&phone),
            Some(serde_json::json!({"machine_id": machine_id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "scope_required");

    // Removing the account's devices is an account action, not a pairing
    // scope (ADR-100): `an_app_signed_in_to_the_account_removes_its_devices`
    // covers it.

    // The Devices list reports the scopes each device holds.
    let (status, me) = send(&state, request(Method::GET, "/v1/me", Some(&daemon), None)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let listed = me["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["id"] == phone.device.id.to_string())
        .unwrap();
    assert_eq!(listed["scopes"], serde_json::json!(["view", "approve"]));
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn short_codes_expire_hide_across_users_and_are_rate_limited() {
    let state = test_state_with(|config| config.rate_limits.pairing_code_per_hour = 4).await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("m"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();

    let create = |scopes: serde_json::Value| {
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({"machine_id": machine_id.to_string(), "scopes": scopes})),
        )
    };

    // An expired pairing's code no longer works.
    let (_, expired) = send(&state, create(serde_json::json!(["view"]))).await;
    let pool = sqlx::PgPool::connect(&database_url()).await.unwrap();
    sqlx::query("UPDATE pairings SET expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(Uuid::parse_str(expired["pairing"]["id"].as_str().unwrap()).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(
                expired["short_code"].as_str().unwrap(),
                &phone,
            )),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "pairing_invalid");

    // Another account's code is indistinguishable from an unknown one.
    let (_, live) = send(&state, create(serde_json::json!(["view"]))).await;
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&stranger),
            Some(claim_code_body(
                live["short_code"].as_str().unwrap(),
                &stranger,
            )),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "pairing_invalid");

    // Malformed codes are refused before touching the database.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body("nope", &phone)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "pairing_code_invalid");

    // Guessing is throttled: after the hourly budget even the live code is
    // refused, so 40 bits cannot be ground through.
    let mut refused = None;
    for attempt in 0..12 {
        let (status, _) = send(
            &state,
            request(
                Method::POST,
                "/v1/pairings/claim-code",
                Some(&phone),
                Some(claim_code_body("0000-0000", &phone)),
            ),
        )
        .await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            refused = Some(attempt);
            break;
        }
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(
        refused.is_some_and(|n| n < 4),
        "limit never tripped: {refused:?}"
    );
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(
                live["short_code"].as_str().unwrap(),
                &phone,
            )),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

/// Admin on one machine must not be admin on another: scopes are per link, not
/// the union across the account.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn admin_on_one_machine_does_not_mint_pairings_for_another() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let alpha =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("alpha"), &subject).await;
    let beta = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("beta"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let alpha_id = alpha.device.machine_id.expect("alpha machine");
    let beta_id = beta.device.machine_id.expect("beta machine");
    assert_ne!(alpha_id, beta_id);

    let pair = |daemon: &Actor, machine: Uuid, scopes: serde_json::Value| {
        request(
            Method::POST,
            "/v1/pairings",
            Some(daemon),
            Some(serde_json::json!({"machine_id": machine.to_string(), "scopes": scopes})),
        )
    };
    // The phone is admin on alpha and view-only on beta.
    for (daemon, machine, scopes) in [
        (&alpha, alpha_id, serde_json::json!(["admin"])),
        (&beta, beta_id, serde_json::json!(["view"])),
    ] {
        let (status, created) = send(&state, pair(daemon, machine, scopes)).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let code = created["short_code"].as_str().unwrap().to_string();
        let (status, claimed) = send(
            &state,
            request(
                Method::POST,
                "/v1/pairings/claim-code",
                Some(&phone),
                Some(claim_code_body(&code, &phone)),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
    }
    use rein_protocol::PairScope::{Admin, View};
    assert!(
        state
            .store
            .link_scopes(alpha_id, phone.device.id)
            .await
            .unwrap()
            .contains(&Admin)
    );
    assert_eq!(
        state
            .store
            .link_scopes(beta_id, phone.device.id)
            .await
            .unwrap(),
        vec![View]
    );

    // Admin on alpha still mints pairings for alpha...
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&phone),
            Some(serde_json::json!({"machine_id": alpha_id.to_string(), "scopes": ["admin"]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alpha_pairing = body["pairing"]["id"].as_str().unwrap().to_string();

    // ...but only with what it holds there itself (ADR-289): it was paired
    // with `admin` and the implied `view`, so neither `terminal` nor the full
    // default is its to give.
    for refused in [
        serde_json::json!({"machine_id": alpha_id.to_string(), "scopes": ["terminal"]}),
        serde_json::json!({"machine_id": alpha_id.to_string()}),
    ] {
        let (status, body) = send(
            &state,
            request(Method::POST, "/v1/pairings", Some(&phone), Some(refused)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "scope_required");
    }

    // And nothing for beta, where it holds `view` only.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&phone),
            Some(serde_json::json!({"machine_id": beta_id.to_string(), "scopes": ["admin"]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "scope_required");

    // Nor may it revoke beta's pending pairing. (Removing beta's daemon is
    // an account action, which any app of the account may take: ADR-100.)
    let (status, created) = send(&state, pair(&beta, beta_id, serde_json::json!(["view"]))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let beta_pairing = created["pairing"]["id"].as_str().unwrap().to_string();
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/pairings/{beta_pairing}"),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Its admin on alpha does cover alpha's pairing.
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/pairings/{alpha_pairing}"),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn machine_list_can_be_limited_to_this_devices_links() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let one = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("one"), &subject).await;
    let two = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("two"), &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;

    let (status, headers, all) = send_with_headers(
        &state,
        request(Method::GET, "/v1/machines", Some(&one), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all.as_array().unwrap().len(), 2);
    // An unfiltered answer must not claim the linked scope.
    assert!(headers.get("x-rein-machine-filter").is_none());

    // Each daemon runs exactly one of the user's machines.
    let (status, headers, linked) = send_with_headers(
        &state,
        request(Method::GET, "/v1/machines?linked=true", Some(&one), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    // The marker is how a client tells a filtered answer from an older
    // relay that ignored the query and returned the whole account.
    assert_eq!(
        headers
            .get("x-rein-machine-filter")
            .and_then(|value| value.to_str().ok()),
        Some("linked")
    );
    let linked = linked.as_array().unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0]["id"], one.device.machine_id.unwrap().to_string());
    assert_ne!(linked[0]["id"], two.device.machine_id.unwrap().to_string());

    // A desktop device linked to no machine has no addressable machines; the
    // unflagged list still shows the account's machines for the picker. No
    // daemon here said it admits account devices, so the account links
    // nothing (ADR-097).
    let (status, linked) = send(
        &state,
        request(
            Method::GET,
            "/v1/machines?linked=true",
            Some(&desktop),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert!(linked.as_array().unwrap().is_empty());
    let (status, all) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&desktop), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert!(
        all.as_array()
            .unwrap()
            .iter()
            .all(|machine| machine.get("account_trusted").is_none()),
        "{all}"
    );
}

fn limits_snapshot(identity: &str, used: f64) -> serde_json::Value {
    serde_json::json!({
        "checked_at": "2026-12-02T12:00:00Z",
        "remote_state": "ok",
        "sources": [{
            "id": "local",
            "kind": "local",
            "checked_at": "2026-12-02T12:00:00Z",
            "machine": {"id": "elsewhere", "label": "elsewhere", "local": false,
                        "observed_at": "2026-12-02T12:00:00Z"},
            "accounts": [{
                "id": "codex",
                "provider": "codex",
                "identity": identity,
                "windows": [{"id": "five_hour", "kind": "session", "used_percent": used}],
                "machines": [{"id": "elsewhere", "label": "elsewhere", "local": false,
                              "observed_at": "2026-12-02T12:00:00Z"}],
                "also_in": [{"source_id": "home", "kind": "proxy", "label": "home",
                             "machine": {"id": "elsewhere", "label": "elsewhere",
                                         "local": false,
                                         "observed_at": "2026-12-02T12:00:00Z"}}]
            }]
        }]
    })
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn peer_discovery_is_daemon_only_and_omits_unapproved_or_revoked_keys() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let one = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("one"), &subject).await;
    let two = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("two"), &subject).await;
    let app = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let machine = two.device.machine_id.unwrap();
    report_hosts(
        &state,
        &two,
        serde_json::json!([{"name":"two","kind":"host"}]),
    )
    .await;
    state
        .store
        .replace_addresses(machine, &["relay:example".into(), "10.0.0.1".into()])
        .await
        .unwrap();
    let discover =
        |actor: &Actor| request(Method::GET, "/v1/machines?peers=true", Some(actor), None);
    assert_eq!(send(&state, discover(&app)).await.0, StatusCode::FORBIDDEN);
    let (status, answer) = send(&state, discover(&one)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["keys"].as_object().unwrap().len(), 2);
    assert_eq!(
        answer["keys"][two.device.id.to_string()],
        b64(two.device.noise_static_public_key.as_ref().unwrap())
    );
    let peer = answer["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == machine.to_string())
        .unwrap();
    assert_eq!(peer["hosts"][0]["enabled"], true);
    assert_eq!(
        peer["addresses"],
        serde_json::json!(["relay:example", "10.0.0.1"])
    );
    assert!(answer.get("devices").is_none());
    sqlx::query(
        "INSERT INTO device_approvals (device_id, user_id, code, expires_at)
                 VALUES ($1, $2, '123456', now() + interval '10 minutes')",
    )
    .bind(two.device.id)
    .bind(one.user.id)
    .execute(state.store.pool())
    .await
    .unwrap();
    assert_eq!(send(&state, discover(&two)).await.0, StatusCode::FORBIDDEN);
    let (_, pending) = send(&state, discover(&one)).await;
    assert_eq!(pending["machines"].as_array().unwrap().len(), 1);
    assert!(pending["keys"].get(two.device.id.to_string()).is_none());
    state
        .store
        .approve_waiting_device(one.user.id, two.device.id)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(two.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let (_, revoked) = send(&state, discover(&one)).await;
    assert_eq!(revoked["machines"].as_array().unwrap().len(), 1);
    assert!(revoked["keys"].get(two.device.id.to_string()).is_none());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn account_limit_snapshots_are_per_machine_replaced_and_aged_out() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let atlas =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let orion =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("orion"), &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;

    // Nothing shared yet.
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/account-limits", Some(&desktop), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["machines"].as_array().unwrap().is_empty());

    for (actor, used) in [(&atlas, 10.0), (&atlas, 20.0), (&orion, 30.0)] {
        let (status, body) = send(
            &state,
            request(
                Method::PUT,
                "/v1/account-limits",
                Some(actor),
                Some(limits_snapshot("openai:email:abc", used)),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/account-limits", Some(&orion), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let machines = body["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2, "one snapshot per machine: {body}");
    assert_eq!(machines[0]["machine_name"], "atlas");
    assert_eq!(
        machines[0]["machine_id"],
        atlas.device.machine_id.unwrap().to_string()
    );
    assert_eq!(machines[1]["machine_name"], "orion");
    assert_eq!(machines[0]["stale"], false);
    let source = &machines[0]["report"]["sources"][0];
    // The latest write replaced the first.
    assert_eq!(source["accounts"][0]["windows"][0]["used_percent"], 20.0);
    // Merged data from other machines is never stored.
    assert!(source["machine"].is_null());
    assert!(
        source["accounts"][0]["machines"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        source["accounts"][0]["also_in"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(machines[0]["report"]["remote_state"].is_null());

    // A device that is not a machine's daemon cannot write.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/account-limits",
            Some(&desktop),
            Some(limits_snapshot("openai:email:abc", 1.0)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "account_limits_forbidden");

    // A malformed snapshot is refused.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/account-limits",
            Some(&atlas),
            Some(serde_json::json!({"sources": "nope"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "account_limits_invalid");

    // Another user sees none of it.
    let stranger = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/account-limits", Some(&stranger), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["machines"].as_array().unwrap().is_empty());

    // Over 15 minutes old is stale; over a day is gone.
    for (machine, age) in [(&atlas, "20 minutes"), (&orion, "25 hours")] {
        sqlx::query(&format!(
            "UPDATE account_limit_snapshots SET received_at = now() - interval '{age}'
             WHERE machine_id = $1"
        ))
        .bind(machine.device.machine_id.unwrap())
        .execute(state.store.pool())
        .await
        .unwrap();
    }
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/account-limits", Some(&atlas), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let machines = body["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 1, "{body}");
    assert_eq!(machines[0]["machine_name"], "atlas");
    assert_eq!(machines[0]["stale"], true);
}

// ---------------------------------------------------------------------------
// Guest links over the real relay
// ---------------------------------------------------------------------------

/// Answers one non-chunked guest request as a daemon would.
fn fake_guest_answer(
    request: rein_protocol::GuestHttpRequest,
    token: &str,
    binding: &str,
    page_state: &str,
    link_bound: bool,
) -> rein_protocol::GuestHttpResponse {
    let request_id = request.request_id.clone();
    let cookie = request
        .headers
        .iter()
        .find(|(name, _)| name == "cookie")
        .map(|(_, value)| value.clone());
    let bound = cookie.as_deref() == Some(format!("h4rn_guest={binding}").as_str());
    // A relayed daemon scopes its cookie to the public prefix it was told
    // about, so Connect can check the path exactly.
    let prefix = request
        .public_prefix
        .clone()
        .unwrap_or_else(|| format!("/guest/{token}"));
    let set_cookie =
        format!("h4rn_guest={binding}; Path={prefix}; HttpOnly; Secure; SameSite=Strict");
    let page = |state: &str| {
        format!("<html><body data-state=\"{state}\">daemon page</body></html>").into_bytes()
    };
    let (status, headers, body) = if request.path == format!("/guest/{token}") {
        // The daemon's page is asked for its page-load cookie and rendered
        // state; Connect must never return this HTML. A bound link renders
        // "unbound" for a browser that presents no cookie, and a stopped token
        // answers 410 with a plain sentence rather than the page.
        if page_state == "revoked" {
            (
                410,
                vec![("content-type".to_string(), "text/plain".to_string())],
                b"This link was stopped or replaced by the owner.".to_vec(),
            )
        } else if link_bound && !bound {
            (
                200,
                vec![("content-type".to_string(), "text/html".to_string())],
                page("unbound"),
            )
        } else {
            (
                200,
                vec![
                    ("content-type".to_string(), "text/html".to_string()),
                    ("set-cookie".to_string(), set_cookie.clone()),
                ],
                page(page_state),
            )
        }
    } else if request.path.ends_with("/state") {
        if bound {
            (
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                br#"{"state":"active","events":[],"next_seq":0}"#.to_vec(),
            )
        } else {
            (
                200,
                vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("set-cookie".to_string(), set_cookie.clone()),
                    (
                        "content-security-policy".to_string(),
                        "default-src *".to_string(),
                    ),
                ],
                br#"{"state":"unbound","events":[],"next_seq":0}"#.to_vec(),
            )
        }
    } else {
        (
            404,
            vec![("content-type".to_string(), "text/plain".to_string())],
            b"not found".to_vec(),
        )
    };
    rein_protocol::GuestHttpResponse {
        request_id,
        status,
        chunked: false,
        headers,
        body,
        set_cookie: Some(set_cookie),
    }
}

#[tokio::test]
#[ignore]
async fn a_relay_guest_link_keeps_its_cookie_and_carries_a_large_upload() {
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-machine")).await;
    let machine = state
        .store
        .machines(daemon.user.id, &std::collections::HashMap::new())
        .await
        .expect("machines")
        .into_iter()
        .find(|machine| machine.name == "guest-machine")
        .expect("the daemon's machine");
    let machine_id = Uuid::parse_str(&machine.id).expect("machine id");
    let token = "guest_token_for_the_relay_test";
    let binding = "guest_binding_value";

    let (tx, mut rx) = rein_connect::relay::outbox(64 << 20, 64);
    let connection = Uuid::now_v7();
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: connection,
            announces_hello: false,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_string(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;
    let link = rein_connect::relay::DaemonLink {
        device_id: daemon.device.id,
        connection_id: connection,
    };

    let pages = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let page_state = std::sync::Arc::new(std::sync::Mutex::new("active".to_string()));
    let link_bound = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task_state = state.clone();
    let task_link = link;
    let task_pages = pages.clone();
    let task_token = token.to_string();
    let task_binding = binding.to_string();
    let task_page_state = page_state.clone();
    let task_link_bound = link_bound.clone();
    let fake = tokio::spawn(async move {
        let mut bodies: std::collections::HashMap<String, Vec<u8>> =
            std::collections::HashMap::new();
        while let Some(event) = rx.recv().await {
            let rein_protocol::RelayServerEvent::Frame { frame } = event else {
                continue;
            };
            match frame.kind {
                rein_protocol::RelayFrameKind::GuestHttp => {
                    let Ok(request) =
                        serde_json::from_slice::<rein_protocol::GuestHttpRequest>(&frame.payload)
                    else {
                        continue;
                    };
                    if request.path == format!("/guest/{task_token}") {
                        task_pages.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if request.chunked {
                        bodies.insert(request.request_id.clone(), Vec::new());
                        continue;
                    }
                    let state = task_page_state.lock().expect("page state").clone();
                    let bound = task_link_bound.load(std::sync::atomic::Ordering::Relaxed);
                    let response =
                        fake_guest_answer(request, &task_token, &task_binding, &state, bound);
                    task_state.relay.complete_guest(task_link, response).await;
                }
                rein_protocol::RelayFrameKind::GuestHttpChunk => {
                    let Ok(chunk) =
                        serde_json::from_slice::<rein_protocol::GuestHttpChunk>(&frame.payload)
                    else {
                        continue;
                    };
                    let Some(body) = bodies.get_mut(&chunk.request_id) else {
                        continue;
                    };
                    body.extend_from_slice(&chunk.body);
                    if chunk.last {
                        let body = bodies.remove(&chunk.request_id).expect("body");
                        task_state
                            .relay
                            .complete_guest(
                                task_link,
                                rein_protocol::GuestHttpResponse {
                                    request_id: chunk.request_id,
                                    status: 202,
                                    chunked: false,
                                    headers: vec![(
                                        "content-type".to_string(),
                                        "application/json".to_string(),
                                    )],
                                    body: format!("{{\"received\":{}}}", body.len()).into_bytes(),
                                    set_cookie: None,
                                },
                            )
                            .await;
                    }
                }
                _ => {}
            }
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("serve");
    });

    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("client with a cookie jar");
    let base = format!("http://{addr}");

    // The page is Connect's own, not the daemon's HTML.
    let page = client
        .get(format!("{base}/guest/{machine_id}/{token}"))
        .send()
        .await
        .expect("page");
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("CSP")
        .to_string();
    assert!(csp.contains("sha256"), "{csp}");
    assert!(!csp.contains("default-src *"), "{csp}");
    let html = page.text().await.expect("html");
    assert!(html.contains("data-state"));
    assert!(
        !html.contains("daemon page"),
        "Connect returned the daemon's HTML"
    );
    assert_eq!(
        pages.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the daemon was asked for its page-load cookie exactly once"
    );

    // A dead link's page opens on its notice, because Connect passes the state
    // the daemon rendered instead of always serving the active page.
    *page_state.lock().expect("page state") = "expired".to_string();
    let dead = client
        .get(format!("{base}/guest/{machine_id}/{token}"))
        .send()
        .await
        .expect("expired page");
    assert_eq!(dead.status(), StatusCode::OK);
    let dead_html = dead.text().await.expect("expired html");
    assert!(
        dead_html.contains(r#"data-state="expired""#),
        "Connect served the active state for an expired link"
    );
    assert!(
        !dead_html.contains("daemon page"),
        "Connect returned the daemon's HTML"
    );
    // The rest of the live flow still works: the page's state only changes
    // what the browser starts on, not the relayed routes.
    *page_state.lock().expect("page state") = "active".to_string();

    // The page-load cookie must reach the browser on the public path and come
    // back on both state reads. Before the cookie-path fix the jar dropped it,
    // so the daemon answered "unbound" every time.
    let first: serde_json::Value = client
        .get(format!("{base}/guest/{machine_id}/{token}/state"))
        .send()
        .await
        .expect("first state")
        .json()
        .await
        .expect("first body");
    assert_eq!(
        first["state"], "active",
        "the page-load cookie did not survive the relay path"
    );
    let second: serde_json::Value = client
        .get(format!("{base}/guest/{machine_id}/{token}/state"))
        .send()
        .await
        .expect("second state")
        .json()
        .await
        .expect("second body");
    assert_eq!(
        second["state"], "active",
        "the browser did not present its binding cookie"
    );

    // The link is bound to this browser now.
    link_bound.store(true, std::sync::atomic::Ordering::Relaxed);

    // A reload forwards the browser's binding cookie to the daemon's page, so
    // the bound browser starts on its own state instead of "unbound".
    let reload = client
        .get(format!("{base}/guest/{machine_id}/{token}"))
        .send()
        .await
        .expect("reload page");
    assert_eq!(reload.status(), StatusCode::OK);
    let reload_html = reload.text().await.expect("reload html");
    assert!(
        reload_html.contains(r#"data-state="active""#),
        "a bound browser reloaded to: {reload_html}"
    );

    // A fresh browser on a bound link is not the browser it was claimed by.
    let fresh = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("fresh browser");
    let fresh_page = fresh
        .get(format!("{base}/guest/{machine_id}/{token}"))
        .send()
        .await
        .expect("fresh page");
    assert_eq!(fresh_page.status(), StatusCode::OK);
    let fresh_html = fresh_page.text().await.expect("fresh html");
    assert!(
        fresh_html.contains(r#"data-state="unbound""#),
        "a fresh browser on a bound link saw: {fresh_html}"
    );

    // A stopped or replaced link answers 410 and opens on its revoked notice.
    *page_state.lock().expect("page state") = "revoked".to_string();
    let stopped = client
        .get(format!("{base}/guest/{machine_id}/{token}"))
        .send()
        .await
        .expect("stopped page");
    assert_eq!(stopped.status(), StatusCode::OK);
    let stopped_html = stopped.text().await.expect("stopped html");
    assert!(
        stopped_html.contains(r#"data-state="revoked""#),
        "a stopped link did not open revoked: {stopped_html}"
    );
    *page_state.lock().expect("page state") = "active".to_string();

    // A full 10 MB upload crosses in bounded frames and arrives whole.
    let big = vec![b'a'; 10 * 1024 * 1024];
    let upload = client
        .post(format!("{base}/guest/{machine_id}/{token}/messages"))
        .header("content-type", "application/json")
        .body(big)
        .send()
        .await
        .expect("upload");
    assert_eq!(upload.status(), StatusCode::ACCEPTED);
    let received: serde_json::Value = upload.json().await.expect("upload body");
    assert_eq!(received["received"], 10 * 1024 * 1024);

    // An exchange over the limit is refused before it reaches the socket, and
    // the daemon's session still answers the next request.
    let oversized = vec![b'a'; rein_protocol::GUEST_MAX_EXCHANGE_BYTES + 1024];
    let refused = client
        .post(format!("{base}/guest/{machine_id}/{token}/messages"))
        .header("content-type", "application/json")
        .body(oversized)
        .send()
        .await
        .expect("oversized upload");
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let after = client
        .get(format!("{base}/guest/{machine_id}/{token}/state"))
        .send()
        .await
        .expect("state after refusal");
    assert_eq!(after.status(), StatusCode::OK);

    server.abort();
    fake.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn push_devices_register_rotate_and_leave_with_the_session() {
    // FCM configured but no APNs key: `configured` (any platform) and
    // `platform_configured` (this phone's platform) must be able to disagree.
    let state = test_state_with(|config| {
        config.fcm_service_account = Some(
            serde_json::json!({
                "project_id": "demo",
                "client_email": "relay@demo.iam.gserviceaccount.example",
                "private_key": "test-key-material",
            })
            .to_string(),
        );
    })
    .await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let other = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let token_one = random_b64(32);
    let token_two = random_b64(32);

    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/push/status", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["devices"], 0);
    assert_eq!(
        body["registered"], false,
        "an unregistered phone must not claim a registration"
    );
    assert_eq!(
        body["configured"], true,
        "this relay has an FCM account, so Android alerts are on"
    );

    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_one,
                "package_name": "dev.spwnd.rein",
                "app_version": "1.0.1",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/push/status", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["configured"], true);
    assert_eq!(
        body["platform_configured"], true,
        "an Android phone is served by the configured FCM sender"
    );
    assert_eq!(body["devices"], 1);
    assert_eq!(
        body["registered"], true,
        "the phone's own registration must be reported"
    );

    // Rotation replaces the old token instead of adding a row.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_two,
                "package_name": "dev.spwnd.rein",
                "app_version": "1.0.2",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT token, app_version FROM push_devices WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(phone.user.id)
    .fetch_all(state.store.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, token_two);
    assert_eq!(rows[0].1, "1.0.2");

    // The row records the platform so Connect can choose the right sender.
    // An iOS token has to look like an APNs one, so a stray FCM token is
    // refused instead of stored and retried forever.
    let token_three = apns_device_token();
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": "not-an-apns-token",
                "platform": "ios",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "push_token_invalid");
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_three,
                "platform": "ios",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let platform: String =
        sqlx::query_scalar("SELECT platform FROM push_devices WHERE user_id = $1")
            .bind(phone.user.id)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_eq!(platform, "ios");
    // A 2.0 iPhone names its bundle id, which is its APNs topic; an app the
    // relay does not serve is refused, since none of its alerts would arrive
    // (ADR-066).
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_three,
                "platform": "ios",
                "package_name": "com.example.other",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "push_app_unknown");
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_three,
                "platform": "ios",
                "package_name": "dev.spwnd.rein",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/push/status", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["configured"], true,
        "the relay still has an FCM account for other phones"
    );
    assert_eq!(
        body["platform_configured"], false,
        "this relay has no APNs key, so an iPhone must not be told alerts will arrive"
    );

    // A platform Connect does not know is refused rather than stored.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_three,
                "platform": "watchos",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "push_platform_invalid");
    let platform: String =
        sqlx::query_scalar("SELECT platform FROM push_devices WHERE user_id = $1")
            .bind(phone.user.id)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_eq!(platform, "ios", "a refused registration changed the row");

    // A device can only register itself, and only remove itself.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&other),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": random_b64(32),
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "push_device_forbidden");
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/push/devices/{}", phone.device.id),
            Some(&other),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "push_device_forbidden");

    // The phone removes its own registration.
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/push/devices/{}", phone.device.id),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM push_devices WHERE user_id = $1")
        .bind(phone.user.id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, 0, "the phone's own delete left its token behind");

    // Register again so sign-out has a row to clear.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&phone),
            Some(serde_json::json!({
                "device_id": phone.device.id.to_string(),
                "token": token_two,
                "package_name": "dev.spwnd.rein",
                "app_version": "1.0.2",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // Signing out removes the registration as well as the session.
    let (status, _) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/logout",
            Some(&phone),
            Some(serde_json::json!({"refresh_token": phone.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM push_devices WHERE user_id = $1")
        .bind(phone.user.id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, 0, "sign-out left a deliverable token");

    // The delivered baseline is keyed by the transition, not only the state:
    // a reply of one frame is dropped, while a later completion or approval in
    // the same state alerts again.
    let thread = rein_protocol::ThreadId::new_uuid_v7();
    assert!(
        state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "completed", "turn-1")
            .await
            .unwrap()
    );
    assert!(
        !state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "completed", "turn-1")
            .await
            .unwrap(),
        "a replay of the same frame was claimed twice"
    );
    assert!(
        state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "completed", "turn-2")
            .await
            .unwrap(),
        "a later completion in the same state never alerted"
    );
    assert!(
        state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "approval", "approval-1")
            .await
            .unwrap()
    );
    assert!(
        !state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "approval", "approval-1")
            .await
            .unwrap(),
        "a replay of the same approval was claimed twice"
    );
    assert!(
        state
            .store
            .claim_push_thread_state(phone.user.id, thread.as_str(), "approval", "approval-2")
            .await
            .unwrap(),
        "a later approval in the same state never alerted"
    );

    // Account deletion cascades to every device row.
    send(
        &state,
        request(
            Method::PUT,
            "/v1/push/devices",
            Some(&other),
            Some(serde_json::json!({
                "device_id": other.device.id.to_string(),
                "token": random_b64(32),
            })),
        ),
    )
    .await;
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(other.user.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let leftover: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM push_devices WHERE user_id = $1")
        .bind(other.user.id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(leftover, 0, "deleting the account left device rows");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_revoked_phone_loses_its_push_rows() {
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "revoked-phone-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.1"),
            true,
            false,
        )
        .await
        .expect("register");
    assert_eq!(
        state.store.push_devices(phone.user.id).await.unwrap().len(),
        1
    );

    // Defence in depth: even a row that survives revocation is not deliverable.
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(phone.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    assert!(
        state
            .store
            .push_devices(phone.user.id)
            .await
            .unwrap()
            .is_empty(),
        "a revoked device was still returned as a push target"
    );
    sqlx::query("UPDATE devices SET revoked_at = NULL WHERE id = $1")
        .bind(phone.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();

    // Revoking through the API deletes the registration in the same
    // transaction, so the lost phone stops receiving titles at once.
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", phone.device.id),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM push_devices WHERE user_id = $1")
        .bind(phone.user.id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0, "revoking a device left its push row behind");
}

/// A device registration for `seed`, as a client sends it to sign-in start.
fn registration_json(seed: &[u8; 32], kind: ConnectDeviceKind) -> serde_json::Value {
    let proof = SigningKey::from_bytes(seed).verifying_key();
    serde_json::json!({
        "name": format!("{} device", kind.as_str()),
        "kind": kind.as_str(),
        "proof_public_key": b64(proof.as_bytes()),
        "noise_static_public_key": b64(&random_bytes(32)),
        "platform": "linux",
    })
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_revoked_key_is_refused_at_start_and_a_fresh_key_signs_in() {
    // The provider is never reached for a revoked key, so its issuer only has
    // to exist in configuration. A mock that answers nothing stands in for it.
    let idp = MockServer::start().await;
    let issuer = idp.uri();
    let state = test_state_with(|config| {
        config.providers.push(rein_connect::config::ProviderConfig {
            id: "test".to_string(),
            display_name: "Test".to_string(),
            issuer: issuer.clone(),
            client_id: "rein-test".to_string(),
            client_secret: None,
            scopes: vec!["openid".to_string()],
            redirect_uris: vec!["rein://callback".to_string()],
            device_grant: true,
        });
    })
    .await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;

    // Before revocation the key passes the start check and the request goes
    // on to the provider.
    assert!(
        !state
            .store
            .proof_key_revoked(&phone.device.proof_public_key)
            .await
            .unwrap()
    );

    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", phone.device.id),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        state
            .store
            .proof_key_revoked(&phone.device.proof_public_key)
            .await
            .unwrap()
    );

    // The revoked device's own token and refresh token name the cause, so the
    // client knows to replace its key rather than retry with it.
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": phone.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");

    let revoked = registration_json(&phone.seed, ConnectDeviceKind::Mobile);
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/test/start",
            None,
            Some(serde_json::json!({"redirect_uri": "rein://callback", "device": revoked})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
    assert!(
        !body.to_string().contains(&phone.device.id.to_string())
            && !body.to_string().contains(&phone.user.id.to_string()),
        "the refusal must not name the device or account: {body}"
    );

    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/device/start",
            None,
            Some(serde_json::json!({"provider": "test", "device": revoked})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");

    // A fresh key is not refused at start; it goes on to the provider, which
    // this mock does not answer, so the failure is anything but a refusal.
    let fresh_seed: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
    let fresh = registration_json(&fresh_seed, ConnectDeviceKind::Mobile);
    let (_, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/test/start",
            None,
            Some(serde_json::json!({"redirect_uri": "rein://callback", "device": fresh})),
        ),
    )
    .await;
    assert_ne!(body["code"], "device_revoked", "{body}");

    // The same account completes sign-in with the fresh key: a new device row,
    // never the revoked one.
    let fresh_proof = SigningKey::from_bytes(&fresh_seed)
        .verifying_key()
        .as_bytes()
        .to_vec();
    let (user, device) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            &subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Integration Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Mobile,
                name: "replacement".to_string(),
                proof_public_key: fresh_proof,
                noise_static_public_key: Some(random_bytes(32)),
                platform: Some("linux".to_string()),
                machine_name: None,
            },
        )
        .await
        .expect("a fresh key signs in after revocation");
    assert_eq!(user.id, phone.user.id);
    assert_ne!(device.id, phone.device.id);
    assert!(device.revoked_at.is_none());

    // The revoked key is still refused at completion, the backstop.
    let error = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            &subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Integration Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Mobile,
                name: "revoked".to_string(),
                proof_public_key: phone.device.proof_public_key.clone(),
                noise_static_public_key: Some(random_bytes(32)),
                platform: Some("linux".to_string()),
                machine_name: None,
            },
        )
        .await
        .expect_err("a revoked key never comes back");
    assert_eq!(error.status(), StatusCode::FORBIDDEN);
    assert_eq!(error.body().code, "device_revoked");
}

/// A service account generated for one test; it is never written to disk or
/// committed.
/// A 64-character hex APNs device token, generated for each test.
fn apns_device_token() -> String {
    random_bytes(32)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn service_account(server: &MockServer, project: &str) -> String {
    let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).expect("generate RSA key");
    let pem = key.to_pkcs8_pem(LineEnding::LF).expect("encode PKCS#8 PEM");
    serde_json::json!({
        "project_id": project,
        "client_email": format!("relay@{project}.iam.gserviceaccount.example"),
        "private_key": pem.as_str(),
        "token_uri": format!("{}/token", server.uri()),
    })
    .to_string()
}

fn alert_activity(
    thread: &rein_protocol::ThreadId,
    state: rein_protocol::AgentAlertState,
    at: chrono::DateTime<Utc>,
    transition: &str,
) -> rein_protocol::AgentActivity {
    rein_protocol::AgentActivity {
        thread_id: thread.clone(),
        thread_title: format!("Thread {}", transition),
        project_name: "rein".to_string(),
        state,
        at,
        transition: transition.to_string(),
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn alert_service_drops_stale_completions_groups_and_deletes_a_dead_token() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .and(body_string_contains("kept-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .and(body_string_contains("gone-token"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": {
                "status": "NOT_FOUND",
                "details": [{
                    "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                    "errorCode": "UNREGISTERED"
                }]
            }
        })))
        .mount(&server)
        .await;

    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let kept = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let gone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    assert_eq!(kept.user.id, gone.user.id, "one account, two phones");
    state
        .store
        .register_push_device(
            kept.user.id,
            &kept.device.id.to_string(),
            "kept-token",
            "android",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register kept phone");
    state
        .store
        .register_push_device(
            kept.user.id,
            &gone.device.id.to_string(),
            "gone-token",
            "android",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register gone phone");

    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    let fcm = Arc::new(FcmClient::new(&config, reqwest::Client::new()));
    let apns = Arc::new(rein_connect::apns::ApnsClient::disabled(
        reqwest::Client::new(),
    ));
    let service = Arc::new(
        AlertService::new(
            state.store.clone(),
            fcm,
            apns,
            Duration::from_millis(100),
            Duration::from_secs(120),
        )
        .manual_flush(),
    );

    // A completion older than the cutoff is recorded but never sent.
    let stale = ThreadId::new_uuid_v7();
    service
        .ingest(
            kept.user.id,
            alert_activity(
                &stale,
                AgentAlertState::Completed,
                Utc::now() - chrono::Duration::minutes(10),
                "stale",
            ),
        )
        .await;
    service.flush(kept.user.id).await;

    // Two completions inside the window become one grouped alert. The window
    // is drained by hand: with a timer, a slow database write could let it
    // expire between the two ingests and send two single alerts instead.
    let first = ThreadId::new_uuid_v7();
    let second = ThreadId::new_uuid_v7();
    service
        .ingest(
            kept.user.id,
            alert_activity(&first, AgentAlertState::Completed, Utc::now(), "first"),
        )
        .await;
    service
        .ingest(
            kept.user.id,
            alert_activity(&second, AgentAlertState::Completed, Utc::now(), "second"),
        )
        .await;
    service.flush(kept.user.id).await;

    let sends: Vec<wiremock::Request> = server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .collect();
    assert_eq!(
        sends.len(),
        2,
        "one grouped alert per phone, and nothing for the stale completion"
    );
    for request in &sends {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
        assert_eq!(body["message"]["data"]["count"], "2");
        assert_eq!(body["message"]["data"]["state"], "completed");
    }

    // The token FCM reported as UNREGISTERED is removed; the live one stays.
    assert!(
        state
            .store
            .push_device(kept.user.id, &gone.device.id.to_string())
            .await
            .unwrap()
            .is_none(),
        "an unregistered token was kept"
    );
    assert!(
        state
            .store
            .push_device(kept.user.id, &kept.device.id.to_string())
            .await
            .unwrap()
            .is_some()
    );
}

/// The production path: `ingest` starts the window timer, and the timer sends.
///
/// The grouping tests drain their window by hand so a slow database write
/// cannot split it. This one keeps the default timer and ingests a single
/// transition, which has nothing to straddle a window with, then waits for the
/// send the timer must make. Without it, a relay whose timer never fired
/// would pass every other test.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_window_timer_sends_an_ingested_alert() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;

    let state = test_state().await;
    let phone = actor_with_subject(
        &state,
        ConnectDeviceKind::Mobile,
        None,
        &Uuid::now_v7().to_string(),
    )
    .await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "timer-token",
            "android",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register phone");

    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    let service = Arc::new(AlertService::new(
        state.store.clone(),
        Arc::new(FcmClient::new(&config, reqwest::Client::new())),
        Arc::new(rein_connect::apns::ApnsClient::disabled(
            reqwest::Client::new(),
        )),
        Duration::from_millis(100),
        Duration::from_secs(120),
    ));

    let thread = ThreadId::new_uuid_v7();
    service
        .ingest(
            phone.user.id,
            alert_activity(&thread, AgentAlertState::Completed, Utc::now(), "timer"),
        )
        .await;

    // Nothing drains the window here: only the timer `ingest` started can.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let sends = loop {
        let sends = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path().ends_with("messages:send"))
            .count();
        if sends > 0 || std::time::Instant::now() >= deadline {
            break sends;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(sends, 1, "the window timer never sent the ingested alert");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_working_update_is_deduped_and_goes_to_android_only() {
    use p256::ecdsa::SigningKey;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;

    let key = SigningKey::random(&mut rand_core::OsRng);
    let pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .expect("encode PKCS#8 PEM")
        .to_string();
    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        apns_key: Some(pem),
        apns_key_id: Some("KEYID12345".to_string()),
        apns_team_id: Some("TEAM123456".to_string()),
        apns_url: server.uri(),
        apns_topic: "dev.spwnd.rein".to_string(),
        ..Config::default()
    };
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let iphone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let old_android = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    assert_eq!(android.user.id, iphone.user.id, "one account, two phones");
    assert_eq!(
        android.user.id, old_android.user.id,
        "one account, three phones"
    );
    state
        .store
        .register_push_device(
            android.user.id,
            &android.device.id.to_string(),
            "android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.2"),
            true,
            false,
        )
        .await
        .expect("register the Android phone");
    // A build from before Live Updates would show "Working" as an alert.
    state
        .store
        .register_push_device(
            old_android.user.id,
            &old_android.device.id.to_string(),
            "old-android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.1"),
            true,
            false,
        )
        .await
        .expect("register the older Android phone");
    state
        .store
        .register_push_device(
            iphone.user.id,
            &iphone.device.id.to_string(),
            &apns_device_token(),
            "ios",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register the iPhone");

    let service = Arc::new(AlertService::new(
        state.store.clone(),
        Arc::new(FcmClient::new(&config, reqwest::Client::new())),
        Arc::new(rein_connect::apns::ApnsClient::new(
            &config,
            reqwest::Client::new(),
        )),
        Duration::from_millis(100),
        Duration::from_secs(120),
    ));
    let thread = ThreadId::new_uuid_v7();
    let working = alert_activity(&thread, AgentAlertState::Working, Utc::now(), "turn-1");
    // The same transition delivered twice is one update, not two.
    service.ingest(android.user.id, working.clone()).await;
    service.ingest(android.user.id, working).await;
    // A later turn start is its own transition and updates the phone again.
    service
        .ingest(
            android.user.id,
            alert_activity(&thread, AgentAlertState::Working, Utc::now(), "turn-2"),
        )
        .await;
    // `ingest` only queues; wait for the account's queue to drain.
    service.flush(android.user.id).await;

    let requests = server.received_requests().await.expect("requests");
    let fcm: Vec<&wiremock::Request> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .collect();
    let apns: Vec<&wiremock::Request> = requests
        .iter()
        .filter(|request| request.url.path().starts_with("/3/device/"))
        .collect();
    assert_eq!(
        fcm.len(),
        2,
        "the replayed working frame was delivered twice"
    );
    assert!(
        apns.is_empty(),
        "a working frame became an iPhone alert for a turn that did not end"
    );
    for request in &fcm {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("FCM payload");
        assert_eq!(
            body["message"]["token"], "android-fcm-token",
            "an app without Live Updates was sent a working frame"
        );
    }

    let body: serde_json::Value = serde_json::from_slice(&fcm[0].body).expect("FCM payload");
    let data = body["message"]["data"].as_object().expect("data object");
    let mut keys: Vec<&str> = data.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "at",
            "body",
            "count",
            // Sent beside `rein_alert` for a 1.x phone app (ADR-066).
            "h4rn_alert",
            "project",
            "rein_alert",
            "state",
            "thread_id",
            "thread_title",
            "title"
        ],
        "an undocumented field reached the phone"
    );
    assert_eq!(data["state"], "working");
    assert_eq!(data["project"], "rein");
    assert_eq!(data["thread_id"], thread.to_string());
    assert_eq!(data["count"], "1");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_queued_turn_start_arrives_after_the_previous_turns_finish() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.2"),
            true,
            false,
        )
        .await
        .expect("register the Android phone");
    let service = Arc::new(AlertService::new(
        state.store.clone(),
        Arc::new(FcmClient::new(&config, reqwest::Client::new())),
        Arc::new(rein_connect::apns::ApnsClient::new(
            &config,
            reqwest::Client::new(),
        )),
        Duration::from_millis(200),
        Duration::from_secs(120),
    ));
    let thread = ThreadId::new_uuid_v7();
    // A queued message is promoted: the first turn's finish and the second
    // turn's start reach Connect back to back.
    service
        .ingest(
            phone.user.id,
            alert_activity(
                &thread,
                AgentAlertState::Completed,
                Utc::now(),
                "turn-1-done",
            ),
        )
        .await;
    service
        .ingest(
            phone.user.id,
            alert_activity(
                &thread,
                AgentAlertState::Working,
                Utc::now(),
                "turn-2-start",
            ),
        )
        .await;
    // Let the group window pass so a deferred finish would have gone out.
    tokio::time::sleep(Duration::from_millis(600)).await;

    let requests = server.received_requests().await.expect("requests");
    let states: Vec<String> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .map(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("FCM payload");
            assert_eq!(body["message"]["data"]["thread_id"], thread.to_string());
            body["message"]["data"]["state"]
                .as_str()
                .expect("state")
                .to_string()
        })
        .collect();
    assert_eq!(
        states,
        vec!["completed".to_string(), "working".to_string()],
        "the earlier finish replaced the running turn's Live Update"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_slow_push_provider_never_holds_up_ingest() {
    use rein_protocol::{AgentAlertState, ThreadId};

    const FCM_DELAY: Duration = Duration::from_secs(3);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"name": "x"}))
                .set_delay(FCM_DELAY),
        )
        .mount(&server)
        .await;
    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.2"),
            true,
            false,
        )
        .await
        .expect("register the Android phone");
    let service = Arc::new(AlertService::new(
        state.store.clone(),
        Arc::new(FcmClient::new(&config, reqwest::Client::new())),
        Arc::new(rein_connect::apns::ApnsClient::disabled(
            reqwest::Client::new(),
        )),
        Duration::from_millis(50),
        Duration::from_secs(120),
    ));
    let finished = ThreadId::new_uuid_v7();
    let started = ThreadId::new_uuid_v7();

    // One thread finishes; its group window passes and the flush is now
    // waiting on the slow provider.
    service
        .ingest(
            phone.user.id,
            alert_activity(&finished, AgentAlertState::Completed, Utc::now(), "done"),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        service.delivery_in_flight(phone.user.id),
        "the finish should still be on its way to FCM"
    );

    // Another thread starts a turn while that send is in flight. The relay's
    // read loop awaits `ingest`, so it must come back without waiting for FCM.
    let begun = std::time::Instant::now();
    service
        .ingest(
            phone.user.id,
            alert_activity(&started, AgentAlertState::Working, Utc::now(), "start"),
        )
        .await;
    let took = begun.elapsed();
    assert!(
        took < Duration::from_millis(500),
        "ingest waited {took:?} for a push provider; the relay loop stalls with it"
    );

    // Both still arrive, in the order Connect saw them.
    service.flush(phone.user.id).await;
    let requests = server.received_requests().await.expect("requests");
    let states: Vec<String> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .map(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("FCM payload");
            body["message"]["data"]["state"]
                .as_str()
                .expect("state")
                .to_string()
        })
        .collect();
    assert_eq!(states, vec!["completed".to_string(), "working".to_string()]);

    // An idle account keeps no worker behind.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while service.delivery_in_flight(phone.user.id) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !service.delivery_in_flight(phone.user.id),
        "an idle account's delivery worker was left in the map"
    );
}

/// An alert service for one Android phone whose FCM answers each send only
/// after `fcm_delay`, so deliveries back up behind it.
async fn slow_android_alerts(
    fcm_delay: Duration,
    window: Duration,
    manual_flush: bool,
) -> (MockServer, AppState, Uuid, Arc<AlertService>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"name": "x"}))
                .set_delay(fcm_delay),
        )
        .mount(&server)
        .await;
    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            Some("1.0.2"),
            true,
            false,
        )
        .await
        .expect("register the Android phone");
    let service = AlertService::new(
        state.store.clone(),
        Arc::new(FcmClient::new(&config, reqwest::Client::new())),
        Arc::new(rein_connect::apns::ApnsClient::disabled(
            reqwest::Client::new(),
        )),
        window,
        Duration::from_secs(120),
    );
    let service = Arc::new(if manual_flush {
        service.manual_flush()
    } else {
        service
    });
    (server, state, phone.user.id, service)
}

/// What FCM received, in order, as `<name>:<state>` with each thread named.
async fn fcm_sends(server: &MockServer, names: &[(&rein_protocol::ThreadId, &str)]) -> Vec<String> {
    let requests = server.received_requests().await.expect("requests");
    requests
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .map(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("FCM payload");
            let data = &body["message"]["data"];
            let thread = data["thread_id"].as_str().expect("thread_id");
            let name = names
                .iter()
                .find(|(id, _)| id.to_string() == thread)
                .map_or("group", |(_, name)| *name);
            format!("{name}:{}", data["state"].as_str().expect("state"))
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_finish_after_a_turn_start_never_overtakes_it_behind_a_slow_provider() {
    use rein_protocol::{AgentAlertState, ThreadId};

    // The window is closed by hand, so the turn's finish is still collecting
    // when the turn-start update reaches the front of the queue.
    let (server, _state, user, service) =
        slow_android_alerts(Duration::from_millis(1500), Duration::from_secs(60), true).await;
    let first = ThreadId::new_uuid_v7();
    let busy = ThreadId::new_uuid_v7();

    // One thread finishes and its flush is now waiting on the slow provider.
    service
        .ingest(
            user,
            alert_activity(&first, AgentAlertState::Completed, Utc::now(), "a-done"),
        )
        .await;
    let in_flight = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.flush(user).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        service.delivery_in_flight(user),
        "the first finish should still be on its way to FCM"
    );

    // Another thread starts a turn and finishes it while that send is in
    // flight.
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Working, Utc::now(), "b-start"),
        )
        .await;
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Completed, Utc::now(), "b-done"),
        )
        .await;
    // Let the first send finish and the turn-start update begin before the
    // finish's own window closes.
    in_flight.await.expect("the first flush");
    tokio::time::sleep(Duration::from_millis(300)).await;
    service.flush(user).await;

    assert_eq!(
        fcm_sends(&server, &[(&first, "A"), (&busy, "B")]).await,
        vec![
            "A:completed".to_string(),
            "B:working".to_string(),
            "B:completed".to_string(),
        ],
        "a finish Connect saw after its turn start was sent ahead of it"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_queued_flush_never_carries_a_finish_seen_after_a_turn_start() {
    use rein_protocol::{AgentAlertState, ThreadId};

    // Every window is closed by hand, so nothing but the explicit flushes
    // below can queue a group.
    let (server, _state, user, service) =
        slow_android_alerts(Duration::from_millis(1500), Duration::from_secs(60), true).await;
    let first = ThreadId::new_uuid_v7();
    let second = ThreadId::new_uuid_v7();
    let busy = ThreadId::new_uuid_v7();

    // One thread finishes and its flush is now waiting on the slow provider.
    service
        .ingest(
            user,
            alert_activity(&first, AgentAlertState::Completed, Utc::now(), "a-done"),
        )
        .await;
    let first_flush = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.flush(user).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        service.delivery_in_flight(user),
        "the first finish should still be on its way to FCM"
    );

    // Another finish is queued behind that send.
    service
        .ingest(
            user,
            alert_activity(&second, AgentAlertState::Completed, Utc::now(), "c-done"),
        )
        .await;
    let second_flush = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.flush(user).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !second_flush.is_finished(),
        "the second flush should still be queued behind the first send"
    );

    // A third thread starts a turn and finishes it while both are queued. The
    // queued flush must not take the finish along when it runs.
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Working, Utc::now(), "b-start"),
        )
        .await;
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Completed, Utc::now(), "b-done"),
        )
        .await;
    // Both queued flushes finish before B's finish is drained, so a flush job
    // that also took what was collecting when it ran would send B's finish
    // ahead of `B:working`.
    first_flush.await.expect("the first flush");
    second_flush.await.expect("the second flush");
    service.flush(user).await;

    assert_eq!(
        fcm_sends(&server, &[(&first, "A"), (&second, "C"), (&busy, "B")]).await,
        vec![
            "A:completed".to_string(),
            "C:completed".to_string(),
            "B:working".to_string(),
            "B:completed".to_string(),
        ],
        "a finish Connect saw after its turn start was sent ahead of it"
    );
}

/// A turn start takes its thread's collecting group, but that group's window
/// timer keeps running. It must not send the account's next group early: that
/// would split one burst of finishes into one alert per thread.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_taken_groups_timer_never_splits_the_next_group() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let (server, _state, user, service) =
        slow_android_alerts(Duration::ZERO, Duration::from_secs(1), false).await;
    let busy = ThreadId::new_uuid_v7();
    let third = ThreadId::new_uuid_v7();
    let fourth = ThreadId::new_uuid_v7();
    let start = tokio::time::Instant::now();

    // B finishes, starting a 1 s window, then starts its next turn, which
    // takes that group out early.
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Completed, Utc::now(), "b-done"),
        )
        .await;
    tokio::time::sleep_until(start + Duration::from_millis(200)).await;
    service
        .ingest(
            user,
            alert_activity(&busy, AgentAlertState::Working, Utc::now(), "b-start"),
        )
        .await;
    // C and D finish half a second apart, inside one window that starts with
    // C; B's old timer fires between them.
    tokio::time::sleep_until(start + Duration::from_millis(600)).await;
    service
        .ingest(
            user,
            alert_activity(&third, AgentAlertState::Completed, Utc::now(), "c-done"),
        )
        .await;
    tokio::time::sleep_until(start + Duration::from_millis(1100)).await;
    service
        .ingest(
            user,
            alert_activity(&fourth, AgentAlertState::Completed, Utc::now(), "d-done"),
        )
        .await;
    // Past every window either version could have started, then drain.
    tokio::time::sleep_until(start + Duration::from_millis(2600)).await;
    service.flush(user).await;

    assert_eq!(
        fcm_sends(&server, &[(&busy, "B"), (&third, "C"), (&fourth, "D")]).await,
        vec![
            "B:completed".to_string(),
            "B:working".to_string(),
            "group:completed".to_string(),
        ],
        "a taken group's timer split the next burst"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_alert_goes_to_each_phones_own_transport() {
    use p256::ecdsa::SigningKey;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .and(body_string_contains("android-fcm-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let ios_token = apns_device_token();
    Mock::given(method("POST"))
        .and(path(format!("/3/device/{ios_token}")))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let key = SigningKey::random(&mut rand_core::OsRng);
    let pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .expect("encode PKCS#8 PEM")
        .to_string();
    let config = Config {
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        apns_key: Some(pem),
        apns_key_id: Some("KEYID12345".to_string()),
        apns_team_id: Some("TEAM123456".to_string()),
        apns_url: server.uri(),
        apns_topic: "dev.spwnd.rein".to_string(),
        ..Config::default()
    };
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let iphone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    assert_eq!(android.user.id, iphone.user.id, "one account, two phones");
    state
        .store
        .register_push_device(
            android.user.id,
            &android.device.id.to_string(),
            "android-fcm-token",
            "android",
            Some("dev.spwnd.rein"),
            None,
            true,
            false,
        )
        .await
        .expect("register the Android phone");
    state
        .store
        .register_push_device(
            iphone.user.id,
            &iphone.device.id.to_string(),
            &ios_token,
            "ios",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register the iPhone");

    // Drained by hand: a window timer could fire between the ingest and the
    // flush below, leaving the flush nothing to send and the assertion no
    // requests yet.
    let service = Arc::new(
        AlertService::new(
            state.store.clone(),
            Arc::new(FcmClient::new(&config, reqwest::Client::new())),
            Arc::new(rein_connect::apns::ApnsClient::new(
                &config,
                reqwest::Client::new(),
            )),
            Duration::from_millis(100),
            Duration::from_secs(120),
        )
        .manual_flush(),
    );
    let thread = ThreadId::new_uuid_v7();
    service
        .ingest(
            android.user.id,
            alert_activity(&thread, AgentAlertState::Approval, Utc::now(), "one"),
        )
        .await;
    service.flush(android.user.id).await;

    let requests = server.received_requests().await.expect("requests");
    let fcm: Vec<&wiremock::Request> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .collect();
    let apns: Vec<&wiremock::Request> = requests
        .iter()
        .filter(|request| request.url.path().starts_with("/3/device/"))
        .collect();
    assert_eq!(fcm.len(), 1, "the Android row must go to FCM once");
    assert_eq!(apns.len(), 1, "the iOS row must go to APNs once");
    assert_eq!(
        apns[0].url.path(),
        format!("/3/device/{ios_token}"),
        "the APNs request must address the iOS row's token"
    );

    // Each token crossed only its own transport: the APNs token never reached
    // Google, and the FCM token never reached Apple.
    let fcm_body = String::from_utf8_lossy(&fcm[0].body).to_string();
    assert!(fcm_body.contains("android-fcm-token"));
    assert!(
        !fcm_body.contains(&ios_token),
        "the iPhone's APNs token was sent to FCM"
    );
    assert!(
        !String::from_utf8_lossy(&apns[0].body).contains("android-fcm-token"),
        "the Android token was sent to APNs"
    );

    // Both shapes come from the same record.
    let apns_body: serde_json::Value = serde_json::from_slice(&apns[0].body).expect("APNs payload");
    assert_eq!(apns_body["thread_id"], thread.to_string());
    assert_eq!(apns_body["state"], "approval");
    assert_eq!(apns_body["aps"]["alert"]["title"], "Thread one");
    let fcm_body: serde_json::Value = serde_json::from_str(&fcm_body).expect("FCM payload");
    assert_eq!(fcm_body["message"]["data"]["thread_id"], thread.to_string());
    assert_eq!(fcm_body["message"]["data"]["state"], "approval");
}

#[tokio::test]
#[ignore]
async fn a_failed_guest_proxy_leaves_no_waiter_and_no_body() {
    use rein_protocol::RelayServerEvent;
    use rein_protocol::{GuestHttpChunk, GuestHttpRequest, GuestHttpResponse, RelayFrameKind};

    let token = "guest_token_for_the_failure_test";

    // A relay that cannot deliver the frame: the peer's queue is already gone.
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-failure-a")).await;
    let machine = state
        .store
        .machines(daemon.user.id, &std::collections::HashMap::new())
        .await
        .expect("machines")
        .into_iter()
        .find(|machine| machine.name == "guest-failure-a")
        .expect("the daemon's machine");
    let machine_id = Uuid::parse_str(&machine.id).expect("machine id");
    let (tx, rx) = rein_connect::relay::outbox(64 << 20, 4);
    drop(rx);
    let connection = Uuid::now_v7();
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: connection,
            announces_hello: false,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_string(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/guest/{machine_id}/{token}/state"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("delivery failure response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        state.relay.pending_guests().await,
        0,
        "a failed delivery kept its waiter"
    );

    // A daemon that starts a chunked answer and then never finishes: the
    // answer timeout must take the waiter and the half-arrived body with it.
    let state = test_state_with(|config| config.guest_answer_timeout_secs = 1).await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-failure-b")).await;
    let machine = state
        .store
        .machines(daemon.user.id, &std::collections::HashMap::new())
        .await
        .expect("machines")
        .into_iter()
        .find(|machine| machine.name == "guest-failure-b")
        .expect("the daemon's machine");
    let machine_id = Uuid::parse_str(&machine.id).expect("machine id");
    let (tx, mut rx) = rein_connect::relay::outbox(64 << 20, 8);
    let connection = Uuid::now_v7();
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: connection,
            announces_hello: false,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_string(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;
    let link = rein_connect::relay::DaemonLink {
        device_id: daemon.device.id,
        connection_id: connection,
    };
    let fake = {
        let relay = state.relay.clone();
        let device = link;
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let RelayServerEvent::Frame { frame } = event else {
                    continue;
                };
                if frame.kind != RelayFrameKind::GuestHttp {
                    continue;
                }
                let request: GuestHttpRequest =
                    serde_json::from_slice(&frame.payload).expect("request json");
                // A chunked answer that has started is never completed.
                let started = relay
                    .complete_guest(
                        device,
                        GuestHttpResponse {
                            request_id: request.request_id.clone(),
                            status: 200,
                            chunked: true,
                            headers: vec![(
                                "content-type".to_string(),
                                "application/json".to_string(),
                            )],
                            body: Vec::new(),
                            set_cookie: None,
                        },
                    )
                    .await;
                assert!(started);
                let chunk = relay
                    .complete_guest_chunk(
                        device,
                        GuestHttpChunk {
                            request_id: request.request_id,
                            seq: 0,
                            last: false,
                            body: b"{\"state\":\"active\"".to_vec(),
                        },
                    )
                    .await;
                assert!(chunk);
                break;
            }
        })
    };
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/guest/{machine_id}/{token}/state"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("timeout response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        state.relay.pending_guests().await,
        0,
        "a timed-out exchange kept its waiter"
    );
    assert_eq!(
        state.relay.pending_guest_bodies().await,
        0,
        "a timed-out exchange kept its half-arrived body"
    );
    fake.await.expect("fake daemon task");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_router_upload_waits_for_the_announced_admission() {
    use rein_protocol::{
        GuestHttpChunk, GuestHttpRequest, GuestHttpResponse, RelayFrameKind, RelayServerEvent,
    };

    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-admission")).await;
    let machine_id = daemon.device.machine_id.expect("the daemon owns a machine");
    let (tx, mut rx) = rein_connect::relay::outbox(64 << 20, 64);
    let connection = Uuid::now_v7();
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: connection,
            announces_hello: true,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_owned(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;

    let relay = state.relay.clone();
    let device = rein_connect::relay::DaemonLink {
        device_id: daemon.device.id,
        connection_id: connection,
    };
    let (report_tx, report_rx) = tokio::sync::oneshot::channel();
    let fake = tokio::spawn(async move {
        // Request one arrives before the hello: Connect must time it out and
        // cancel it. Request two is admitted after a short pause, which proves
        // no chunk crosses before the admission. Request three arrives after a
        // greeted hello but is never admitted: that must time out and cancel
        // too, which a hard-coded legacy branch behind the announced one cannot
        // do.
        let mut first = String::new();
        let mut second = String::new();
        let mut second_admitted = false;
        let mut chunk_before_admission = false;
        let mut cancelled_first = false;
        let mut body = Vec::new();
        let mut answered_second = false;
        let mut third_chunks = 0usize;
        let mut cancelled_third = false;
        while let Some(event) = rx.recv().await {
            let RelayServerEvent::Frame { frame } = event else {
                continue;
            };
            match frame.kind {
                RelayFrameKind::GuestHttp => {
                    let request: GuestHttpRequest =
                        serde_json::from_slice(&frame.payload).expect("guest request");
                    assert!(request.chunked, "a router upload was not chunked");
                    if first.is_empty() {
                        first = request.request_id;
                        continue;
                    }
                    if second.is_empty() {
                        second = request.request_id;
                        // Show that Connect waits for the admission; if it did
                        // not, a chunk would appear in this window.
                        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                        while let Ok(event) = rx.try_recv() {
                            if let RelayServerEvent::Frame { frame } = event
                                && frame.kind == RelayFrameKind::GuestHttpChunk
                            {
                                chunk_before_admission = true;
                            }
                        }
                        assert!(
                            relay.admit_guest(device, &second).await,
                            "the admission failed"
                        );
                        second_admitted = true;
                        continue;
                    }
                    // Request three: greeted, but this daemon never admits it.
                }
                RelayFrameKind::GuestHttpChunk => {
                    let chunk: GuestHttpChunk =
                        serde_json::from_slice(&frame.payload).expect("chunk");
                    if chunk.request_id == first {
                        // A relay that guessed the timeout streamed this body
                        // for an exchange it never admitted. Answer it so the
                        // test fails on the status instead of hanging.
                        cancelled_first = true;
                        relay
                            .complete_guest(
                                device,
                                GuestHttpResponse {
                                    request_id: chunk.request_id,
                                    status: 202,
                                    chunked: false,
                                    headers: Vec::new(),
                                    body: b"{}".to_vec(),
                                    set_cookie: None,
                                },
                            )
                            .await;
                        continue;
                    }
                    if chunk.request_id != second {
                        third_chunks += 1;
                        continue;
                    }
                    if !second_admitted {
                        chunk_before_admission = true;
                    }
                    body.extend_from_slice(&chunk.body);
                    if chunk.last && !answered_second {
                        answered_second = true;
                        relay
                            .complete_guest(
                                device,
                                GuestHttpResponse {
                                    request_id: chunk.request_id,
                                    status: 202,
                                    chunked: false,
                                    headers: vec![(
                                        "content-type".to_owned(),
                                        "application/json".to_owned(),
                                    )],
                                    body: format!("{{\"received\":{}}}", body.len()).into_bytes(),
                                    set_cookie: None,
                                },
                            )
                            .await;
                    }
                }
                RelayFrameKind::GuestHttpCancel => {
                    if let Ok(cancel) =
                        serde_json::from_slice::<rein_protocol::GuestHttpAdmission>(&frame.payload)
                    {
                        if cancel.request_id == first {
                            cancelled_first = true;
                        }
                        if !second.is_empty() && cancel.request_id != second {
                            cancelled_third = true;
                        }
                    }
                }
                _ => {}
            }
            if cancelled_third {
                // Give a wrong implementation's chunks a moment to arrive, so
                // "zero chunks" is a real observation, not a race.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                while let Ok(event) = rx.try_recv() {
                    if let RelayServerEvent::Frame { frame } = event
                        && frame.kind == RelayFrameKind::GuestHttpChunk
                    {
                        let chunk: GuestHttpChunk =
                            serde_json::from_slice(&frame.payload).expect("chunk");
                        if !second.is_empty() && chunk.request_id != second {
                            third_chunks += 1;
                        }
                    }
                }
                let _ = report_tx.send((
                    chunk_before_admission,
                    cancelled_first,
                    body.len(),
                    third_chunks,
                    cancelled_third,
                ));
                return;
            }
        }
    });

    // A real router request, so `guest_proxy_exchange` negotiates the hello
    // itself instead of a test passing its result in.
    let post = |body: Vec<u8>| {
        Request::builder()
            .method(Method::POST)
            .uri(format!(
                "/guest/{machine_id}/guest_token_for_router_test/messages"
            ))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    };

    // A connection that promised a hello but has not sent one is unknown:
    // the handler fails closed and sends no body, rather than treating the
    // silence as an older daemon.
    let (status, body) = send(&state, post(vec![b'a'; 64 * 1024])).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "guest_negotiating");

    // The hello arrives after the grace. The next upload is admitted and
    // streams to the daemon; the earlier request left nothing to stream to.
    state
        .relay
        .announce(
            daemon.device.id,
            connection,
            rein_protocol::RelayHello {
                features: vec![rein_protocol::RELAY_FEATURE_GUEST_ADMISSION.to_owned()],
            },
        )
        .await;
    let upload = vec![b'a'; 128 * 1024];
    let (status, body) = send(&state, post(upload.clone())).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["received"], upload.len());

    // A greeted connection that stays unadmitted past the deadline is an
    // error too. A branch that hard-coded the announced path to the legacy
    // one would stream this body and answer 202 (or hang on the daemon).
    let (status, body) = send(&state, post(vec![b'b'; 64 * 1024])).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "guest_admission_timeout");

    let (early, cancelled, received, third_chunks, cancelled_third) =
        report_rx.await.expect("the daemon never answered");
    assert!(!early, "a chunk crossed before the admission");
    assert!(cancelled, "Connect never cancelled the timed-out admission");
    assert_eq!(received, upload.len());
    assert_eq!(
        third_chunks, 0,
        "a greeted, unadmitted upload streamed its body"
    );
    assert!(
        cancelled_third,
        "Connect never cancelled the greeted upload it timed out"
    );
    fake.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_cancelled_page_fetch_leaves_no_waiter() {
    use rein_protocol::{RelayFrameKind, RelayServerEvent};

    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-page-cancel")).await;
    let machine = state
        .store
        .machines(daemon.user.id, &std::collections::HashMap::new())
        .await
        .expect("machines")
        .into_iter()
        .find(|machine| machine.name == "guest-page-cancel")
        .expect("the daemon's machine");
    let machine_id = Uuid::parse_str(&machine.id).expect("machine id");
    let (tx, mut rx) = rein_connect::relay::outbox(64 << 20, 8);
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: Uuid::now_v7(),
            announces_hello: false,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_owned(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;

    let app = router(state.clone());
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/guest/{machine_id}/guest_page_cancel_token"))
        .body(Body::empty())
        .unwrap();
    let handler = tokio::spawn(async move {
        let _ = app.oneshot(request).await;
    });

    let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("the daemon never received the page request")
        .expect("relay queue closed");
    let RelayServerEvent::Frame { frame } = event else {
        panic!("unexpected relay event");
    };
    assert_eq!(frame.kind, RelayFrameKind::GuestHttp);
    assert_eq!(state.relay.pending_guests().await, 1);

    // A browser that closes the tab during the fetch drops the handler future;
    // the waiter must go with it instead of waiting for a 10-second timeout
    // that nothing will run.
    handler.abort();
    let _ = handler.await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while state.relay.pending_guests().await > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a cancelled page fetch kept its waiter");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_cancelled_guest_request_leaves_no_waiter_or_body() {
    use rein_protocol::{
        GuestHttpChunk, GuestHttpRequest, GuestHttpResponse, RelayFrameKind, RelayServerEvent,
    };

    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("guest-cancel")).await;
    let machine_id = daemon.device.machine_id.expect("the daemon owns a machine");
    let (tx, mut rx) = rein_connect::relay::outbox(64 << 20, 8);
    let connection = Uuid::now_v7();
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: daemon.device.id,
            connection_id: connection,
            announces_hello: false,
            user_id: daemon.user.id,
            machine_id: Some(machine_id),
            kind: "daemon".to_owned(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;
    let link = rein_connect::relay::DaemonLink {
        device_id: daemon.device.id,
        connection_id: connection,
    };

    // Start the real handler future and cancel it, as a browser disconnect
    // does mid-answer.
    let app = router(state.clone());
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/guest/{machine_id}/guest_cancel_token/state"))
        .body(Body::empty())
        .unwrap();
    let handler = tokio::spawn(async move {
        let _ = app.oneshot(request).await;
    });

    let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("the daemon never received the exchange")
        .expect("relay queue closed");
    let RelayServerEvent::Frame { frame } = event else {
        panic!("unexpected relay event");
    };
    assert_eq!(frame.kind, RelayFrameKind::GuestHttp);
    let request: GuestHttpRequest = serde_json::from_slice(&frame.payload).expect("guest request");
    assert_eq!(state.relay.pending_guests().await, 1);

    // A chunked answer that has started but not finished is the partial body
    // that used to outlive its browser.
    assert!(
        state
            .relay
            .complete_guest(
                link,
                GuestHttpResponse {
                    request_id: request.request_id.clone(),
                    status: 200,
                    chunked: true,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: Vec::new(),
                    set_cookie: None,
                },
            )
            .await
    );
    assert!(
        state
            .relay
            .complete_guest_chunk(
                link,
                GuestHttpChunk {
                    request_id: request.request_id,
                    seq: 0,
                    last: false,
                    body: b"{\"state\":".to_vec(),
                },
            )
            .await
    );
    assert_eq!(state.relay.pending_guest_bodies().await, 1);

    handler.abort();
    let _ = handler.await;

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if state.relay.pending_guests().await == 0
                && state.relay.pending_guest_bodies().await == 0
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a cancelled request kept its waiter or partial body");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_device_revoked_after_sign_out_still_reports_device_revoked() {
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;

    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/logout",
            Some(&phone),
            Some(serde_json::json!({"refresh_token": phone.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // Signed out but not revoked: the ordinary answers.
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "session_revoked", "{body}");
    let refresh = || {
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": phone.refresh})),
        )
    };
    let (status, body) = send(&state, refresh()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "invalid_grant", "{body}");

    // Revoking the device afterwards leaves the session's sign-out reason in
    // place, yet the token and refresh token must now name the revocation.
    state
        .store
        .revoke_device(phone.user.id, phone.device.id)
        .await
        .unwrap();
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
    let (status, body) = send(&state, refresh()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
}

/// Records an approved device grant for `actor`'s device and session, as the
/// relay does once the provider approves the code.
async fn approved_grant_for(state: &AppState, actor: &Actor) -> Uuid {
    let session_id: Uuid = sqlx::query_scalar("SELECT id FROM sessions WHERE device_id = $1")
        .bind(actor.device.id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    let device_code = random_b64(16);
    let grant = state
        .store
        .create_device_grant(rein_connect::store::NewDeviceGrant {
            provider_id: "test",
            device_code: &device_code,
            user_code: "ABCD-EFGH",
            verification_uri: "https://idp.test/device",
            verification_uri_complete: None,
            interval_secs: 1,
            expires_in: 600,
            device: &rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Daemon,
                name: "daemon".to_string(),
                proof_public_key: actor.device.proof_public_key.clone(),
                noise_static_public_key: None,
                platform: None,
                machine_name: None,
            },
        })
        .await
        .unwrap();
    state
        .store
        .approve_device_grant(
            grant.id,
            actor.user.id,
            actor.device.id,
            session_id,
            b"unused: a revoked session is answered before the token is opened",
        )
        .await
        .unwrap();
    grant.id
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_approved_grant_whose_device_was_revoked_answers_device_revoked() {
    let state = test_state().await;
    let poll = |grant_id: Uuid| {
        request(
            Method::POST,
            "/v1/auth/device/poll",
            None,
            Some(serde_json::json!({"grant_id": grant_id.to_string()})),
        )
    };

    // Revoked device: the client is told to replace its key.
    let revoked = actor(&state, ConnectDeviceKind::Daemon, Some("revoked")).await;
    let grant = approved_grant_for(&state, &revoked).await;
    state
        .store
        .revoke_device(revoked.user.id, revoked.device.id)
        .await
        .unwrap();
    let (status, body) = send(&state, poll(grant)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");

    // A session ended some other way, with the device still live, is still a
    // denial.
    let signed_out = actor(&state, ConnectDeviceKind::Daemon, Some("signed-out")).await;
    let grant = approved_grant_for(&state, &signed_out).await;
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/logout",
            Some(&signed_out),
            Some(serde_json::json!({"refresh_token": signed_out.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(&state, poll(grant)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "denied", "{body}");
}

// ---------------------------------------------------------------------------
// Host switch (ADR-057)
// ---------------------------------------------------------------------------

/// Reports `hosts` for the daemon's machine, as a daemon does every few seconds.
async fn report_hosts(state: &AppState, daemon: &Actor, hosts: serde_json::Value) {
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let (status, body) = send(
        state,
        request(
            Method::PUT,
            &format!("/v1/machines/{machine_id}/hosts"),
            Some(daemon),
            Some(serde_json::json!({ "hosts": hosts })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The machine's hosts as `/v1/machines` shows them to `actor`.
async fn listed_hosts(state: &AppState, actor: &Actor, machine_id: Uuid) -> Vec<serde_json::Value> {
    let (status, machines) = send(
        state,
        request(Method::GET, "/v1/machines", Some(actor), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{machines}");
    machines
        .as_array()
        .unwrap()
        .iter()
        .find(|machine| machine["id"] == machine_id.to_string())
        .expect("the machine is listed")["hosts"]
        .as_array()
        .unwrap()
        .clone()
}

fn host_named<'a>(hosts: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    hosts
        .iter()
        .find(|host| host["name"] == name)
        .unwrap_or_else(|| panic!("no host named {name}: {hosts:?}"))
}

fn switch_request(actor: &Actor, machine_id: Uuid, host_id: &str, enabled: bool) -> Request<Body> {
    request(
        Method::PUT,
        &format!("/v1/machines/{machine_id}/hosts/{host_id}/enabled"),
        Some(actor),
        Some(serde_json::json!({ "enabled": enabled })),
    )
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_host_switch_is_account_wide_owner_only_and_survives_reports() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("switch-box"),
        &subject,
    )
    .await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let stranger = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let hosts = serde_json::json!([
        {"name": "windows", "kind": "host", "distro": null},
        {"name": "Ubuntu", "kind": "wsl", "distro": "Ubuntu"},
    ]);
    report_hosts(&state, &daemon, hosts.clone()).await;

    let listed = listed_hosts(&state, &desktop, machine_id).await;
    assert!(
        listed.iter().all(|host| host["enabled"] == true),
        "{listed:?}"
    );
    let ubuntu = host_named(&listed, "Ubuntu")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let windows = host_named(&listed, "windows")["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Another account's device sees the machine as missing, not forbidden.
    let (status, body) = send(
        &state,
        switch_request(&stranger, machine_id, &ubuntu, false),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "machine_not_found");
    // A daemon does not switch hosts, its own included.
    let (status, body) = send(&state, switch_request(&daemon, machine_id, &ubuntu, false)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // A host id that is not one of this machine's rows.
    let (status, body) = send(
        &state,
        switch_request(&desktop, machine_id, &Uuid::now_v7().to_string(), false),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "host_not_found");

    // The owner's desktop switches the distro off ...
    let (status, body) = send(&state, switch_request(&desktop, machine_id, &ubuntu, false)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["id"], ubuntu);
    // ... and the owner's phone sees the same answer: the switch is the account's.
    let seen = listed_hosts(&state, &phone, machine_id).await;
    assert_eq!(host_named(&seen, "Ubuntu")["enabled"], false);
    assert_eq!(host_named(&seen, "windows")["enabled"], true);
    // A distro's switch leaves its machine reachable.
    assert!(state.store.machine_enabled(machine_id).await.unwrap());

    // The daemon's next report keeps both the switch and the host's id.
    report_hosts(&state, &daemon, hosts.clone()).await;
    let after = listed_hosts(&state, &desktop, machine_id).await;
    assert_eq!(host_named(&after, "Ubuntu")["enabled"], false);
    assert_eq!(host_named(&after, "Ubuntu")["id"], ubuntu);
    assert_eq!(host_named(&after, "windows")["id"], windows);

    // A distro that leaves and comes back is still off.
    report_hosts(
        &state,
        &daemon,
        serde_json::json!([{"name": "windows", "kind": "host", "distro": null}]),
    )
    .await;
    assert_eq!(listed_hosts(&state, &desktop, machine_id).await.len(), 1);
    report_hosts(&state, &daemon, hosts.clone()).await;
    let back = listed_hosts(&state, &desktop, machine_id).await;
    assert_eq!(host_named(&back, "Ubuntu")["enabled"], false);
    // The daemon's own host is still listed first.
    assert_eq!(back[0]["name"], "windows");

    // Switching the main host off switches the machine off, and a switched-off
    // daemon takes no part in skill sync.
    let (status, _) = send(&state, switch_request(&phone, machine_id, &windows, false)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!state.store.machine_enabled(machine_id).await.unwrap());
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/skills/sync/pull",
            Some(&daemon),
            Some(serde_json::json!({"since": null})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "host_disabled");

    let (status, _) = send(&state, switch_request(&desktop, machine_id, &windows, true)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(state.store.machine_enabled(machine_id).await.unwrap());
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE target_id = $1
         AND action IN ('machine.host_enabled', 'machine.host_disabled')",
    )
    .bind(machine_id.to_string())
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(audited, 3);
}

/// A relay socket for `actor` on a real listener.
async fn relay_socket(
    base: &str,
    actor: &Actor,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let timestamp = Utc::now().timestamp();
    let nonce = random_b64(16);
    let proof = SigningKey::from_bytes(&actor.seed)
        .sign(canonical_proof("GET", "/relay", timestamp, &nonce).as_bytes())
        .to_bytes();
    let url = format!(
        "{base}/relay?access_token={}&proof={}&timestamp={timestamp}&nonce={nonce}",
        actor.access,
        b64(&proof),
    );
    let (socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("relay socket");
    socket
}

/// The next relay event that `want` accepts, skipping presence and snapshots.
async fn next_event<S>(
    socket: &mut S,
    want: impl Fn(&rein_protocol::RelayServerEvent) -> bool,
) -> rein_protocol::RelayServerEvent
where
    S: futures::Stream<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin,
{
    use futures::StreamExt as _;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .expect("relay event in time")
            .expect("socket open")
            .expect("socket message");
        let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
            continue;
        };
        let event: rein_protocol::RelayServerEvent =
            serde_json::from_str(&text).expect("relay event JSON");
        if want(&event) {
            return event;
        }
    }
}

async fn send_frame<S>(socket: &mut S, frame: &rein_protocol::RelayFrame)
where
    S: futures::Sink<tokio_tungstenite::tungstenite::Message> + Unpin,
    S::Error: std::fmt::Debug,
{
    use futures::SinkExt as _;
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(frame).unwrap().into(),
        ))
        .await
        .expect("send frame");
}

fn is_open(event: &rein_protocol::RelayServerEvent) -> bool {
    matches!(event, rein_protocol::RelayServerEvent::Frame { frame } if frame.kind == rein_protocol::RelayFrameKind::Open)
}

fn is_error(event: &rein_protocol::RelayServerEvent) -> bool {
    matches!(event, rein_protocol::RelayServerEvent::Error { .. })
}

/// Waits for the relay to close `socket`, skipping whatever it still sends.
async fn closed_by_relay<S>(socket: &mut S) -> bool
where
    S: futures::Stream<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin,
{
    use futures::StreamExt as _;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Err(_) => return false,
            Ok(None | Some(Err(_))) => return true,
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))) => return true,
            Ok(Some(Ok(_))) => {}
        }
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn revoking_or_signing_out_a_device_closes_its_open_relay_sockets() {
    use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent, RelayService};

    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let owner = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("rv-a"), &subject).await;
    let peer = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("rv-b"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let laptop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let machine_a = owner.device.machine_id.expect("machine a");
    let (base, server) = serve_relay(&state, std::future::pending()).await;
    let mut a = relay_socket(&base, &owner).await;
    let mut b = relay_socket(&base, &peer).await;
    for socket in [&mut a, &mut b] {
        next_event(socket, |event| {
            matches!(event, RelayServerEvent::Snapshot { .. })
        })
        .await;
    }
    send_frame(
        &mut b,
        &RelayFrame::open_service(
            "conn-revoked",
            machine_a.to_string(),
            RelayService::SecureMcp,
        ),
    )
    .await;
    next_event(&mut a, is_open).await;

    // The phone removes computer B. Its socket closes at once, and A hears
    // that the session B opened is over, instead of B relaying on with a
    // revoked credential.
    let (status, _) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", peer.device.id),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        closed_by_relay(&mut b).await,
        "a revoked daemon's socket must close"
    );
    let closed = next_event(&mut a, |event| {
        matches!(event, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Close)
    })
    .await;
    let RelayServerEvent::Frame { frame } = closed else {
        unreachable!()
    };
    assert_eq!(frame.conn_id, "conn-revoked");
    assert!(!state.relay.online(peer.device.id).await);
    // Its old access token cannot reconnect.
    let timestamp = Utc::now().timestamp();
    let nonce = random_b64(16);
    let proof = SigningKey::from_bytes(&peer.seed)
        .sign(canonical_proof("GET", "/relay", timestamp, &nonce).as_bytes())
        .to_bytes();
    let again = tokio_tungstenite::connect_async(format!(
        "{base}/relay?access_token={}&proof={}&timestamp={timestamp}&nonce={nonce}",
        peer.access,
        b64(&proof),
    ))
    .await;
    assert!(again.is_err(), "a revoked device cannot open a new socket");

    // Signing out closes the device's own sockets too, and nobody else's.
    let mut laptop_socket = relay_socket(&base, &laptop).await;
    let _phone_socket = relay_socket(&base, &phone).await;
    for device in [laptop.device.id, phone.device.id] {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !state.relay.online(device).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the socket registers");
    }
    let (status, _) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/logout",
            Some(&laptop),
            Some(serde_json::json!({})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        closed_by_relay(&mut laptop_socket).await,
        "a signed-out device's socket must close"
    );
    assert!(state.relay.online(phone.device.id).await);
    assert!(state.relay.online(owner.device.id).await);
    server.abort();
}

/// The close code and reason the relay ended `socket` with, skipping
/// whatever it still sends first.
async fn close_of<S>(socket: &mut S) -> Option<(u16, String)>
where
    S: futures::Stream<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin,
{
    use futures::StreamExt as _;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Err(_) | Ok(None | Some(Err(_))) => return None,
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Close(frame)))) => {
                return frame.map(|frame| (u16::from(frame.code), frame.reason.to_string()));
            }
            Ok(Some(Ok(_))) => {}
        }
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_reused_refresh_token_closes_the_sockets_of_its_session_family() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let laptop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let (base, server) = serve_relay(&state, std::future::pending()).await;
    let mut laptop_socket = relay_socket(&base, &laptop).await;
    let _phone_socket = relay_socket(&base, &phone).await;
    for device in [laptop.device.id, phone.device.id] {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !state.relay.online(device).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the socket registers");
    }

    // The laptop refreshes; later the old token is presented again, as a
    // copy of it would be. The reuse revokes the family (ADR-011).
    let refresh = |token: String| {
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": token})),
        )
    };
    let (status, _) = send(&state, refresh(laptop.refresh.clone())).await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "UPDATE sessions SET rotated_at = now() - interval '1 hour' WHERE refresh_hash = $1",
    )
    .bind(rein_connect::crypto::hash_refresh_token(&laptop.refresh))
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(&state, refresh(laptop.refresh.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "refresh_reused");

    // Its socket closes at once with the credential close, and the phone's
    // stays up.
    assert_eq!(
        close_of(&mut laptop_socket).await,
        Some((
            rein_connect::relay::CREDENTIAL_CLOSE_CODE,
            "credential_revoked".to_owned()
        ))
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.relay.online(laptop.device.id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the laptop goes offline");
    assert!(state.relay.online(phone.device.id).await);
    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_recheck_keeps_a_socket_whose_family_has_one_live_row_among_many() {
    // Rotation leaves a family's earlier rows unrevoked until they run out;
    // the socket stays as long as any row of its family is live, and the
    // check asks once per family however many rows it has.
    let state = test_state().await;
    let laptop = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (base, server) = serve_relay(&state, std::future::pending()).await;
    let mut socket = relay_socket(&base, &laptop).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !state.relay.online(laptop.device.id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the socket registers");

    // The laptop refreshes a few times; then every row but the newest runs
    // out.
    let mut refresh = laptop.refresh.clone();
    for _ in 0..3 {
        let (status, body) = send(
            &state,
            request(
                Method::POST,
                "/v1/auth/refresh",
                None,
                Some(serde_json::json!({"refresh_token": refresh})),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        refresh = body["refresh_token"].as_str().unwrap().to_owned();
    }
    let family: Uuid = sqlx::query_scalar("SELECT family_id FROM sessions WHERE refresh_hash = $1")
        .bind(rein_connect::crypto::hash_refresh_token(&refresh))
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    let expired = sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 second'
         WHERE family_id = $1 AND refresh_hash <> $2",
    )
    .bind(family)
    .bind(rein_connect::crypto::hash_refresh_token(&refresh))
    .execute(state.store.pool())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(expired, 3, "the predecessors ran out");
    let other = Uuid::now_v7();
    let live = state.store.live_families(&[family, other]).await.unwrap();
    assert_eq!(live.into_iter().collect::<Vec<_>>(), [family]);
    assert_eq!(
        rein_connect::relay::recheck_credentials(&state.store, &state.relay).await,
        0,
        "a socket with a live successor was closed"
    );
    assert!(state.relay.online(laptop.device.id).await);
    // The newest runs out too: now it closes.
    sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 second' WHERE family_id = $1",
    )
    .bind(family)
    .execute(state.store.pool())
    .await
    .unwrap();
    assert_eq!(
        rein_connect::relay::recheck_credentials(&state.store, &state.relay).await,
        1
    );
    assert_eq!(
        close_of(&mut socket).await,
        Some((
            rein_connect::relay::CREDENTIAL_CLOSE_CODE,
            "credential_expired".to_owned()
        ))
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_recheck_closes_a_socket_whose_session_ran_out() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("ran-out"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let (base, server) = serve_relay(&state, std::future::pending()).await;
    let mut daemon_socket = relay_socket(&base, &daemon).await;
    let _phone_socket = relay_socket(&base, &phone).await;
    for device in [daemon.device.id, phone.device.id] {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !state.relay.online(device).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the socket registers");
    }
    // Nothing has changed yet: the recheck closes nothing.
    assert_eq!(
        rein_connect::relay::recheck_credentials(&state.store, &state.relay).await,
        0
    );
    // The daemon's sign-in runs out without a refresh.
    sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 second' WHERE device_id = $1",
    )
    .bind(daemon.device.id)
    .execute(state.store.pool())
    .await
    .unwrap();
    assert_eq!(
        rein_connect::relay::recheck_credentials(&state.store, &state.relay).await,
        1
    );
    assert_eq!(
        close_of(&mut daemon_socket).await,
        Some((
            rein_connect::relay::CREDENTIAL_CLOSE_CODE,
            "credential_expired".to_owned()
        ))
    );
    // A daemon closed this way is recorded offline, as after any drop.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status: Option<String> =
                sqlx::query_scalar("SELECT status FROM presence WHERE device_id = $1")
                    .bind(daemon.device.id)
                    .fetch_optional(state.store.pool())
                    .await
                    .unwrap();
            if status.as_deref() == Some("offline") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the daemon is recorded offline");
    assert!(state.relay.online(phone.device.id).await);
    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_socket_revoked_between_its_check_and_its_registration_still_closes() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let laptop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let (base, server) = serve_relay(&state, std::future::pending()).await;

    // The laptop's socket passes its credential check, then waits before it
    // registers: the window a revocation can fall into.
    let hold = state.relay.hold_next_registration();
    let connecting = tokio::spawn({
        let base = base.clone();
        let laptop_seed = laptop.seed;
        let access = laptop.access.clone();
        async move {
            let timestamp = Utc::now().timestamp();
            let nonce = random_b64(16);
            let proof = SigningKey::from_bytes(&laptop_seed)
                .sign(canonical_proof("GET", "/relay", timestamp, &nonce).as_bytes())
                .to_bytes();
            tokio_tungstenite::connect_async(format!(
                "{base}/relay?access_token={access}&proof={}&timestamp={timestamp}&nonce={nonce}",
                b64(&proof),
            ))
            .await
            .expect("the upgrade itself succeeds")
            .0
        }
    });
    tokio::time::timeout(Duration::from_secs(5), hold.reached.notified())
        .await
        .expect("the socket reached registration");

    // The phone removes the laptop now; its disconnect finds no socket yet.
    let (status, _) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", laptop.device.id),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    hold.release.notify_one();

    let mut socket = connecting.await.unwrap();
    assert!(
        closed_by_relay(&mut socket).await,
        "a socket revoked before it registered must still close"
    );
    assert!(!state.relay.online(laptop.device.id).await);
    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_switched_off_machine_takes_no_relay_sessions_and_sends_no_alerts() {
    use rein_protocol::{
        AgentAlertState, RelayFrame, RelayFrameKind, RelayServerEvent, RelayService, ThreadId,
    };

    let push = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(&push)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&push)
        .await;
    let fcm_account = service_account(&push, "demo");
    let fcm_base = push.uri();
    let state = test_state_with(|config| {
        config.fcm_service_account = Some(fcm_account);
        config.fcm_token_url = format!("{fcm_base}/token");
        config.fcm_url = fcm_base;
        config.push_group_window_ms = 50;
    })
    .await;

    let subject = Uuid::now_v7().to_string();
    let owner = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("switch-a"),
        &subject,
    )
    .await;
    let peer = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("switch-b"),
        &subject,
    )
    .await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            "switch-token",
            "android",
            None,
            None,
            true,
            false,
        )
        .await
        .expect("register phone");
    let machine_a = owner.device.machine_id.expect("machine a");
    report_hosts(
        &state,
        &owner,
        serde_json::json!([{"name": "atlas", "kind": "host", "distro": null}]),
    )
    .await;
    let main = listed_hosts(&state, &phone, machine_a).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router(server_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .ok();
    });
    let base = format!("ws://{address}");
    let mut a = relay_socket(&base, &owner).await;
    let mut b = relay_socket(&base, &peer).await;
    // Both daemons are registered once each has its own snapshot.
    for socket in [&mut a, &mut b] {
        next_event(socket, |event| {
            matches!(event, RelayServerEvent::Snapshot { .. })
        })
        .await;
    }

    // Switched on, a peer session opens and reaches machine A's daemon.
    send_frame(
        &mut b,
        &RelayFrame::open_service("conn-on", machine_a.to_string(), RelayService::SecureMcp),
    )
    .await;
    next_event(&mut a, is_open).await;

    // Switching A's main host off closes that session at both ends ...
    let (status, body) = send(&state, switch_request(&phone, machine_a, &main, false)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let closed = |event: &RelayServerEvent| {
        matches!(event, RelayServerEvent::Frame { frame }
            if frame.kind == RelayFrameKind::Close && frame.conn_id == "conn-on")
    };
    next_event(&mut a, closed).await;
    next_event(&mut b, closed).await;

    // ... and a new one is refused with a code the client can name.
    send_frame(
        &mut b,
        &RelayFrame::open_service("conn-off", machine_a.to_string(), RelayService::SecureMcp),
    )
    .await;
    let RelayServerEvent::Error { error, .. } = next_event(&mut b, is_error).await else {
        unreachable!()
    };
    assert_eq!(error.code, "host_disabled");

    // A switched-off machine's alerts wake no phone.
    let activity = |transition: &str| RelayFrame {
        conn_id: String::new(),
        kind: RelayFrameKind::Activity,
        payload: serde_json::to_vec(&alert_activity(
            &ThreadId::new_uuid_v7(),
            AgentAlertState::Completed,
            Utc::now(),
            transition,
        ))
        .unwrap(),
    };
    let sends = || async {
        push.received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path().ends_with("messages:send"))
            .count()
    };
    send_frame(&mut a, &activity("while-off")).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(sends().await, 0, "a switched-off machine sent an alert");

    // Switched back on, the same path alerts and opens again.
    let (status, _) = send(&state, switch_request(&phone, machine_a, &main, true)).await;
    assert_eq!(status, StatusCode::OK);
    send_frame(&mut a, &activity("while-on")).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while sends().await == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        sends().await,
        1,
        "the switched-on machine's alert never went out"
    );
    send_frame(
        &mut b,
        &RelayFrame::open_service("conn-again", machine_a.to_string(), RelayService::SecureMcp),
    )
    .await;
    next_event(&mut a, is_open).await;

    server.abort();
}

/// Everything Connect keeps for one account, by table, with the machines'
/// rows counted through the account's machines. `marker` names the pending
/// sign-ins a test started with the account's device keys.
async fn account_rows(
    state: &AppState,
    user_id: Uuid,
    devices: &[Uuid],
    machines: &[Uuid],
    marker: &str,
) -> Vec<(&'static str, i64)> {
    let pool = state.store.pool();
    let mut rows = Vec::new();
    for table in [
        "identities",
        "machines",
        "devices",
        "sessions",
        "presence",
        "encrypted_secrets",
        "usage_events",
        "skill_sync_entries",
        "skill_sync_conflicts",
        "skill_sync_clock",
        "push_devices",
        "push_thread_states",
        "account_limit_snapshots",
    ] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE user_id = $1"))
                .bind(user_id)
                .fetch_one(pool)
                .await
                .unwrap();
        rows.push((table, count));
    }
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap();
    rows.push(("users", users));
    for table in [
        "machine_hosts",
        "machine_addresses",
        "machine_devices",
        "machine_host_settings",
        "pairings",
    ] {
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {table} WHERE machine_id = ANY($1)"
        ))
        .bind(machines)
        .fetch_one(pool)
        .await
        .unwrap();
        rows.push((table, count));
    }
    let audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE user_id = $1 OR actor_device_id = ANY($2)",
    )
    .bind(user_id)
    .bind(devices)
    .fetch_one(pool)
    .await
    .unwrap();
    rows.push(("audit_log", audit));
    let grants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM device_authorizations
         WHERE user_id = $1 OR device_id = ANY($2) OR device_name = $3",
    )
    .bind(user_id)
    .bind(devices)
    .bind(marker)
    .fetch_one(pool)
    .await
    .unwrap();
    rows.push(("device_authorizations", grants));
    let flows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM auth_flows WHERE device_name = $1")
        .bind(marker)
        .fetch_one(pool)
        .await
        .unwrap();
    rows.push(("auth_flows", flows));
    rows
}

/// Gives an account a row in every table Connect keeps for it.
async fn fill_account(state: &AppState, daemon: &Actor, phone: &Actor, marker: &str) {
    let pool = state.store.pool();
    let user = daemon.user.id;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    report_hosts(
        state,
        daemon,
        serde_json::json!([{"name": "atlas", "kind": "host", "distro": null}]),
    )
    .await;
    let (status, body) = send(
        state,
        request(
            Method::PUT,
            &format!("/v1/machines/{machine_id}/addresses"),
            Some(daemon),
            Some(serde_json::json!({"addresses": ["192.168.1.2:47800"]})),
        ),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let (status, body) = send(
        state,
        request(
            Method::POST,
            "/v1/usage",
            Some(daemon),
            Some(serde_json::json!({
                "rows": [usage_row(&format!("del_{marker}"), "2026-12-04T12:00:00Z", 10, false)]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        state,
        request(
            Method::PUT,
            "/v1/account-limits",
            Some(daemon),
            Some(limits_snapshot("openai:email:abc", 10.0)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(daemon),
            Some(serde_json::json!({"machine_id": machine_id.to_string()})),
        ),
    )
    .await;
    assert!(status.is_success(), "{body}");
    sqlx::query("INSERT INTO machine_devices (machine_id, device_id) VALUES ($1, $2)")
        .bind(machine_id)
        .bind(phone.device.id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO machine_host_settings (machine_id, name, enabled) VALUES ($1, 'atlas', false)",
    )
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
    state
        .store
        .set_presence(daemon.device.id, user, Some(machine_id), true, Utc::now())
        .await
        .unwrap();
    state
        .store
        .register_push_device(
            user,
            &phone.device.id.to_string(),
            &format!("push-token-{marker}"),
            "android",
            Some("dev.spwnd.rein"),
            Some("2.1.0"),
            true,
            false,
        )
        .await
        .unwrap();
    state
        .store
        .claim_push_thread_state(user, "th_deleted", "completed", "t1")
        .await
        .unwrap();
    state
        .store
        .put_secret(
            user,
            "oidc_refresh",
            "test",
            "provider-refresh",
            &state.envelope,
        )
        .await
        .unwrap();
    // One row names the account; one names only a device, and its metadata a
    // device's name, as a rename's does.
    state
        .store
        .audit(
            Some(user),
            Some(phone.device.id),
            "device.renamed",
            Some("device"),
            Some(&phone.device.id.to_string()),
            serde_json::json!({"name": "Alice's phone"}),
        )
        .await
        .unwrap();
    state
        .store
        .audit(
            None,
            Some(daemon.device.id),
            "relay.connected",
            Some("device"),
            Some(&daemon.device.id.to_string()),
            serde_json::json!({}),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO skill_sync_clock (user_id, last_seq) VALUES ($1, 1)")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO skill_sync_entries
         (user_id, skill_id, name, description, version, vector_json, etag, dek_nonce,
          wrapped_dek, nonce, ciphertext, updated_at, sync_seq)
         VALUES ($1, 'skl_1', 'skill', 'a skill', '1', '{}', 'etag', '\\x00', '\\x00', '\\x00',
                 '\\x00', now(), 1)",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO skill_sync_conflicts (user_id, skill_id, remote_version, reason)
         VALUES ($1, 'skl_1', '2', 'diverged')",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    // A finished device grant for this account, plus a pending grant and a
    // browser sign-in started with the phone's key, which name no account.
    sqlx::query(
        "INSERT INTO device_authorizations
         (id, provider_id, device_code, user_code, verification_uri, expires_at, status,
          device_kind, device_name, proof_public_key, user_id, device_id)
         VALUES ($1, 'test', 'code', 'USER-CODE', 'https://idp.test',
                 now() + interval '5 minutes', 'approved', 'daemon', 'grant', $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(daemon.device.proof_public_key.clone())
    .bind(user)
    .bind(daemon.device.id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO device_authorizations
         (id, provider_id, device_code, user_code, verification_uri, expires_at, device_kind,
          device_name, proof_public_key)
         VALUES ($1, 'test', 'code', 'USER-CODE', 'https://idp.test',
                 now() + interval '5 minutes', 'mobile', $2, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(marker)
    .bind(phone.device.proof_public_key.clone())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auth_flows
         (id, provider_id, state, nonce, pkce_verifier, redirect_uri, device_kind, device_name,
          proof_public_key, expires_at)
         VALUES ($1, 'test', $2, 'nonce', 'verifier', 'https://app.test', 'mobile', $3, $4,
                 now() + interval '5 minutes')",
    )
    .bind(Uuid::now_v7())
    .bind(format!("state-{}", Uuid::now_v7()))
    .bind(marker)
    .bind(phone.device.proof_public_key.clone())
    .execute(pool)
    .await
    .unwrap();
}

fn delete_account_request(actor: &Actor, confirm: &str) -> Request<Body> {
    request(
        Method::DELETE,
        "/v1/me",
        Some(actor),
        Some(serde_json::json!({ "confirm": confirm })),
    )
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn deleting_the_account_removes_every_row_and_ends_every_session() {
    use futures::StreamExt as _;

    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("delete-box"),
        &subject,
    )
    .await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let marker = format!("deleted-{}", Uuid::now_v7());
    fill_account(&state, &daemon, &phone, &marker).await;

    // Someone else's account must come through untouched.
    let other_subject = Uuid::now_v7().to_string();
    let other_daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("bystander-box"),
        &other_subject,
    )
    .await;
    let other_phone =
        actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &other_subject).await;
    let other_marker = format!("kept-{}", Uuid::now_v7());
    fill_account(&state, &other_daemon, &other_phone, &other_marker).await;

    let devices = [daemon.device.id, phone.device.id, desktop.device.id];
    let machines = [daemon.device.machine_id.unwrap()];
    let other_devices = [other_daemon.device.id, other_phone.device.id];
    let other_machines = [other_daemon.device.machine_id.unwrap()];
    for (table, count) in account_rows(&state, daemon.user.id, &devices, &machines, &marker).await {
        assert!(count > 0, "the test left {table} empty for the account");
    }
    let other_before = account_rows(
        &state,
        other_daemon.user.id,
        &other_devices,
        &other_machines,
        &other_marker,
    )
    .await;

    // The daemon has a live relay socket, which must be closed.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router(server_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .ok();
    });
    let mut socket = relay_socket(&format!("ws://{address}"), &daemon).await;
    next_event(&mut socket, |event| {
        matches!(event, rein_protocol::RelayServerEvent::Snapshot { .. })
    })
    .await;

    // Without the confirmation word nothing is deleted.
    let (status, body) = send(&state, delete_account_request(&desktop, "delete")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "confirmation_required");
    // A daemon may not delete its owner's account.
    let (status, body) = send(&state, delete_account_request(&daemon, "DELETE")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "account_delete_forbidden");
    // Nor may a caller without a token.
    let (status, _) = send(
        &state,
        request(
            Method::DELETE,
            "/v1/me",
            None,
            Some(serde_json::json!({"confirm": "DELETE"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        state.store.user(daemon.user.id).await.is_ok(),
        "a refused request deleted the account"
    );

    // The phone deletes the account: it usually holds only `view`, and the
    // stores require deletion from inside the phone app.
    let (status, body) = send(&state, delete_account_request(&phone, "DELETE")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    for (table, count) in account_rows(&state, daemon.user.id, &devices, &machines, &marker).await {
        assert_eq!(count, 0, "deleting the account left rows in {table}");
    }
    assert_eq!(
        account_rows(
            &state,
            other_daemon.user.id,
            &other_devices,
            &other_machines,
            &other_marker,
        )
        .await,
        other_before,
        "deleting one account touched another"
    );

    // The daemon's relay socket is closed.
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match socket.next().await {
                None
                | Some(Err(_))
                | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => return,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the deleted account's relay socket stayed open"
    );
    assert!(!state.relay.online(daemon.device.id).await);

    // Every signed-in device is signed out: the deleted account's access and
    // refresh tokens no longer work.
    for actor in [&desktop, &phone] {
        let (status, _) = send(&state, request(Method::GET, "/v1/me", Some(actor), None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = send(
            &state,
            request(
                Method::POST,
                "/v1/auth/refresh",
                None,
                Some(serde_json::json!({"refresh_token": actor.refresh})),
            ),
        )
        .await;
        assert!(
            status.is_client_error(),
            "a refresh token outlived its account"
        );
    }
    let (status, _) = send(&state, delete_account_request(&desktop, "DELETE")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Signing in again with the same provider identity starts an empty account.
    let again = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    assert_ne!(again.user.id, daemon.user.id);
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&again), None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["devices"].as_array().unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_retention_sweep_deletes_only_expired_state_and_opted_in_history() {
    use chrono::TimeZone as _;

    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("sweep-box")).await;
    let pool = state.store.pool();
    let user = daemon.user.id;
    let device = daemon.device.id;
    let machine = daemon.device.machine_id.unwrap();
    // Far-past times keep this test from touching rows other tests make while
    // it runs: the sweep below only deletes before `cutoff`.
    let old = Utc.with_ymd_and_hms(1999, 1, 1, 0, 0, 0).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    let kept = Utc.with_ymd_and_hms(2002, 1, 1, 0, 0, 0).unwrap();
    let marker = Uuid::now_v7().to_string();

    for (label, expires) in [("old", old), ("kept", kept)] {
        sqlx::query(
            "INSERT INTO auth_flows (id, provider_id, state, nonce, pkce_verifier, redirect_uri,
             device_kind, device_name, proof_public_key, expires_at)
             VALUES ($1, 'test', $2, 'n', 'v', 'http://localhost/cb', 'desktop', 'd', $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("{marker}-{label}"))
        .bind(random_bytes(32))
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO device_authorizations (id, provider_id, device_code, user_code,
             verification_uri, expires_at, device_kind, device_name, proof_public_key, user_id,
             refresh_ciphertext)
             VALUES ($1, 'test', $2, 'CODE', 'http://localhost', $3, 'daemon', 'd', $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("{marker}-{label}"))
        .bind(expires)
        .bind(random_bytes(32))
        .bind(user)
        .bind(random_bytes(48))
        .execute(pool)
        .await
        .unwrap();
        for pairing_state in ["pending", "expired", "revoked", "claimed"] {
            sqlx::query(
                "INSERT INTO pairings (id, machine_id, created_by_device_id, secret_hash, state,
                 expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(Uuid::now_v7())
            .bind(machine)
            .bind(device)
            .bind(format!("{marker}-{label}-{pairing_state}"))
            .bind(pairing_state)
            .bind(expires)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO sessions (id, family_id, user_id, device_id, refresh_hash, access_jti,
             expires_at, ip, user_agent)
             VALUES ($1, $1, $2, $3, $4, $1, $5, '192.0.2.1', 'sweep-test')",
        )
        .bind(Uuid::now_v7())
        .bind(user)
        .bind(device)
        .bind(format!("{marker}-{label}"))
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO audit_log (user_id, action, target_id, at) VALUES ($1, 'sweep.test', $2, $3)",
        )
        .bind(user)
        .bind(format!("{marker}-{label}"))
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO usage_events (user_id, machine_id, thread_id, ts) VALUES ($1, $2, $3, $4)",
        )
        .bind(user)
        .bind(machine)
        .bind(format!("{marker}-{label}"))
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO account_limit_snapshots (user_id, machine_id, report, received_at)
         VALUES ($1, $2, '{}', $3)",
    )
    .bind(user)
    .bind(machine)
    .bind(old)
    .execute(pool)
    .await
    .unwrap();

    let count = |sql: &'static str| {
        let marker = marker.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(format!("{marker}%"))
                .fetch_one(pool)
                .await
                .unwrap()
        }
    };

    // Without a retention window, audit and usage history stay.
    let swept = state
        .store
        .sweep_expired(cutoff, cutoff, None, None)
        .await
        .unwrap();
    assert!(swept.auth_flows >= 1 && swept.device_grants >= 1 && swept.sessions >= 1);
    assert!(swept.pairings >= 3 && swept.limit_snapshots >= 1);
    assert_eq!((swept.audit, swept.usage), (0, 0));
    assert_eq!(
        count("SELECT count(*) FROM auth_flows WHERE state LIKE $1").await,
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM device_authorizations WHERE device_code LIKE $1").await,
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM sessions WHERE refresh_hash LIKE $1").await,
        1
    );
    // Every fresh pairing stays, and an expired claimed one is a live link.
    assert_eq!(
        count("SELECT count(*) FROM pairings WHERE secret_hash LIKE $1").await,
        5
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pairings WHERE secret_hash = $1")
            .bind(format!("{marker}-old-claimed"))
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM account_limit_snapshots WHERE user_id = $1"
        )
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap(),
        0
    );
    assert_eq!(
        count("SELECT count(*) FROM audit_log WHERE target_id LIKE $1").await,
        2
    );
    assert_eq!(
        count("SELECT count(*) FROM usage_events WHERE thread_id LIKE $1").await,
        2
    );

    // With windows set, only the history older than them goes.
    let swept = state
        .store
        .sweep_expired(cutoff, cutoff, Some(cutoff), Some(cutoff))
        .await
        .unwrap();
    assert!(swept.audit >= 1 && swept.usage >= 1);
    assert_eq!(
        count("SELECT count(*) FROM audit_log WHERE target_id LIKE $1").await,
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM usage_events WHERE thread_id LIKE $1").await,
        1
    );

    // The actor's own live session was never touched.
    let (status, _) = send(&state, request(Method::GET, "/v1/me", Some(&daemon), None)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_sweep_deletes_long_removed_devices_their_computers_and_dead_push_rows() {
    use chrono::TimeZone as _;

    let state = test_state().await;
    let pool = state.store.pool();
    // Far-past times, so the sweep below only reaches this test's rows.
    let old = Utc.with_ymd_and_hms(1999, 1, 1, 0, 0, 0).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    let subject = Uuid::now_v7().to_string();
    let gone = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("gone"), &subject).await;
    let kept_box =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("kept"), &subject).await;
    let kept_app = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let lost_phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let recent = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let gone_machine = gone.device.machine_id.unwrap();
    let kept_machine = kept_box.device.machine_id.unwrap();

    // Both computers were made long ago. One was removed with all its
    // devices; the other's daemon was removed but its desktop app is live.
    sqlx::query("UPDATE machines SET created_at = $1 WHERE id = ANY($2)")
        .bind(old)
        .bind(vec![gone_machine, kept_machine])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET host_machine_id = $1 WHERE id = $2")
        .bind(kept_machine)
        .bind(kept_app.device.id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET revoked_at = $1 WHERE id = ANY($2)")
        .bind(old)
        .bind(vec![
            gone.device.id,
            kept_box.device.id,
            lost_phone.device.id,
        ])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(recent.device.id)
        .execute(pool)
        .await
        .unwrap();
    state
        .store
        .audit(
            Some(gone.user.id),
            Some(gone.device.id),
            "sweep.removed",
            None,
            Some(&subject),
            serde_json::json!({}),
        )
        .await
        .unwrap();
    // Push rows that survived their device's removal, plus a live phone's
    // row that has not been renewed for a long time.
    for (actor, token) in [
        (&lost_phone, "sweep-lost"),
        (&recent, "sweep-recent"),
        (&phone, "sweep-live"),
    ] {
        sqlx::query(
            "INSERT INTO push_devices (id, user_id, device_id, token, updated_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(actor.user.id)
        .bind(actor.device.id.to_string())
        .bind(format!("{token}-{subject}"))
        .bind(old)
        .execute(pool)
        .await
        .unwrap();
    }

    let (devices, machines) = state.store.sweep_revoked_devices(cutoff).await.unwrap();
    assert!(devices >= 3 && machines >= 1, "{devices} {machines}");
    let exists = |table: &'static str, id: Uuid| async move {
        sqlx::query_scalar::<_, bool>(&format!(
            "SELECT EXISTS (SELECT 1 FROM {table} WHERE id = $1)"
        ))
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    for removed in [gone.device.id, kept_box.device.id, lost_phone.device.id] {
        assert!(
            !exists("devices", removed).await,
            "a long-removed device stayed"
        );
    }
    for live in [recent.device.id, phone.device.id, kept_app.device.id] {
        assert!(
            exists("devices", live).await,
            "a live or recently removed device went"
        );
    }
    assert!(
        !exists("machines", gone_machine).await,
        "the removed computer stayed"
    );
    assert!(
        exists("machines", kept_machine).await,
        "a computer whose desktop app is live went"
    );
    // The audit row stays, without its actor.
    let actor: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT actor_device_id FROM audit_log WHERE target_id = $1 AND action = 'sweep.removed'",
    )
    .bind(&subject)
    .fetch_optional(pool)
    .await
    .unwrap();
    assert_eq!(actor, Some(None));

    let tokens = || async {
        let mut tokens: Vec<String> =
            sqlx::query_scalar("SELECT token FROM push_devices WHERE user_id = $1 ORDER BY token")
                .bind(phone.user.id)
                .fetch_all(pool)
                .await
                .unwrap();
        tokens.sort();
        tokens
    };
    // Rows no live device owns go at any age; the live phone's stays while
    // no renewal window is set.
    state.store.sweep_push_devices(None).await.unwrap();
    assert_eq!(tokens().await, [format!("sweep-live-{subject}")]);
    state.store.sweep_push_devices(Some(cutoff)).await.unwrap();
    assert!(tokens().await.is_empty(), "an idle registration stayed");

    // The live phone still signs in.
    let (status, _) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_sweep_never_deletes_a_computer_a_returning_daemon_is_reclaiming() {
    use chrono::TimeZone as _;

    // A computer whose daemon was removed long ago, and whose device row an
    // earlier sweep already deleted: an orphan by every check.
    let state = test_state().await;
    let pool = state.store.pool();
    let old = Utc.with_ymd_and_hms(1999, 1, 1, 0, 0, 0).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    let subject = Uuid::now_v7().to_string();
    let gone = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("reclaimed"),
        &subject,
    )
    .await;
    let machine = gone.device.machine_id.unwrap();
    sqlx::query("UPDATE machines SET created_at = $1 WHERE id = $2")
        .bind(old)
        .bind(machine)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(gone.device.id)
        .execute(pool)
        .await
        .unwrap();
    let hosts: i64 = sqlx::query_scalar("SELECT count(*) FROM machine_hosts WHERE machine_id = $1")
        .bind(machine)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(hosts > 0);

    // The daemon comes back. Its enrolment holds the computer's row while it
    // adds its new device, as `attach_daemon_machine` does...
    let mut enrol = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM machines WHERE id = $1 FOR UPDATE")
        .bind(machine)
        .execute(&mut *enrol)
        .await
        .unwrap();
    let returned = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO devices (id, user_id, kind, name, proof_public_key, last_seen)
         VALUES ($1, $2, 'daemon', 'returning daemon', $3, now())",
    )
    .bind(returned)
    .bind(gone.user.id)
    .bind(random_bytes(32))
    .execute(&mut *enrol)
    .await
    .unwrap();
    // ...while the sweep runs on another connection.
    let sweep = tokio::spawn({
        let store = state.store.clone();
        async move { store.sweep_revoked_devices(cutoff).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    sqlx::query("UPDATE machines SET daemon_device_id = $2, updated_at = now() WHERE id = $1")
        .bind(machine)
        .bind(returned)
        .execute(&mut *enrol)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET machine_id = $1 WHERE id = $2")
        .bind(machine)
        .bind(returned)
        .execute(&mut *enrol)
        .await
        .unwrap();
    enrol.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), sweep)
        .await
        .expect("the sweep finishes")
        .unwrap()
        .unwrap();

    let kept: Option<Uuid> = sqlx::query_scalar("SELECT machine_id FROM devices WHERE id = $1")
        .bind(returned)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        kept,
        Some(machine),
        "the returning daemon lost its computer"
    );
    let hosts_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_hosts WHERE machine_id = $1")
            .bind(machine)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(hosts_after, hosts, "the computer's hosts went");

    // Once nothing holds it and a live device names it, later sweeps keep it
    // too.
    state.store.sweep_revoked_devices(cutoff).await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM machines WHERE id = $1)")
        .bind(machine)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(exists);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_daemon_reclaiming_its_computer_during_sweeps_always_keeps_one() {
    use chrono::TimeZone as _;

    // The real enrolment and the real sweep, run together on separate
    // connections: whichever locks the computer first, the daemon ends up
    // on a computer that exists.
    let state = test_state().await;
    let pool = state.store.pool();
    let old = Utc.with_ymd_and_hms(1999, 1, 1, 0, 0, 0).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    let subject = Uuid::now_v7().to_string();
    for round in 0..12 {
        let name = format!("race-{round}");
        let gone =
            actor_with_subject(&state, ConnectDeviceKind::Daemon, Some(&name), &subject).await;
        sqlx::query("UPDATE machines SET created_at = $1 WHERE id = $2")
            .bind(old)
            .bind(gone.device.machine_id.unwrap())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(gone.device.id)
            .execute(pool)
            .await
            .unwrap();
        let store = state.store.clone();
        let (back, swept) = tokio::join!(
            actor_with_subject(&state, ConnectDeviceKind::Daemon, Some(&name), &subject),
            async move { store.sweep_revoked_devices(cutoff).await },
        );
        swept.unwrap();
        let machine: Option<Uuid> =
            sqlx::query_scalar("SELECT machine_id FROM devices WHERE id = $1")
                .bind(back.device.id)
                .fetch_one(pool)
                .await
                .unwrap();
        let machine =
            machine.unwrap_or_else(|| panic!("round {round}: the daemon lost its computer"));
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT daemon_device_id FROM machines WHERE id = $1")
                .bind(machine)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(back.device.id), "round {round}");
    }
}

// ---------------------------------------------------------------------------
// Relay liveness, sessions and restarts over a real socket (ADR-089)
// ---------------------------------------------------------------------------

/// Serves the real router on a free port until `stop` resolves, through the
/// same graceful path as the binary.
async fn serve_relay(
    state: &AppState,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(rein_connect::serve_until(listener, state.clone(), stop));
    (format!("ws://{address}"), server)
}

fn is_snapshot(event: &rein_protocol::RelayServerEvent) -> bool {
    matches!(event, rein_protocol::RelayServerEvent::Snapshot { .. })
}

/// Waits until the relay has registered and served this socket: it echoes a
/// relay ping only from inside the socket's read loop.
async fn synced<S>(socket: &mut S)
where
    S: futures::Stream<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + futures::Sink<tokio_tungstenite::tungstenite::Message>
        + Unpin,
    <S as futures::Sink<tokio_tungstenite::tungstenite::Message>>::Error: std::fmt::Debug,
{
    use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
    send_frame(
        socket,
        &RelayFrame {
            conn_id: "sync".into(),
            kind: RelayFrameKind::Ping,
            payload: b"sync".to_vec(),
        },
    )
    .await;
    next_event(socket, |event| {
        matches!(event, RelayServerEvent::Frame { frame }
            if frame.kind == RelayFrameKind::Ping && frame.conn_id == "sync")
    })
    .await;
}

fn presence_of(
    machine_id: Uuid,
    online: bool,
) -> impl Fn(&rein_protocol::RelayServerEvent) -> bool {
    move |event| {
        matches!(event, rein_protocol::RelayServerEvent::Presence { presence }
            if presence.machine_id == machine_id.to_string() && presence.online == online)
    }
}

async fn listed_machine(state: &AppState, actor: &Actor, machine_id: Uuid) -> serde_json::Value {
    let (status, body) = send(
        state,
        request(Method::GET, "/v1/machines", Some(actor), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array()
        .unwrap()
        .iter()
        .find(|machine| machine["id"] == machine_id.to_string())
        .cloned()
        .expect("the machine is listed")
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn machines_say_since_when_a_daemon_is_online_and_when_it_was_last_seen() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("seen"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    let (base, _server) = serve_relay(&state, std::future::pending()).await;

    // Never connected: neither time is known.
    let machine = listed_machine(&state, &phone, machine_id).await;
    assert_eq!(machine["online"], false);
    assert!(machine.get("last_seen_at").is_none(), "{machine}");
    assert!(machine.get("online_since").is_none(), "{machine}");

    // The phone watches presence pushes; each step below waits for the push
    // the relay sends after its presence write, never for a clock.
    let mut watcher = relay_socket(&base, &phone).await;
    synced(&mut watcher).await;

    let mut socket = relay_socket(&base, &daemon).await;
    next_event(&mut watcher, presence_of(machine_id, true)).await;
    let machine = listed_machine(&state, &phone, machine_id).await;
    assert_eq!(machine["online"], true);
    let since: chrono::DateTime<Utc> =
        serde_json::from_value(machine["online_since"].clone()).expect("online_since");

    socket.close(None).await.unwrap();
    let rein_protocol::RelayServerEvent::Presence { presence } =
        next_event(&mut watcher, presence_of(machine_id, false)).await
    else {
        unreachable!()
    };
    assert_eq!(presence.online_since, None);
    let pushed = presence
        .last_seen_at
        .expect("an offline push says since when");
    let machine = listed_machine(&state, &phone, machine_id).await;
    assert_eq!(machine["online"], false);
    assert!(machine.get("online_since").is_none(), "{machine}");
    let last: chrono::DateTime<Utc> =
        serde_json::from_value(machine["last_seen_at"].clone()).expect("last_seen_at");
    assert_eq!(last, pushed, "the list and the push disagree");
    assert!(last >= since, "{machine}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_heartbeat_only_moves_an_online_daemons_last_seen_forward() {
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("beat")).await;
    let (device, user, machine) = (daemon.device.id, daemon.user.id, daemon.device.machine_id);
    let at = |secs: i64| chrono::DateTime::<Utc>::from_timestamp(1_800_000_000 + secs, 0).unwrap();
    let seen = || async { state.store.presence_last_seen(device).await.unwrap() };

    state
        .store
        .set_presence(device, user, machine, true, at(0))
        .await
        .unwrap();
    state.store.touch_presence(device, at(60)).await.unwrap();
    assert_eq!(seen().await, Some(at(60)));
    // A late heartbeat never moves it back.
    state.store.touch_presence(device, at(30)).await.unwrap();
    assert_eq!(seen().await, Some(at(60)));
    // Once offline, a stray heartbeat changes nothing.
    state
        .store
        .set_presence(device, user, machine, false, at(90))
        .await
        .unwrap();
    state.store.touch_presence(device, at(120)).await.unwrap();
    assert_eq!(seen().await, Some(at(90)));

    let other = actor(&state, ConnectDeviceKind::Daemon, Some("online")).await;
    state
        .store
        .set_presence(
            other.device.id,
            other.user.id,
            other.device.machine_id,
            true,
            at(0),
        )
        .await
        .unwrap();
    for (id, seconds) in [(device, 180), (other.device.id, 60), (other.device.id, 30)] {
        state
            .relay
            .queue_heartbeat(&state.store, id, Uuid::now_v7(), at(seconds));
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.relay.heartbeats_written() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("presence batch");
    assert_eq!(seen().await, Some(at(90)));
    assert_eq!(
        state
            .store
            .presence_last_seen(other.device.id)
            .await
            .unwrap(),
        Some(at(60))
    );
    assert_eq!(state.relay.heartbeats_written(), 1);
    assert_eq!(state.relay.heartbeats_failed(), 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_open_to_an_offline_daemon_fails_at_once_under_its_conn_id() {
    use rein_protocol::{RelayFrame, RelayServerEvent, RelayService};
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let offline =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("asleep"), &subject).await;
    let peer = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("awake"), &subject).await;
    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut socket = relay_socket(&base, &peer).await;
    next_event(&mut socket, is_snapshot).await;

    send_frame(
        &mut socket,
        &RelayFrame::open_service(
            "conn-asleep",
            offline.device.machine_id.unwrap().to_string(),
            RelayService::SecureMcp,
        ),
    )
    .await;
    let RelayServerEvent::Error { conn_id, error } = next_event(&mut socket, is_error).await else {
        unreachable!()
    };
    assert_eq!(conn_id.as_deref(), Some("conn-asleep"));
    assert_eq!(error.code, "daemon_offline");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_tabs_of_one_device_both_reach_the_daemon() {
    use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("tabs"), &subject).await;
    let browser = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    sqlx::query("INSERT INTO machine_devices (machine_id, device_id) VALUES ($1, $2)")
        .bind(machine_id)
        .bind(browser.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut host = relay_socket(&base, &daemon).await;
    next_event(&mut host, is_snapshot).await;
    let mut tab_a = relay_socket(&base, &browser).await;
    synced(&mut tab_a).await;
    let mut tab_b = relay_socket(&base, &browser).await;
    synced(&mut tab_b).await;
    assert_eq!(state.relay.sockets_of(browser.device.id).await, 2);

    for (tab, conn_id) in [(&mut tab_a, "tab-a"), (&mut tab_b, "tab-b")] {
        send_frame(tab, &RelayFrame::open(conn_id, machine_id.to_string())).await;
        let RelayServerEvent::Frame { frame } = next_event(&mut host, is_open).await else {
            unreachable!()
        };
        assert_eq!(frame.conn_id, conn_id);
    }
    let data_for = |conn_id: &'static str| {
        move |event: &RelayServerEvent| {
            matches!(event, RelayServerEvent::Frame { frame }
                if frame.kind == RelayFrameKind::Data && frame.conn_id == conn_id)
        }
    };
    send_frame(&mut host, &RelayFrame::data("tab-b", b"to b".to_vec())).await;
    send_frame(&mut host, &RelayFrame::data("tab-a", b"to a".to_vec())).await;
    let RelayServerEvent::Frame { frame } = next_event(&mut tab_a, data_for("tab-a")).await else {
        unreachable!()
    };
    assert_eq!(frame.payload, b"to a");
    let RelayServerEvent::Frame { frame } = next_event(&mut tab_b, data_for("tab-b")).await else {
        unreachable!()
    };
    assert_eq!(frame.payload, b"to b");
    assert!(state.relay.online(browser.device.id).await);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn frames_pipelined_behind_an_open_reach_the_daemon_after_it_in_order() {
    use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
    // The open is authorised off the socket's read loop (ADR-218); the first
    // Noise message and a close a client sends right behind it must still
    // reach the daemon after the open, in order, and never as "no session".
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("pipeline"),
        &subject,
    )
    .await;
    let browser = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    sqlx::query("INSERT INTO machine_devices (machine_id, device_id) VALUES ($1, $2)")
        .bind(machine_id)
        .bind(browser.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut host = relay_socket(&base, &daemon).await;
    next_event(&mut host, is_snapshot).await;
    let mut tab = relay_socket(&base, &browser).await;
    synced(&mut tab).await;

    send_frame(&mut tab, &RelayFrame::open("piped", machine_id.to_string())).await;
    for n in 0..3u8 {
        send_frame(&mut tab, &RelayFrame::data("piped", vec![n; 4])).await;
    }
    send_frame(&mut tab, &RelayFrame::close("piped")).await;
    let mut seen = Vec::new();
    while seen.len() < 5 {
        let RelayServerEvent::Frame { frame } = next_event(
            &mut host,
            |event| matches!(event, RelayServerEvent::Frame { frame } if frame.conn_id == "piped"),
        )
        .await
        else {
            unreachable!()
        };
        seen.push(match frame.kind {
            RelayFrameKind::Data => format!("data:{}", frame.payload[0]),
            kind => format!("{kind:?}"),
        });
    }
    assert_eq!(seen, ["Open", "data:0", "data:1", "data:2", "Close"]);
    // Nothing was answered as a missing session.
    send_frame(
        &mut tab,
        &RelayFrame {
            conn_id: "after".into(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        },
    )
    .await;
    let event = next_event(&mut tab, |event| {
        matches!(event, RelayServerEvent::Error { .. })
            || matches!(event, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Ping)
    })
    .await;
    assert!(
        matches!(event, RelayServerEvent::Frame { .. }),
        "the client got an error: {event:?}"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_conn_id_closed_and_reopened_while_its_open_is_authorised_reaches_the_daemon_in_order() {
    use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
    // ADR-089 lets a client reuse a closed conn_id. Open, data, close, open
    // again and more data, all sent while the first open's authorisation is
    // still held (ADR-218): the daemon gets every frame, in the order sent,
    // and the client is refused nothing.
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("reopen"), &subject).await;
    let browser = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    sqlx::query("INSERT INTO machine_devices (machine_id, device_id) VALUES ($1, $2)")
        .bind(machine_id)
        .bind(browser.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut host = relay_socket(&base, &daemon).await;
    next_event(&mut host, is_snapshot).await;
    let mut tab = relay_socket(&base, &browser).await;
    synced(&mut tab).await;

    // Every open authorisation on the relay is held, so the first open
    // waits before its database check.
    let permits = Arc::clone(state.relay.open_authorisations());
    let all = permits.available_permits() as u32;
    let held = permits.acquire_many_owned(all).await.unwrap();
    for frame in [
        RelayFrame::open("again", machine_id.to_string()),
        RelayFrame::data("again", vec![1; 4]),
        RelayFrame::close("again"),
        RelayFrame::open("again", machine_id.to_string()),
        RelayFrame::data("again", vec![2; 4]),
    ] {
        send_frame(&mut tab, &frame).await;
    }
    // A ping behind them is answered while the open still waits, so the
    // relay has read them all.
    send_frame(
        &mut tab,
        &RelayFrame {
            conn_id: "read".into(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        },
    )
    .await;
    let event = next_event(&mut tab, |event| {
        matches!(event, RelayServerEvent::Error { .. })
            || matches!(event, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Ping)
    })
    .await;
    assert!(
        matches!(event, RelayServerEvent::Frame { .. }),
        "the reopen was refused: {event:?}"
    );
    assert!(!state.relay.has_session("again"), "the open ran while held");
    drop(held);

    let mut seen = Vec::new();
    while seen.len() < 5 {
        let RelayServerEvent::Frame { frame } = next_event(
            &mut host,
            |event| matches!(event, RelayServerEvent::Frame { frame } if frame.conn_id == "again"),
        )
        .await
        else {
            unreachable!()
        };
        seen.push(match frame.kind {
            RelayFrameKind::Data => format!("data:{}", frame.payload[0]),
            kind => format!("{kind:?}"),
        });
    }
    assert_eq!(seen, ["Open", "data:1", "Close", "Open", "data:2"]);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !state.relay.has_session("again") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the second session is registered");
    // Nothing was answered as an error.
    send_frame(
        &mut tab,
        &RelayFrame {
            conn_id: "after".into(),
            kind: RelayFrameKind::Ping,
            payload: Vec::new(),
        },
    )
    .await;
    let event = next_event(&mut tab, |event| {
        matches!(event, RelayServerEvent::Error { .. })
            || matches!(event, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Ping)
    })
    .await;
    assert!(
        matches!(event, RelayServerEvent::Frame { .. }),
        "the client got an error: {event:?}"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_stopping_relay_closes_sockets_with_1012_and_exits() {
    use futures::StreamExt as _;
    use tokio_tungstenite::tungstenite::Message;
    let state = test_state().await;
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("restart")).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = relay_socket(&base, &daemon).await;
    next_event(&mut socket, is_snapshot).await;

    stop.send(()).unwrap();
    let close = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(frame))) => return frame,
                Some(Ok(_)) => {}
                other => panic!("the socket ended without a close frame: {other:?}"),
            }
        }
    })
    .await
    .expect("a close frame")
    .expect("a close code");
    assert_eq!(u16::from(close.code), 1012);
    assert_eq!(close.reason.as_str(), "relay_restarting");
    tokio::time::timeout(Duration::from_secs(11), server)
        .await
        .expect("the relay exited within its drain")
        .unwrap()
        .unwrap();
}

// ---------------------------------------------------------------------------
// A desktop approves its own computer's sign-in (ADR-096)
// ---------------------------------------------------------------------------

/// A user code in the provider's shape, made fresh for each grant.
fn fresh_user_code() -> String {
    let raw: String = random_b64(12)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_uppercase)
        .take(8)
        .collect();
    format!("{}-{}", &raw[..4], &raw[4..])
}

/// A pending grant as a daemon's `device/start` leaves it, for a fresh key
/// (or `proof_key`, when given). Returns the grant id and its code.
async fn pending_grant(
    state: &AppState,
    kind: ConnectDeviceKind,
    proof_key: Option<Vec<u8>>,
) -> (Uuid, String) {
    let proof = proof_key.unwrap_or_else(|| {
        let seed: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
        SigningKey::from_bytes(&seed)
            .verifying_key()
            .as_bytes()
            .to_vec()
    });
    let user_code = fresh_user_code();
    let device_code = random_b64(16);
    let machine_name = format!("desk-{}", &Uuid::now_v7().simple().to_string()[..8]);
    let grant = state
        .store
        .create_device_grant(rein_connect::store::NewDeviceGrant {
            provider_id: "test",
            device_code: &device_code,
            user_code: &user_code,
            verification_uri: "https://idp.test/device",
            verification_uri_complete: None,
            interval_secs: 5,
            expires_in: 600,
            device: &rein_connect::store::NewDevice {
                kind,
                name: machine_name.clone(),
                proof_public_key: proof,
                noise_static_public_key: Some(random_bytes(32)),
                platform: Some("windows".to_string()),
                machine_name: Some(machine_name),
            },
        })
        .await
        .unwrap();
    (grant.id, user_code)
}

fn approve(actor: &Actor, grant_id: Uuid, user_code: &str) -> Request<Body> {
    request(
        Method::POST,
        "/v1/auth/device/approve",
        Some(actor),
        Some(serde_json::json!({"grant_id": grant_id.to_string(), "user_code": user_code})),
    )
}

fn grant_poll(grant_id: Uuid) -> Request<Body> {
    request(
        Method::POST,
        "/v1/auth/device/poll",
        None,
        Some(serde_json::json!({"grant_id": grant_id.to_string()})),
    )
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_desktop_approves_its_computers_grant_and_the_daemon_collects_tokens() {
    let state = test_state().await;
    let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;

    // The code is compared without regard to case or the dash.
    let typed = user_code.to_lowercase().replace('-', "");
    let (status, body) = send(&state, approve(&desktop, grant_id, &typed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["kind"], "daemon", "{body}");
    let device_id = body["device"]["id"].as_str().unwrap().to_owned();
    let machine_id = body["device"]["machine_id"]
        .as_str()
        .expect("the daemon has a machine")
        .to_owned();

    // The daemon's ordinary poll collects tokens, as after a provider
    // approval, for the desktop's account.
    let (status, first) = send(&state, grant_poll(grant_id)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "approved", "{first}");
    assert_eq!(first["user"]["id"], desktop.user.id.to_string(), "{first}");
    assert_eq!(first["device"]["id"], device_id, "{first}");
    assert_eq!(first["device"]["kind"], "daemon", "{first}");
    assert!(
        first["tokens"]["access_token"].as_str().is_some(),
        "{first}"
    );

    // A repeated poll is idempotent: the same session, not a second one.
    let (status, again) = send(&state, grant_poll(grant_id)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["status"], "approved", "{again}");
    assert_eq!(
        again["tokens"]["refresh_token"],
        first["tokens"]["refresh_token"]
    );
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE device_id = $1")
        .bind(Uuid::parse_str(&device_id).unwrap())
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(sessions, 1);

    // The machine belongs to the desktop's account and is listed there.
    let machine = state
        .store
        .machine(Uuid::parse_str(&machine_id).unwrap())
        .await
        .unwrap();
    assert_eq!(machine.user_id, desktop.user.id);
    let (status, machines) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&desktop), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{machines}");
    assert!(
        machines
            .as_array()
            .unwrap()
            .iter()
            .any(|machine| machine["id"] == machine_id),
        "{machines}"
    );

    // The same account approving again (a retried request) gets the same
    // device back and registers nothing new.
    let (status, body) = send(&state, approve(&desktop, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], device_id, "{body}");

    // A provider approval that arrives afterwards changes nothing: the grant
    // keeps the first approval.
    let raced = state
        .store
        .approve_device_grant(
            grant_id,
            desktop.user.id,
            desktop.device.id,
            Uuid::now_v7(),
            b"never stored",
        )
        .await
        .unwrap();
    assert!(!raced);

    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'auth.device_approved'
         AND actor_device_id = $1 AND target_id = $2",
    )
    .bind(desktop.device.id)
    .bind(&device_id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert!(audited >= 1);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn approving_a_grant_refuses_every_case_it_must() {
    let state = test_state().await;
    let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;

    // A wrong code, and a grant that does not exist.
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let (status, body) = send(&state, approve(&desktop, grant_id, &fresh_user_code())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "grant_code_mismatch", "{body}");
    let (status, body) = send(&state, approve(&desktop, Uuid::now_v7(), &user_code)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "grant_not_found", "{body}");

    // Any app may approve (ADR-121), but a computer may not approve another.
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("other")).await;
    let (status, body) = send(&state, approve(&daemon, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "app_required", "{body}");

    // Only a computer's grant: a viewer's sign-in is never approved this way.
    let (viewer_grant, viewer_code) = pending_grant(&state, ConnectDeviceKind::Desktop, None).await;
    let (status, body) = send(&state, approve(&desktop, viewer_grant, &viewer_code)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "grant_not_daemon", "{body}");

    // An expired grant.
    let (expired, expired_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    sqlx::query(
        "UPDATE device_authorizations SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(expired)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(&state, approve(&desktop, expired, &expired_code)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "grant_expired", "{body}");

    // A grant another account already approved.
    let (status, body) = send(&state, approve(&desktop, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stranger = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (status, body) = send(&state, approve(&stranger, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "grant_already_approved", "{body}");
    assert!(
        !body.to_string().contains(&desktop.user.id.to_string()),
        "the refusal must not name the other account: {body}"
    );

    // A key whose device was revoked is never registered again.
    let revoked = actor(&state, ConnectDeviceKind::Daemon, Some("revoked")).await;
    state
        .store
        .revoke_device(revoked.user.id, revoked.device.id)
        .await
        .unwrap();
    let (grant, code) = pending_grant(
        &state,
        ConnectDeviceKind::Daemon,
        Some(revoked.device.proof_public_key.clone()),
    )
    .await;
    let (status, body) = send(&state, approve(&desktop, grant, &code)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
    let (status, body) = send(&state, grant_poll(grant)).await;
    assert_ne!(body["status"], "approved", "{status} {body}");

    // Refusals are audited against the caller.
    let refused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'auth.device_approve_refused'
         AND actor_device_id = $1",
    )
    .bind(desktop.device.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert!(refused >= 4, "{refused}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn approving_grants_is_rate_limited_per_account() {
    let state = test_state_with(|config| config.rate_limits.auth_per_minute = 2).await;
    let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (grant_id, _) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    for _ in 0..2 {
        let (status, body) = send(&state, approve(&desktop, grant_id, &fresh_user_code())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let (status, body) = send(&state, approve(&desktop, grant_id, &fresh_user_code())).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn guessing_computer_codes_is_rate_limited_per_address_too() {
    let state = test_state_with(|config| {
        config.rate_limits.auth_per_minute = 3;
        config.trust_forwarded_for = true;
    })
    .await;
    // Two accounts, as one guesser would make, behind one address.
    let first = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let second = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let lookup = |actor: &Actor, address: &str| {
        let mut request = by_code("/v1/auth/device/lookup", actor, &fresh_user_code());
        request
            .headers_mut()
            .insert("x-forwarded-for", address.parse().unwrap());
        request
    };
    let address = "203.0.113.7";
    for _ in 0..2 {
        let (status, body) = send(&state, lookup(&first, address)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    let (status, body) = send(&state, lookup(&second, address)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // The second account has budget left; the address has none.
    let (status, body) = send(&state, lookup(&second, address)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    // Approving by code spends the same budget.
    let mut by_code_approve = by_code("/v1/auth/device/approve", &second, &fresh_user_code());
    by_code_approve
        .headers_mut()
        .insert("x-forwarded-for", address.parse().unwrap());
    let (status, body) = send(&state, by_code_approve).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    // Another address is not held back by this one (the first account
    // still has one ask left of its own).
    let (status, body) = send(&state, lookup(&first, "198.51.100.4")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // A desktop approving its own computer names a grant id, which can't be
    // guessed: the spent address budget doesn't hold it back, so wrong codes
    // from one address can't stall desktop sign-ins behind it.
    let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let mut own = approve(&desktop, Uuid::now_v7(), &fresh_user_code());
    own.headers_mut()
        .insert("x-forwarded-for", address.parse().unwrap());
    let (status, body) = send(&state, own).await;
    assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

/// A provider token endpoint that says it has received a poll, then holds
/// its answer until the test lets it go.
struct HeldTokenAnswer {
    arrived: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    answer: serde_json::Value,
}

impl wiremock::Respond for HeldTokenAnswer {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        // wiremock serves from its own thread, so holding here blocks only
        // the mock provider.
        let _ = self.arrived.lock().unwrap().send(());
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        ResponseTemplate::new(400).set_body_json(self.answer.clone())
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_provider_answer_never_overwrites_a_desktop_approval() {
    for answer in ["access_denied", "expired_token"] {
        let idp = MockServer::start().await;
        let issuer = idp.uri();
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "jwks_uri": format!("{issuer}/jwks"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            })))
            .mount(&idp)
            .await;
        Mock::given(method("GET"))
            .and(path("/jwks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"keys": []})))
            .mount(&idp)
            .await;
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(HeldTokenAnswer {
                arrived: std::sync::Mutex::new(arrived_tx),
                release: std::sync::Mutex::new(release_rx),
                answer: serde_json::json!({"error": answer}),
            })
            .mount(&idp)
            .await;
        let state = test_state_with(|config| {
            config.providers.push(rein_connect::config::ProviderConfig {
                id: "test".to_string(),
                display_name: "Test".to_string(),
                issuer: issuer.clone(),
                client_id: "rein-test".to_string(),
                client_secret: None,
                scopes: vec!["openid".to_string()],
                redirect_uris: vec!["rein://callback".to_string()],
                device_grant: true,
            });
        })
        .await;
        let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;
        let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;

        // The daemon's poll reads the grant while it is pending and asks the
        // provider; the desktop approves while the provider's answer is out.
        let poll = tokio::spawn({
            let state = state.clone();
            async move { send(&state, grant_poll(grant_id)).await }
        });
        tokio::task::spawn_blocking(move || arrived_rx.recv_timeout(Duration::from_secs(30)))
            .await
            .unwrap()
            .expect("the poll reached the provider");
        let (status, body) = send(&state, approve(&desktop, grant_id, &user_code)).await;
        assert_eq!(status, StatusCode::OK, "{answer}: {body}");
        release_tx.send(()).unwrap();

        // The provider's answer lost: the poll hands out the approval.
        let (status, polled) = poll.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{answer}: {polled}");
        assert_eq!(polled["status"], "approved", "{answer}: {polled}");
        assert_eq!(
            polled["user"]["id"],
            desktop.user.id.to_string(),
            "{answer}: {polled}"
        );
        assert!(polled["tokens"]["access_token"].as_str().is_some());
        let grant = state.store.device_grant(grant_id).await.unwrap();
        assert_eq!(grant.status, "approved", "{answer}");

        // And the store refuses the transition outright.
        assert!(
            !state
                .store
                .end_pending_device_grant(grant_id, "denied")
                .await
                .unwrap()
        );
        let (status, again) = send(&state, grant_poll(grant_id)).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["status"], "approved", "{again}");
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn every_refused_approval_is_audited() {
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let desktop = actor(&state, ConnectDeviceKind::Desktop, None).await;
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;

    let refusals = |device_id: Uuid, code: &'static str| {
        let pool = state.store.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE action = 'auth.device_approve_refused'
                 AND actor_device_id = $1 AND metadata->>'code' = $2",
            )
            .bind(device_id)
            .bind(code)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    // Not an app: refused before the grant is read, and still audited.
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("refused")).await;
    let (status, body) = send(&state, approve(&daemon, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "app_required", "{body}");
    assert_eq!(refusals(daemon.device.id, "app_required").await, 1);
    // A phone of another account approves nothing it cannot name.
    let (status, body) = send(&state, approve(&phone, grant_id, &fresh_user_code())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "grant_code_mismatch", "{body}");
    assert_eq!(refusals(phone.device.id, "grant_code_mismatch").await, 1);

    // A malformed grant id.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/device/approve",
            Some(&desktop),
            Some(serde_json::json!({"grant_id": "not-a-grant", "user_code": user_code})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "grant_invalid", "{body}");
    assert_eq!(refusals(desktop.device.id, "grant_invalid").await, 1);
}

// ---------------------------------------------------------------------------
// A headless computer approved from any device; new-device alerts and
// approval (ADR-121)
// ---------------------------------------------------------------------------

fn by_code(path: &str, actor: &Actor, user_code: &str) -> Request<Body> {
    request(
        Method::POST,
        path,
        Some(actor),
        Some(serde_json::json!({"user_code": user_code})),
    )
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_phone_approves_a_headless_computer_by_the_code_it_printed() {
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let typed = user_code.to_lowercase().replace('-', " ");

    // The phone learns which computer waits with that code.
    let (status, found) = send(&state, by_code("/v1/auth/device/lookup", &phone, &typed)).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["grant_id"], grant_id.to_string(), "{found}");
    assert_eq!(found["user_code"], user_code, "{found}");
    assert_eq!(found["platform"], "windows", "{found}");
    assert!(found["machine_name"].as_str().is_some(), "{found}");

    // And approves it by the code alone.
    let (status, body) = send(&state, by_code("/v1/auth/device/approve", &phone, &typed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["kind"], "daemon", "{body}");
    let machine_id = Uuid::parse_str(body["device"]["machine_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        state.store.machine(machine_id).await.unwrap().user_id,
        phone.user.id
    );
    // The phone does not run on that computer (ADR-100's host link).
    let host: Option<Uuid> =
        sqlx::query_scalar("SELECT host_machine_id FROM devices WHERE id = $1")
            .bind(phone.device.id)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_eq!(host, None);
    // The daemon's poll collects its tokens as usual.
    let (status, polled) = send(&state, grant_poll(grant_id)).await;
    assert_eq!(status, StatusCode::OK, "{polled}");
    assert_eq!(polled["status"], "approved", "{polled}");

    // An approved, unknown or expired code is not found, alike.
    let (status, body) = send(
        &state,
        by_code("/v1/auth/device/lookup", &phone, &user_code),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "grant_not_found", "{body}");
    let (status, body) = send(
        &state,
        by_code("/v1/auth/device/approve", &phone, &fresh_user_code()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "grant_not_found", "{body}");
    let (expired, expired_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    sqlx::query(
        "UPDATE device_authorizations SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(expired)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(
        &state,
        by_code("/v1/auth/device/lookup", &phone, &expired_code),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // A computer may not look one up either.
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("looker")).await;
    let (_, code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let (status, body) = send(&state, by_code("/v1/auth/device/lookup", &daemon, &code)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "app_required", "{body}");
}

/// Signs another device in to `subject`'s account and gives it a session.
async fn another_device(state: &AppState, kind: ConnectDeviceKind, subject: &str) -> Actor {
    actor_with_subject(state, kind, None, subject).await
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_new_device_on_an_account_is_queued_for_an_alert_once() {
    let state = test_state().await;
    // A store of its own, so the relay's alert task does not drain the queue.
    let store = rein_connect::store::Store::from_pool(state.store.pool().clone());
    let subject = Uuid::now_v7().to_string();
    let login = |proof: Vec<u8>, kind: ConnectDeviceKind| {
        let store = store.clone();
        let subject = subject.clone();
        async move {
            store
                .complete_login(
                    "test",
                    "https://idp.test",
                    &subject,
                    None,
                    true,
                    None,
                    None,
                    serde_json::json!({}),
                    rein_connect::store::NewDevice {
                        kind,
                        name: "Pixel 9".into(),
                        proof_public_key: proof,
                        noise_static_public_key: Some(random_bytes(32)),
                        platform: Some("android".into()),
                        machine_name: None,
                    },
                )
                .await
                .unwrap()
        }
    };
    let pending = |store: rein_connect::store::Store| async move {
        tokio::time::timeout(std::time::Duration::from_millis(200), async move {
            store.new_sign_ins().next().await
        })
        .await
        .ok()
    };
    // The account's first device alerts nobody.
    let (_, _) = login(random_bytes(32), ConnectDeviceKind::Desktop).await;
    assert_eq!(pending(store.clone()).await, None);
    // A second device is news, once.
    let phone_key = random_bytes(32);
    let (user, phone) = login(phone_key.clone(), ConnectDeviceKind::Mobile).await;
    let queued = pending(store.clone()).await.expect("an alert");
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].user_id, user.id);
    assert_eq!(queued[0].device_id, phone.id);
    assert_eq!(queued[0].approval_code, None);
    // The same key signing in again is not.
    login(phone_key, ConnectDeviceKind::Mobile).await;
    assert_eq!(pending(store.clone()).await, None);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_computer_approved_by_code_is_queued_for_an_alert() {
    let state = test_state().await;
    // A store of its own, so the relay's alert task does not drain the queue.
    let store = rein_connect::store::Store::from_pool(state.store.pool().clone());
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let pending = |store: rein_connect::store::Store| async move {
        tokio::time::timeout(std::time::Duration::from_millis(200), async move {
            store.new_sign_ins().next().await
        })
        .await
        .ok()
    };
    let approve = |grant_id: Uuid, user_code: String, on_this_computer: bool| {
        let store = store.clone();
        let state = state.clone();
        let approver = rein_connect::store::GrantApprover {
            user_id: phone.user.id,
            device_id: phone.device.id,
            on_this_computer,
        };
        async move {
            store
                .approve_grant_for_user(
                    &state.config,
                    &state.envelope,
                    grant_id,
                    &user_code,
                    approver,
                )
                .await
                .unwrap()
        }
    };

    // A phone approving a computer by the code it printed: the person may
    // have been talked into someone else's code, so the account hears.
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let computer = approve(grant_id, user_code.clone(), false).await;
    let queued = pending(store.clone()).await.expect("an alert");
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].user_id, phone.user.id);
    assert_eq!(queued[0].device_id, computer.id);
    assert_eq!(queued[0].kind, "daemon");
    assert_eq!(queued[0].name, computer.name);
    assert_eq!(queued[0].approval_code, None);
    // Approving the same grant again is not news.
    approve(grant_id, user_code, false).await;
    assert_eq!(pending(store.clone()).await, None);

    // The desktop app approving the daemon on its own computer (ADR-096)
    // alerts nobody: its own sign-in did.
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    approve(grant_id, user_code, true).await;
    assert_eq!(pending(store.clone()).await, None);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn approval_codes_reach_only_the_apps_that_can_approve() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = another_device(&state, ConnectDeviceKind::Desktop, &subject).await;
    let computer =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("box"), &subject).await;
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/account/settings",
            Some(&desktop),
            Some(serde_json::json!({"require_device_approval": true})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let phone = another_device(&state, ConnectDeviceKind::Mobile, &subject).await;
    let browser = another_device(&state, ConnectDeviceKind::Web, &subject).await;

    // An app already in sees every waiting device and its code.
    let (_, seen) = send(&state, request(Method::GET, "/v1/me", Some(&desktop), None)).await;
    assert_eq!(seen["waiting"].as_array().map(Vec::len), Some(2), "{seen}");

    // A waiting device sees its own code and itself, nothing of the rest of
    // the account: not the other device's code, not the account's devices.
    for (waiting, other) in [(&phone, &browser), (&browser, &phone)] {
        let (status, me) = send(&state, request(Method::GET, "/v1/me", Some(waiting), None)).await;
        assert_eq!(status, StatusCode::OK, "{me}");
        let codes = me["waiting"].as_array().expect("waiting").clone();
        assert_eq!(codes.len(), 1, "{me}");
        assert_eq!(codes[0]["device_id"], waiting.device.id.to_string(), "{me}");
        let devices = me["devices"].as_array().expect("devices").clone();
        assert_eq!(devices.len(), 1, "{me}");
        assert_eq!(devices[0]["id"], waiting.device.id.to_string(), "{me}");
        assert!(
            !me.to_string().contains(&other.device.id.to_string()),
            "{me}"
        );
        assert!(
            !me.to_string().contains(&desktop.device.id.to_string()),
            "{me}"
        );
    }

    // A computer cannot approve, so it is told no codes.
    let (status, me) = send(
        &state,
        request(Method::GET, "/v1/me", Some(&computer), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert!(me.get("waiting").is_none(), "{me}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_device_waiting_for_approval_is_told_so_every_time_and_takes_no_replay_room() {
    // A waiting device's proofs are checked for approval before they are
    // remembered (ADR-218): the same signed request, or the same relay
    // upgrade, sent twice is refused as waiting both times, never as a
    // replay, and leaves nothing in the replay cache.
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = another_device(&state, ConnectDeviceKind::Desktop, &subject).await;
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/account/settings",
            Some(&desktop),
            Some(serde_json::json!({"require_device_approval": true})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let phone = another_device(&state, ConnectDeviceKind::Mobile, &subject).await;
    let remembered = state.replay.len();

    let headers = phone.headers(Method::GET, "/v1/machines");
    for attempt in 0..2 {
        let mut builder = Request::builder().method(Method::GET).uri("/v1/machines");
        for (name, value) in &headers {
            builder = builder.header(name, value);
        }
        let (status, body) = send(&state, builder.body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "attempt {attempt}: {body}");
        assert_eq!(
            body["code"], "device_approval_pending",
            "attempt {attempt}: {body}"
        );
    }
    assert_eq!(
        state.replay.len(),
        remembered,
        "a waiting device's proof was remembered"
    );

    let (base, server) = serve_relay(&state, std::future::pending()).await;
    let timestamp = Utc::now().timestamp();
    let nonce = random_b64(16);
    let proof = SigningKey::from_bytes(&phone.seed)
        .sign(canonical_proof("GET", "/relay", timestamp, &nonce).as_bytes())
        .to_bytes();
    let url = format!(
        "{base}/relay?access_token={}&proof={}&timestamp={timestamp}&nonce={nonce}",
        phone.access,
        b64(&proof),
    );
    for attempt in 0..2 {
        match tokio_tungstenite::connect_async(url.clone()).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(
                    response.status(),
                    StatusCode::FORBIDDEN,
                    "attempt {attempt}"
                );
                let body: serde_json::Value =
                    serde_json::from_slice(response.body().as_deref().expect("an error body"))
                        .unwrap();
                assert_eq!(
                    body["code"], "device_approval_pending",
                    "attempt {attempt}: {body}"
                );
            }
            Err(other) => panic!("attempt {attempt}: {other}"),
            Ok(_) => panic!("attempt {attempt}: a waiting device reached the relay"),
        }
    }
    assert_eq!(
        state.replay.len(),
        remembered,
        "a waiting device's upgrade proof was remembered"
    );
    assert!(!state.relay.online(phone.device.id).await);
    server.abort();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_new_device_waits_for_approval_when_the_account_asks() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = another_device(&state, ConnectDeviceKind::Desktop, &subject).await;
    let computer =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("box"), &subject).await;
    // What the computer's hello records: it admits devices the account vouches
    // for (ADR-097), so a device that is let in gets an account link.
    sqlx::query("UPDATE machines SET account_links = true WHERE id = $1")
        .bind(
            computer
                .device
                .machine_id
                .expect("the computer has a machine"),
        )
        .execute(state.store.pool())
        .await
        .unwrap();

    // The setting is off by default and any app turns it on.
    let (status, me) = send(&state, request(Method::GET, "/v1/me", Some(&desktop), None)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert!(me.get("require_device_approval").is_none(), "{me}");
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            "/v1/account/settings",
            Some(&desktop),
            Some(serde_json::json!({"require_device_approval": true})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // A new phone signs in and waits: it may read its account, nothing else.
    let phone = another_device(&state, ConnectDeviceKind::Mobile, &subject).await;
    let (status, me) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["require_device_approval"], true, "{me}");
    let waiting = me["waiting"].as_array().expect("waiting").clone();
    assert_eq!(waiting.len(), 1, "{me}");
    assert_eq!(waiting[0]["device_id"], phone.device.id.to_string());
    let code = waiting[0]["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 6);
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "device_approval_pending", "{body}");
    // No computer of the account vouches for it.
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_devices WHERE device_id = $1")
            .bind(phone.device.id)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_eq!(links, 0);
    // The desktop sees the same code, and a waiting device cannot approve.
    let (_, seen) = send(&state, request(Method::GET, "/v1/me", Some(&desktop), None)).await;
    assert_eq!(seen["waiting"][0]["code"], code, "{seen}");
    let approve_path = format!("/v1/devices/{}/approve", phone.device.id);
    let (status, _) = send(
        &state,
        request(Method::POST, &approve_path, Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The desktop approves it: it is in, and linked like any other device.
    let (status, body) = send(
        &state,
        request(Method::POST, &approve_path, Some(&desktop), None),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let links: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM machine_devices WHERE device_id = $1 AND origin = 'account'",
    )
    .bind(phone.device.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(links, 1);
    // Approving again finds nothing waiting.
    let (status, body) = send(
        &state,
        request(Method::POST, &approve_path, Some(&desktop), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // A device nobody approves in time is removed at its next request.
    let late = another_device(&state, ConnectDeviceKind::Web, &subject).await;
    sqlx::query(
        "UPDATE device_approvals SET expires_at = now() - interval '1 second' WHERE device_id = $1",
    )
    .bind(late.device.id)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&late), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked", "{body}");
    assert!(
        state
            .store
            .device(late.device.id)
            .await
            .unwrap()
            .revoked_at
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// Same-account devices reach the account's computers (ADR-097)
// ---------------------------------------------------------------------------

/// The link between a machine and a device: its scopes and origin, or `None`.
async fn link_row(
    state: &AppState,
    machine_id: Uuid,
    device_id: Uuid,
) -> Option<(Vec<String>, String)> {
    sqlx::query_as(
        "SELECT scopes, origin FROM machine_devices WHERE machine_id = $1 AND device_id = $2",
    )
    .bind(machine_id)
    .bind(device_id)
    .fetch_optional(state.store.pool())
    .await
    .unwrap()
}

fn default_scopes() -> Vec<String> {
    ["view", "approve", "terminal", "files", "admin"]
        .map(ToOwned::to_owned)
        .to_vec()
}

fn account_link() -> Option<(Vec<String>, String)> {
    Some((default_scopes(), "account".to_string()))
}

/// Signs an existing device in again with its own keys, as a second login
/// from the same install does: the login, then a new session.
async fn sign_in_again(state: &AppState, device: &Actor, subject: &str) {
    let (user, device) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Integration Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::parse(&device.device.kind).unwrap(),
                name: device.device.name.clone(),
                proof_public_key: device.device.proof_public_key.clone(),
                noise_static_public_key: device.device.noise_static_public_key.clone(),
                platform: device.device.platform.clone(),
                machine_name: None,
            },
        )
        .await
        .expect("sign in again");
    state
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
}

/// What a current daemon's relay hello says for its machine: it admits
/// devices the account vouches for.
async fn vouch(state: &AppState, daemon: &Actor) -> Uuid {
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    state
        .store
        .set_machine_account_links(machine_id, true)
        .await
        .unwrap();
    machine_id
}

type RelaySocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A daemon's relay socket that promises a hello and sends one naming
/// `features`, as a current daemon does.
async fn greeting_socket(base: &str, daemon: &Actor, features: &[&str]) -> RelaySocket {
    let timestamp = Utc::now().timestamp();
    let nonce = random_b64(16);
    let proof = SigningKey::from_bytes(&daemon.seed)
        .sign(canonical_proof("GET", "/relay", timestamp, &nonce).as_bytes())
        .to_bytes();
    let url = format!(
        "{base}/relay?access_token={}&proof={}&timestamp={timestamp}&nonce={nonce}&hello=1",
        daemon.access,
        b64(&proof),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("relay socket");
    send_frame(
        &mut socket,
        &rein_protocol::RelayFrame {
            conn_id: String::new(),
            kind: rein_protocol::RelayFrameKind::Hello,
            payload: serde_json::to_vec(&rein_protocol::RelayHello {
                features: features.iter().map(|feature| feature.to_string()).collect(),
            })
            .unwrap(),
        },
    )
    .await;
    socket
}

const CURRENT_DAEMON: &[&str] = &[
    rein_protocol::RELAY_FEATURE_GUEST_ADMISSION,
    rein_protocol::RELAY_FEATURE_ACCOUNT_LINKS,
];
const OLDER_DAEMON: &[&str] = &[rein_protocol::RELAY_FEATURE_GUEST_ADMISSION];

/// The next snapshot whose devices `want` accepts.
async fn snapshot_where(
    socket: &mut RelaySocket,
    want: impl Fn(&[rein_protocol::ConnectDevice]) -> bool,
) -> Vec<rein_protocol::ConnectDevice> {
    let event = next_event(socket, |event| {
        matches!(event, rein_protocol::RelayServerEvent::Snapshot { devices, .. } if want(devices))
    })
    .await;
    let rein_protocol::RelayServerEvent::Snapshot { devices, .. } = event else {
        unreachable!()
    };
    devices
}

fn lists(devices: &[rein_protocol::ConnectDevice], actor: &Actor) -> bool {
    let id = actor.device.id.to_string();
    devices.iter().any(|device| device.id == id)
}

async fn linked_machines(state: &AppState, actor: &Actor) -> Vec<serde_json::Value> {
    let (status, linked) = send(
        state,
        request(Method::GET, "/v1/machines?linked=true", Some(actor), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    linked.as_array().unwrap().clone()
}

async fn logout(state: &AppState, actor: &Actor) {
    let (status, body) = send(
        state,
        request(
            Method::POST,
            "/v1/auth/logout",
            Some(actor),
            Some(serde_json::json!({})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn signed_in_devices_are_linked_once_their_computer_says_it_admits_them() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("late-pc"), &subject).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");

    // Enrolled, but its daemon has not said it admits account devices: the
    // account links nothing and vouches for nothing, as before ADR-097.
    assert_eq!(link_row(&state, machine_id, phone.device.id).await, None);
    assert!(linked_machines(&state, &phone).await.is_empty());

    // A current daemon connects and says hello: the account's signed-in
    // clients are linked with every scope (ADR-289), and the daemon gets
    // them, vouched for, in a fresh snapshot.
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    let devices = snapshot_where(&mut socket, |devices| devices.len() == 2).await;
    for device in &devices {
        assert!(device.account_trusted, "{device:?}");
        assert_eq!(device.scopes, rein_protocol::PairScope::ALL.to_vec());
    }
    for client in [&phone, &desktop] {
        assert!(lists(&devices, client));
        assert_eq!(
            link_row(&state, machine_id, client.device.id).await,
            account_link()
        );
        assert!(
            state
                .store
                .device_may_reach(client.user.id, client.device.id, machine_id)
                .await
                .unwrap()
        );
    }
    assert_eq!(link_row(&state, machine_id, daemon.device.id).await, None);
    let linked = linked_machines(&state, &phone).await;
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert_eq!(linked[0]["id"], machine_id.to_string());
    assert_eq!(linked[0]["account_trusted"], true);
    // The answer is kept while the computer is offline.
    drop(socket);
    assert!(state.store.machine_account_links(machine_id).await.unwrap());
    let _ = stop.send(());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_phone_signing_in_later_reaches_the_running_daemon_live() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("early-pc"),
        &subject,
    )
    .await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    next_event(&mut socket, is_snapshot).await;
    synced(&mut socket).await;
    account_links_recorded(&state, machine_id).await;

    // The phone signs in after the computer enrolled (the reported case):
    // the daemon is sent it within moments, with no restart.
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let devices = snapshot_where(&mut socket, |devices| lists(devices, &phone)).await;
    let phone_id = phone.device.id.to_string();
    let device = devices.iter().find(|device| device.id == phone_id).unwrap();
    assert!(device.account_trusted);
    assert_eq!(device.scopes, rein_protocol::PairScope::DEFAULT.to_vec());
    assert!(device.noise_static_public_key.is_some());
    assert_eq!(
        link_row(&state, machine_id, phone.device.id).await,
        account_link()
    );

    // Signing out drops the account link and the daemon's copy of it.
    logout(&state, &phone).await;
    assert_eq!(link_row(&state, machine_id, phone.device.id).await, None);
    snapshot_where(&mut socket, |devices| !lists(devices, &phone)).await;

    // Signing in again links it again.
    sign_in_again(&state, &phone, &subject).await;
    snapshot_where(&mut socket, |devices| lists(devices, &phone)).await;
    assert_eq!(
        link_row(&state, machine_id, phone.device.id).await,
        account_link()
    );
    let _ = stop.send(());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_older_daemon_keeps_the_pairing_and_its_code_comparison() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("old-pc"), &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;

    // A daemon from before ADR-097 says hello without the feature.
    let mut socket = greeting_socket(&base, &daemon, OLDER_DAEMON).await;
    next_event(&mut socket, is_snapshot).await;
    synced(&mut socket).await;
    assert!(!state.store.machine_account_links(machine_id).await.unwrap());
    assert_eq!(link_row(&state, machine_id, phone.device.id).await, None);
    assert!(
        !state
            .store
            .device_may_reach(phone.user.id, phone.device.id, machine_id)
            .await
            .unwrap()
    );
    let (status, all) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert!(all[0].get("account_trusted").is_none(), "{all}");

    // A code claimed for it is not vouched for: the phone shows its code
    // check and the daemon waits for the host to confirm, as on origin.
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({"machine_id": machine_id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, claimed) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(
                created["short_code"].as_str().unwrap(),
                &phone,
            )),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert!(
        claimed["machine"].get("account_trusted").is_none(),
        "{claimed}"
    );
    let phone_id = phone.device.id.to_string();
    let devices = snapshot_where(&mut socket, |devices| lists(devices, &phone)).await;
    let device = devices.iter().find(|device| device.id == phone_id).unwrap();
    assert!(!device.account_trusted);
    drop(socket);

    // Upgraded: the same computer says hello with the feature. Its pairing
    // link stays a pairing, and a pairing is never vouched for: its code
    // was compared on both screens.
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    account_links_recorded(&state, machine_id).await;
    rein_connect::api::resync_machine(&state.store, &state.relay, machine_id).await;
    let devices = snapshot_where(&mut socket, |devices| lists(devices, &phone)).await;
    let device = devices.iter().find(|device| device.id == phone_id).unwrap();
    assert!(!device.account_trusted, "{device:?}");
    assert_eq!(
        link_row(&state, machine_id, phone.device.id)
            .await
            .map(|(_, origin)| origin),
        Some("pairing".to_string())
    );
    drop(socket);

    // Downgraded again, to a build that predates hellos: the trust goes with
    // it, and the account links of a second phone are dropped.
    let second = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    assert_eq!(
        link_row(&state, machine_id, second.device.id).await,
        account_link()
    );
    let mut socket = relay_socket(&base, &daemon).await;
    let devices = snapshot_where(&mut socket, |_| true).await;
    assert!(!lists(&devices, &second), "{devices:?}");
    assert!(devices.iter().all(|device| !device.account_trusted));
    assert!(!state.store.machine_account_links(machine_id).await.unwrap());
    assert_eq!(link_row(&state, machine_id, second.device.id).await, None);
    let _ = stop.send(());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn account_links_skip_revoked_signed_out_and_other_accounts_devices() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let revoked = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let signed_out = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let owner = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;

    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", revoked.device.id),
            Some(&owner),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // A signed-out device: its session was revoked, the device was not.
    sqlx::query("UPDATE sessions SET revoked_at = now() WHERE device_id = $1")
        .bind(signed_out.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();

    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("guarded"), &subject).await;
    let machine_id = vouch(&state, &daemon).await;
    assert_eq!(link_row(&state, machine_id, revoked.device.id).await, None);
    assert_eq!(
        link_row(&state, machine_id, signed_out.device.id).await,
        None
    );
    assert_eq!(link_row(&state, machine_id, stranger.device.id).await, None);
    assert_eq!(
        link_row(&state, machine_id, owner.device.id).await,
        account_link()
    );

    // A second account never reaches the machine, signed in or not.
    assert!(
        !state
            .store
            .device_may_reach(stranger.user.id, stranger.device.id, machine_id)
            .await
            .unwrap()
    );
    assert!(linked_machines(&state, &stranger).await.is_empty());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn account_links_never_take_admin_or_touch_a_pairings_scopes() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let first =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("first"), &subject).await;
    let first_machine = vouch(&state, &first).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;

    // The phone's account link carries every scope, so it can add another
    // device too (ADR-289).
    assert_eq!(
        state.store.token_scopes(phone.device.id).await.unwrap(),
        default_scopes()
    );
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&phone),
            Some(serde_json::json!({"machine_id": first_machine.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // So does the owner's desktop.
    assert!(
        state
            .store
            .machine_scopes(first_machine, desktop.device.id)
            .await
            .unwrap()
            .contains(&rein_protocol::PairScope::Admin)
    );

    // A pairing chosen as view-only takes the link over.
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&first),
            Some(serde_json::json!({
                "machine_id": first_machine.to_string(),
                "scopes": ["view"],
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let code = created["short_code"].as_str().unwrap();
    let (status, claimed) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(code, &phone)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    // A claimed code is a pairing: the phone compares the code with the one
    // the computer shows, so nothing vouches for it.
    assert!(
        claimed["machine"].get("account_trusted").is_none(),
        "{claimed}"
    );
    let view_only = (vec!["view".to_string()], "pairing".to_string());
    assert_eq!(
        link_row(&state, first_machine, phone.device.id).await,
        Some(view_only.clone())
    );

    // Signing in again and enrolling another computer leave it alone; the
    // new computer gets an ordinary account link once it says hello.
    sign_in_again(&state, &phone, &subject).await;
    let second =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("second"), &subject).await;
    let second_machine = vouch(&state, &second).await;
    assert_eq!(
        link_row(&state, first_machine, phone.device.id).await,
        Some(view_only)
    );
    assert_eq!(
        link_row(&state, second_machine, phone.device.id).await,
        account_link()
    );
    assert_eq!(
        state
            .store
            .machine_scopes(first_machine, phone.device.id)
            .await
            .unwrap(),
        vec![rein_protocol::PairScope::View]
    );
    // The machine list vouches for the account link only.
    let linked = linked_machines(&state, &phone).await;
    let trusted = |machine_id: Uuid| {
        linked
            .iter()
            .find(|machine| machine["id"] == machine_id.to_string())
            .map(|machine| machine.get("account_trusted").is_some())
    };
    assert_eq!(trusted(first_machine), Some(false), "{linked:?}");
    assert_eq!(trusted(second_machine), Some(true), "{linked:?}");

    // Signing out of every session keeps the pairing link and drops only the
    // account one.
    sqlx::query("UPDATE sessions SET revoked_at = now() WHERE device_id = $1")
        .bind(phone.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    state
        .store
        .reconcile_account_links(phone.user.id)
        .await
        .unwrap();
    assert!(
        link_row(&state, first_machine, phone.device.id)
            .await
            .is_some()
    );
    assert_eq!(
        link_row(&state, second_machine, phone.device.id).await,
        None
    );

    // The owner's desktop can still revoke the phone.
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/devices/{}", phone.device.id),
            Some(&desktop),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

/// Waits, at most 10 s, until the relay has recorded that `machine_id`'s
/// daemon admits account devices (its hello is handled on the socket task).
async fn account_links_recorded(state: &AppState, machine_id: Uuid) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !state.store.machine_account_links(machine_id).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the relay never recorded the daemon's account_links hello");
}

/// Waits until `count` connections are queued on the account's link lock.
async fn waiting_on_account_lock(state: &AppState, user_id: Uuid, count: i64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_locks
             WHERE locktype = 'advisory' AND NOT granted
             AND objid::bigint = (hashtext('account_links:' || $1)::bigint & 4294967295)",
        )
        .bind(user_id.to_string())
        .fetch_one(state.store.pool())
        .await
        .unwrap();
        if waiting >= count {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {waiting} of {count} waited on the account's link lock"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn unchanged_hellos_repair_missing_links_and_retire_expired_ones() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let a = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("a"), &subject).await;
    let b = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("b"), &subject).await;
    let (a, b) = (vouch(&state, &a).await, vouch(&state, &b).await);
    sqlx::query("DELETE FROM machine_devices WHERE device_id = $1")
        .bind(phone.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 minute' WHERE device_id = $1",
    )
    .bind(desktop.device.id)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (first, second) = tokio::join!(
        state.store.set_machine_account_links(a, true),
        state.store.set_machine_account_links(b, true),
    );
    assert!(!first.unwrap() && !second.unwrap());
    for id in [a, b] {
        assert_eq!(link_row(&state, id, phone.device.id).await, account_link());
        assert_eq!(link_row(&state, id, desktop.device.id).await, None);
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_phone_and_its_computer_arriving_at_once_are_linked() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("racer"), &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    // The phone's device is registered; its session is what links it.
    let seed = random_bytes(32);
    let signing = SigningKey::from_bytes(&seed.as_slice().try_into().unwrap());
    let (user, phone) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            &subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Integration Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Mobile,
                name: "racing phone".to_string(),
                proof_public_key: signing.verifying_key().as_bytes().to_vec(),
                noise_static_public_key: Some(random_bytes(32)),
                platform: Some("android".to_string()),
                machine_name: None,
            },
        )
        .await
        .unwrap();

    // Hold the account's link lock so that the phone's session and the
    // computer's hello are both in flight at the same moment.
    let mut holder = state.store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtext('account_links:' || $1)::bigint)")
        .bind(user.id.to_string())
        .execute(&mut *holder)
        .await
        .unwrap();
    let session = {
        let state = state.clone();
        tokio::spawn(async move {
            state
                .store
                .issue_session(
                    &state.keystore,
                    &state.config,
                    user.id,
                    phone.id,
                    None,
                    None,
                )
                .await
                .map(|_| ())
        })
    };
    let hello = {
        let state = state.clone();
        tokio::spawn(async move {
            state
                .store
                .set_machine_account_links(machine_id, true)
                .await
                .map(|_| ())
        })
    };
    waiting_on_account_lock(&state, user.id, 2).await;
    sqlx::query("SELECT pg_advisory_unlock(hashtext('account_links:' || $1)::bigint)")
        .bind(user.id.to_string())
        .execute(&mut *holder)
        .await
        .unwrap();
    session.await.unwrap().unwrap();
    hello.await.unwrap().unwrap();

    // Whichever committed second saw the first.
    assert_eq!(link_row(&state, machine_id, phone.id).await, account_link());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_account_link_ends_with_its_devices_last_live_session() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("keeper"), &subject).await;
    let machine_id = daemon.device.machine_id.unwrap();
    let expiring = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let reused = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    let paired = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    snapshot_where(&mut socket, |devices| devices.len() == 3).await;
    // The desktop is also paired explicitly: that link is the owner's.
    sqlx::query(
        "UPDATE machine_devices SET origin = 'pairing', scopes = '{view}'
         WHERE machine_id = $1 AND device_id = $2",
    )
    .bind(machine_id)
    .bind(paired.device.id)
    .execute(state.store.pool())
    .await
    .unwrap();

    // Every session runs out. Until the sweep, the links are already left
    // out of what the relay reports and allows.
    sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 minute'
         WHERE device_id = ANY($1)",
    )
    .bind(vec![expiring.device.id, paired.device.id])
    .execute(state.store.pool())
    .await
    .unwrap();
    let reported = state.store.paired_device_wires(machine_id).await.unwrap();
    assert!(!lists(&reported, &expiring), "{reported:?}");
    assert!(lists(&reported, &paired), "a pairing outlives its sessions");
    assert!(
        !state
            .store
            .device_may_reach(expiring.user.id, expiring.device.id, machine_id)
            .await
            .unwrap()
    );
    // The sweep drops the stale link and tells the daemon.
    rein_connect::retention::sweep(&state.store, &state.config, Utc::now())
        .await
        .unwrap();
    assert_eq!(link_row(&state, machine_id, expiring.device.id).await, None);
    assert_eq!(
        link_row(&state, machine_id, paired.device.id).await,
        Some((vec!["view".to_string()], "pairing".to_string()))
    );
    snapshot_where(&mut socket, |devices| {
        !lists(devices, &expiring) && lists(devices, &reused) && lists(devices, &paired)
    })
    .await;

    // Refresh-token reuse revokes the family: its account links go at once.
    let (status, _) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": reused.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "UPDATE sessions SET rotated_at = now() - interval '1 hour' WHERE refresh_hash = $1",
    )
    .bind(rein_connect::crypto::hash_refresh_token(&reused.refresh))
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": reused.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "refresh_reused");
    assert_eq!(link_row(&state, machine_id, reused.device.id).await, None);
    snapshot_where(&mut socket, |devices| !lists(devices, &reused)).await;

    // A device without a live session is never linked in the first place.
    state
        .store
        .reconcile_account_links(daemon.user.id)
        .await
        .unwrap();
    assert_eq!(link_row(&state, machine_id, expiring.device.id).await, None);
    let _ = stop.send(());
}

// ---------------------------------------------------------------------------
// One ordered publication path per machine (ADR-097)
// ---------------------------------------------------------------------------

/// The device events (`Snapshot`, `DevicePaired`, `DeviceRevoked`) the
/// daemon receives, in order, up to and including the first that `last`
/// accepts. Waits at most 10 s.
async fn device_events_until(
    socket: &mut RelaySocket,
    last: impl Fn(&rein_protocol::RelayServerEvent) -> bool,
) -> Vec<rein_protocol::RelayServerEvent> {
    use rein_protocol::RelayServerEvent;
    let mut events = Vec::new();
    loop {
        let event = next_event(socket, |event| {
            matches!(
                event,
                RelayServerEvent::Snapshot { .. }
                    | RelayServerEvent::DevicePaired { .. }
                    | RelayServerEvent::DeviceRevoked { .. }
            )
        })
        .await;
        let done = last(&event);
        events.push(event);
        if done {
            return events;
        }
    }
}

/// The scopes a device event gives `actor` (a snapshot listing it, or a
/// `DevicePaired` for it, as older relays sent on a claim), or `None`.
fn snapshot_scopes(
    event: &rein_protocol::RelayServerEvent,
    actor: &Actor,
) -> Option<Vec<rein_protocol::PairScope>> {
    use rein_protocol::RelayServerEvent;
    let id = actor.device.id.to_string();
    match event {
        RelayServerEvent::Snapshot { devices, .. } => devices
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.scopes.clone()),
        RelayServerEvent::DevicePaired { device, .. } if device.id == id => {
            Some(device.scopes.clone())
        }
        _ => None,
    }
}

/// Renames `actor` and publishes its machine's list, so the daemon's next
/// snapshot carrying `name` marks the end of what came before it.
async fn publish_marker(state: &AppState, machine_id: Uuid, actor: &Actor, name: &str) {
    state
        .store
        .rename_device(actor.user.id, actor.device.id, name)
        .await
        .unwrap();
    rein_connect::api::resync_machine(&state.store, &state.relay, machine_id).await;
}

fn names(event: &rein_protocol::RelayServerEvent, actor: &Actor, name: &str) -> bool {
    let id = actor.device.id.to_string();
    matches!(event, rein_protocol::RelayServerEvent::Snapshot { devices, .. }
        if devices.iter().any(|device| device.id == id && device.name == name))
}

/// Waits, at most 10 s, until `check` holds.
async fn eventually<F, Fut>(what: &str, check: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} did not happen within 10 s"));
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_list_read_before_a_narrower_pairing_never_arrives_after_it() {
    use rein_protocol::PairScope;
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("ordered"), &subject).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    account_links_recorded(&state, machine_id).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let wide = PairScope::DEFAULT.to_vec();
    snapshot_where(&mut socket, |devices| lists(devices, &phone)).await;
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({
                "machine_id": machine_id.to_string(),
                "scopes": ["view"],
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    // A publication reads the list (the account link's default scopes) and
    // is held before it sends it.
    let hold = state.relay.hold_next_publication();
    let stale = tokio::spawn({
        let state = state.clone();
        async move { rein_connect::api::resync_machine(&state.store, &state.relay, machine_id).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.reached.notified())
        .await
        .expect("a publication read its list");

    // Meanwhile the phone claims a view-only pairing. It commits, then its
    // own publication waits for the machine.
    let claim = request(
        Method::POST,
        "/v1/pairings/claim-code",
        Some(&phone),
        Some(claim_code_body(
            created["short_code"].as_str().unwrap(),
            &phone,
        )),
    );
    let claimed = tokio::spawn({
        let state = state.clone();
        async move { send(&state, claim).await }
    });
    eventually("the claim's commit", || async {
        link_row(&state, machine_id, phone.device.id)
            .await
            .is_some_and(|(_, origin)| origin == "pairing")
    })
    .await;
    hold.release.notify_one();
    let (status, body) = claimed.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    stale.await.unwrap();
    publish_marker(&state, machine_id, &phone, "after the claim").await;

    // The held list arrives first, then the narrower one, and nothing older
    // after it: the daemon ends where the database is.
    let events =
        device_events_until(&mut socket, |event| names(event, &phone, "after the claim")).await;
    let scopes: Vec<_> = events
        .iter()
        .filter_map(|event| snapshot_scopes(event, &phone))
        .collect();
    let narrowed = scopes
        .iter()
        .position(|scopes| scopes == &vec![PairScope::View])
        .unwrap_or_else(|| panic!("the narrower pairing never arrived: {scopes:?}"));
    assert!(scopes[..narrowed].contains(&wide), "{scopes:?}");
    assert!(
        scopes[narrowed..]
            .iter()
            .all(|scopes| scopes == &vec![PairScope::View]),
        "a list read before the claim arrived after it: {scopes:?}"
    );
    // A claimed code is a pairing: the daemon shows its code card for it.
    let phone_id = phone.device.id.to_string();
    let Some(rein_protocol::RelayServerEvent::Snapshot { devices, .. }) = events.last() else {
        panic!("the marker is a snapshot");
    };
    let device = devices.iter().find(|device| device.id == phone_id).unwrap();
    assert!(!device.account_trusted, "{device:?}");
    let _ = stop.send(());
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_list_read_before_a_revocation_never_arrives_after_it() {
    use rein_protocol::RelayServerEvent;
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("revoking"),
        &subject,
    )
    .await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    account_links_recorded(&state, machine_id).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let witness = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    snapshot_where(&mut socket, |devices| {
        lists(devices, &phone) && lists(devices, &witness)
    })
    .await;

    // A publication reads the list (the phone still on it) and is held.
    let hold = state.relay.hold_next_publication();
    let stale = tokio::spawn({
        let state = state.clone();
        async move { rein_connect::api::resync_machine(&state.store, &state.relay, machine_id).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.reached.notified())
        .await
        .expect("a publication read its list");

    // Meanwhile the phone is revoked. The revocation commits, then waits for
    // the machine to tell its daemon.
    let revoke = request(
        Method::DELETE,
        &format!("/v1/devices/{}", phone.device.id),
        Some(&phone),
        None,
    );
    let revoked = tokio::spawn({
        let state = state.clone();
        async move { send(&state, revoke).await }
    });
    eventually("the revocation's commit", || async {
        sqlx::query_scalar::<_, bool>("SELECT revoked_at IS NOT NULL FROM devices WHERE id = $1")
            .bind(phone.device.id)
            .fetch_one(state.store.pool())
            .await
            .unwrap()
    })
    .await;
    hold.release.notify_one();
    let (status, body) = revoked.await.unwrap();
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    stale.await.unwrap();
    publish_marker(&state, machine_id, &witness, "after the revocation").await;

    // The held list may still name the phone, but only before the
    // revocation: nothing after it brings the key back.
    let phone_id = phone.device.id.to_string();
    let events = device_events_until(&mut socket, |event| {
        names(event, &witness, "after the revocation")
    })
    .await;
    let revocation = events
        .iter()
        .position(|event| {
            matches!(event, RelayServerEvent::DeviceRevoked { device_id, .. }
                if *device_id == phone_id)
        })
        .unwrap_or_else(|| panic!("the daemon was never told: {events:?}"));
    assert!(
        events[..revocation]
            .iter()
            .any(|event| snapshot_scopes(event, &phone).is_some()),
        "the held list was read before the revocation: {events:?}"
    );
    assert!(
        events[revocation..]
            .iter()
            .all(|event| snapshot_scopes(event, &phone).is_none()),
        "a list read before the revocation arrived after it: {events:?}"
    );
    let _ = stop.send(());
}

// ---------------------------------------------------------------------------
// An account link says when it lapses (ADR-097)
// ---------------------------------------------------------------------------

/// The latest expiry among a device's live sessions.
async fn session_expiry(state: &AppState, device_id: Uuid) -> chrono::DateTime<Utc> {
    sqlx::query_scalar(
        "SELECT max(expires_at) FROM sessions
         WHERE device_id = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(device_id)
    .fetch_one(state.store.pool())
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_account_link_carries_its_sessions_expiry_and_a_rotation_moves_it() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("lapsing"), &subject).await;
    let machine_id = daemon.device.machine_id.expect("daemon machine");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (base, _server) = serve_relay(&state, async {
        let _ = stopped.await;
    })
    .await;
    let mut socket = greeting_socket(&base, &daemon, CURRENT_DAEMON).await;
    account_links_recorded(&state, machine_id).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let phone_id = phone.device.id.to_string();
    let listed = |devices: &[rein_protocol::ConnectDevice]| {
        devices
            .iter()
            .find(|device| device.id == phone_id)
            .and_then(|device| device.link_expires_at)
    };

    // The phone's session runs out in an hour: the daemon is told so.
    sqlx::query("UPDATE sessions SET expires_at = now() + interval '1 hour' WHERE device_id = $1")
        .bind(phone.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let soon = session_expiry(&state, phone.device.id).await;
    rein_connect::api::resync_machine(&state.store, &state.relay, machine_id).await;
    let devices = snapshot_where(&mut socket, |devices| listed(devices) == Some(soon)).await;
    let device = devices.iter().find(|device| device.id == phone_id).unwrap();
    assert!(device.account_trusted);

    // A refresh rotates the session to a later expiry; the relay lists the
    // device again by itself, with the later time.
    let (status, body) = send(
        &state,
        request(
            Method::POST,
            "/v1/auth/refresh",
            None,
            Some(serde_json::json!({"refresh_token": phone.refresh})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let later = session_expiry(&state, phone.device.id).await;
    assert!(later > soon + chrono::TimeDelta::days(1), "{soon} {later}");
    snapshot_where(&mut socket, |devices| listed(devices) == Some(later)).await;

    // A pairing never lapses this way: no expiry on it.
    let (status, created) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings",
            Some(&daemon),
            Some(serde_json::json!({"machine_id": machine_id.to_string()})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, claimed) = send(
        &state,
        request(
            Method::POST,
            "/v1/pairings/claim-code",
            Some(&phone),
            Some(claim_code_body(
                created["short_code"].as_str().unwrap(),
                &phone,
            )),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let devices = snapshot_where(&mut socket, |devices| {
        devices
            .iter()
            .any(|device| device.id == phone_id && !device.account_trusted)
    })
    .await;
    assert_eq!(listed(&devices), None);
    let _ = stop.send(());
}

// ---------------------------------------------------------------------------
// One computer is one entry; the account's apps manage its devices (ADR-100)
// ---------------------------------------------------------------------------

/// The listed device with `id`, from `/v1/me` as `actor` sees it.
async fn listed_device(state: &AppState, actor: &Actor, id: &str) -> serde_json::Value {
    let (status, me) = send(state, request(Method::GET, "/v1/me", Some(actor), None)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    me["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("device {id} is not listed: {me}"))
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn removal_receipts_follow_the_actual_daemon_after_reinstall() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let old = daemon_signs_in(&state, &subject, new_seed(), "atlas").await;
    let id = old.device.machine_id.unwrap();
    end_sessions(&state, old.device.id).await;
    let new = daemon_signs_in(&state, &subject, new_seed(), "atlas").await;
    assert_eq!(new.device.machine_id, Some(id));
    state
        .store
        .report_host_machine(desktop.device.id, &id.to_string())
        .await
        .unwrap();

    let remove = |path: &str| request(Method::DELETE, path, Some(&desktop), None);
    let path = format!("/v1/machines/{id}?daemon_device_id={}", old.device.id);
    let (status, body) = send(&state, remove(&path)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "machine_changed");

    let path = format!("/v1/devices/{}/previous-installation", old.device.id);
    let (status, body) = send(&state, remove(&path)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"machine_id":null,"revoked_device_ids":[old.device.id]})
    );
    assert_eq!(machine_daemon(&state, id).await, Some(new.device.id));
    assert!(!state.store.device_is_revoked(new.device.id).await.unwrap());

    let path = format!("/v1/devices/{}?receipt=true", new.device.id);
    let (status, body) = send(&state, remove(&path)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"machine_id":id,"revoked_device_ids":[new.device.id,desktop.device.id]})
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn removing_a_previous_installation_refuses_a_daemon_that_reclaimed_the_machine() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let seed = new_seed();
    let old = daemon_signs_in(&state, &subject, seed, "atlas").await;
    let id = old.device.machine_id.unwrap();
    end_sessions(&state, old.device.id).await;
    let new = daemon_signs_in(&state, &subject, new_seed(), "atlas").await;
    assert_eq!(machine_daemon(&state, id).await, Some(new.device.id));
    let path = format!("/v1/devices/{}/previous-installation", old.device.id);

    // While the dialog is open, the previous installation signs in again.
    end_sessions(&state, new.device.id).await;
    let current = daemon_signs_in(&state, &subject, seed, "atlas").await;
    assert_eq!(current.device.id, old.device.id);
    assert_eq!(machine_daemon(&state, id).await, Some(old.device.id));
    state
        .store
        .report_host_machine(desktop.device.id, &id.to_string())
        .await
        .unwrap();

    let (status, body) = send(&state, request(Method::DELETE, &path, Some(&desktop), None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "machine_changed");
    assert_eq!(machine_daemon(&state, id).await, Some(old.device.id));
    assert!(!state.store.device_is_revoked(old.device.id).await.unwrap());
    assert!(
        !state
            .store
            .device_is_revoked(desktop.device.id)
            .await
            .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn removing_a_disabled_machine_revokes_its_daemon_and_app_and_drops_its_links() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let daemon = actor_with_subject(
        &state,
        ConnectDeviceKind::Daemon,
        Some("rein-testing"),
        &subject,
    )
    .await;
    let id = daemon.device.machine_id.unwrap();
    state
        .store
        .report_host_machine(desktop.device.id, &id.to_string())
        .await
        .unwrap();
    state
        .store
        .set_machine_account_links(id, true)
        .await
        .unwrap();
    assert_eq!(linked_machines(&state, &phone).await.len(), 1);
    let hosts = listed_hosts(&state, &phone, id).await;
    let (status, _) = send(
        &state,
        switch_request(&phone, id, hosts[0]["id"].as_str().unwrap(), false),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let path = format!("/v1/machines/{id}?daemon_device_id={}", daemon.device.id);
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    for (caller, expected) in [
        (&stranger, StatusCode::NOT_FOUND),
        (&daemon, StatusCode::FORBIDDEN),
    ] {
        let (status, body) = send(&state, request(Method::DELETE, &path, Some(caller), None)).await;
        assert_eq!(status, expected, "{body}");
    }
    // A stale confirmation, including one made when the machine had no daemon,
    // cannot remove a replacement installation.
    let (status, body) = send(
        &state,
        request(
            Method::DELETE,
            &format!("/v1/machines/{id}"),
            Some(&phone),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "machine_changed");
    let (status, body) = send(&state, request(Method::DELETE, &path, Some(&phone), None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["machine_id"], id.to_string());
    assert_eq!(
        body["revoked_device_ids"],
        serde_json::json!([daemon.device.id, desktop.device.id])
    );
    for device in [daemon.device.id, desktop.device.id] {
        assert!(state.store.device_is_revoked(device).await.unwrap());
    }
    assert!(
        state
            .store
            .device_machines(phone.device.id)
            .await
            .unwrap()
            .is_empty()
    );
    for path in ["/v1/machines", "/v1/machines?linked=true"] {
        let (status, body) = send(&state, request(Method::GET, path, Some(&phone), None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, serde_json::json!([]));
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn removing_a_machine_left_after_an_older_device_revocation() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let web = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    for missing in [false, true] {
        let daemon =
            actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("orphan"), &subject).await;
        let id = daemon.device.machine_id.unwrap();
        sqlx::query(if missing {
            "DELETE FROM devices WHERE id = $1"
        } else {
            "UPDATE devices SET revoked_at = now() WHERE id = $1"
        })
        .bind(daemon.device.id)
        .execute(state.store.pool())
        .await
        .unwrap();
        let mut path = format!("/v1/machines/{id}");
        if !missing {
            path.push_str(&format!("?daemon_device_id={}", daemon.device.id));
        }
        let (status, body) = send(&state, request(Method::DELETE, &path, Some(&web), None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["machine_id"], id.to_string());
        assert_eq!(body["revoked_device_ids"], serde_json::json!([]));
        let (status, body) = send(
            &state,
            request(Method::GET, "/v1/machines", Some(&web), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, serde_json::json!([]));
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_app_signed_in_to_the_account_removes_its_devices() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;

    // The desktop signs its own computer in (ADR-096); that makes the app
    // part of the computer in the device list.
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let (status, body) = send(&state, approve(&desktop, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let daemon_id = body["device"]["id"].as_str().unwrap().to_owned();
    let machine_id = body["device"]["machine_id"].as_str().unwrap().to_owned();
    let app = listed_device(&state, &phone, &desktop.device.id.to_string()).await;
    assert_eq!(app["host_machine_id"], machine_id, "{app}");
    let daemon = listed_device(&state, &phone, &daemon_id).await;
    assert!(daemon.get("host_machine_id").is_none(), "{daemon}");
    let other = listed_device(&state, &phone, &phone.device.id.to_string()).await;
    assert!(other.get("host_machine_id").is_none(), "{other}");

    // Someone else's app can't touch this account's devices: the device is
    // not theirs, so it does not exist for them.
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    for target in [&daemon_id, &desktop.device.id.to_string()] {
        let path = format!("/v1/devices/{target}");
        let (status, body) = send(
            &state,
            request(Method::DELETE, &path, Some(&stranger), None),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "device_not_found");
        let (status, body) = send(
            &state,
            request(
                Method::PATCH,
                &path,
                Some(&stranger),
                Some(serde_json::json!({"name": "mine now"})),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }

    // The phone was paired with this computer for viewing only, so it holds no
    // `admin` anywhere, yet renaming and removing the account's devices are
    // account actions it may take.
    sqlx::query(
        "INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
         VALUES ($1, $2, '{view}', 'pairing')
         ON CONFLICT (machine_id, device_id)
         DO UPDATE SET scopes = EXCLUDED.scopes, origin = EXCLUDED.origin",
    )
    .bind(Uuid::parse_str(&machine_id).unwrap())
    .bind(phone.device.id)
    .execute(state.store.pool())
    .await
    .unwrap();
    assert!(
        !state
            .store
            .token_scopes(phone.device.id)
            .await
            .unwrap()
            .contains(&"admin".to_string())
    );
    let path = format!("/v1/devices/{daemon_id}");
    let (status, body) = send(
        &state,
        request(
            Method::PATCH,
            &path,
            Some(&phone),
            Some(serde_json::json!({"name": "Studio PC"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Studio PC");

    // Removing the computer removes the app that runs on it too: both of
    // the computer's credentials, one request.
    let (status, body) = send(&state, request(Method::DELETE, &path, Some(&phone), None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        &state,
        request(Method::GET, "/v1/machines", Some(&phone), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, serde_json::json!([]));
    let daemon = listed_device(&state, &phone, &daemon_id).await;
    assert!(daemon["revoked_at"].is_string(), "{daemon}");
    let app = listed_device(&state, &phone, &desktop.device.id.to_string()).await;
    assert!(app["revoked_at"].is_string(), "{app}");
    let (status, body) = send(&state, request(Method::GET, "/v1/me", Some(&desktop), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "device_revoked");
    // The phone itself is untouched.
    let (status, _) = send(&state, request(Method::GET, "/v1/me", Some(&phone), None)).await;
    assert_eq!(status, StatusCode::OK);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'device.revoked' AND actor_device_id = $1",
    )
    .bind(phone.device.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(audited, 2, "one row for each credential");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn signing_the_desktop_app_out_leaves_its_computer_signed_in() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let (grant_id, user_code) = pending_grant(&state, ConnectDeviceKind::Daemon, None).await;
    let (status, body) = send(&state, approve(&desktop, grant_id, &user_code)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let daemon_id = body["device"]["id"].as_str().unwrap().to_owned();

    // Removing only the app (its own row) leaves the computer (ADR-096).
    let path = format!("/v1/devices/{}", desktop.device.id);
    let (status, body) = send(&state, request(Method::DELETE, &path, Some(&desktop), None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let daemon = listed_device(&state, &phone, &daemon_id).await;
    assert!(daemon["revoked_at"].is_null(), "{daemon}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_refresh_names_the_device_until_a_person_renames_it() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let id = phone.device.id.to_string();
    let refresh = |token: &str, name: Option<&str>, platform: Option<&str>| {
        let mut body = serde_json::json!({"refresh_token": token});
        if let Some(name) = name {
            body["device_name"] = name.into();
        }
        if let Some(platform) = platform {
            body["platform"] = platform.into();
        }
        request(Method::POST, "/v1/auth/refresh", None, Some(body))
    };

    // A device signed in under an older name ("rein · Chrome") takes the
    // name its app reports now, with no new sign-in.
    let (status, tokens) = send(
        &state,
        refresh(&phone.refresh, Some("  Pixel 9 "), Some("android")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tokens}");
    let listed = listed_device(&state, &phone, &id).await;
    assert_eq!(listed["name"], "Pixel 9", "{listed}");
    assert_eq!(listed["platform"], "android", "{listed}");

    // A refresh that reports nothing, or a blank or over-long name, changes
    // nothing.
    let token = tokens["refresh_token"].as_str().unwrap().to_owned();
    let (status, tokens) = send(&state, refresh(&token, Some(" "), None)).await;
    assert_eq!(status, StatusCode::OK, "{tokens}");
    let token = tokens["refresh_token"].as_str().unwrap().to_owned();
    let long = "x".repeat(121);
    let (status, tokens) = send(&state, refresh(&token, Some(&long), None)).await;
    assert_eq!(status, StatusCode::OK, "{tokens}");
    assert_eq!(listed_device(&state, &phone, &id).await["name"], "Pixel 9");

    // Once a person names it, that name stays, through refreshes and a new
    // sign-in with the same key alike.
    let path = format!("/v1/devices/{id}");
    let (status, body) = send(
        &state,
        request(
            Method::PATCH,
            &path,
            Some(&phone),
            Some(serde_json::json!({"name": "Work phone"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let token = tokens["refresh_token"].as_str().unwrap().to_owned();
    let (status, tokens) = send(&state, refresh(&token, Some("Pixel 10"), Some("android"))).await;
    assert_eq!(status, StatusCode::OK, "{tokens}");
    assert_eq!(
        listed_device(&state, &phone, &id).await["name"],
        "Work phone"
    );
    let proof = SigningKey::from_bytes(&phone.seed)
        .verifying_key()
        .as_bytes()
        .to_vec();
    let (_, again) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            &subject,
            None,
            true,
            None,
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Mobile,
                name: "Pixel 10".to_string(),
                proof_public_key: proof,
                noise_static_public_key: None,
                platform: Some("android".to_string()),
                machine_name: None,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("sign in again: {error:?}"));
    assert_eq!(again.name, "Work phone");

    // A daemon's name is its machine's: a refresh never renames it.
    let daemon = actor(&state, ConnectDeviceKind::Daemon, Some("atlas")).await;
    let (status, _) = send(&state, refresh(&daemon.refresh, Some("phone"), None)).await;
    assert_eq!(status, StatusCode::OK);
    let listed = listed_device(&state, &daemon, &daemon.device.id.to_string()).await;
    assert_eq!(listed["name"], "daemon device", "{listed}");
}

fn refresh_reporting(token: &str, extra: serde_json::Value) -> Request<Body> {
    let mut body = serde_json::json!({"refresh_token": token});
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    request(Method::POST, "/v1/auth/refresh", None, Some(body))
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_computer_signed_in_before_is_grouped_with_its_app_on_the_apps_next_refresh() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    // Enrolled before ADR-100: nothing links the two.
    let daemon = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("pc"), &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = daemon
        .device
        .machine_id
        .expect("a daemon has a machine")
        .to_string();
    let app = listed_device(&state, &phone, &desktop.device.id.to_string()).await;
    assert!(app.get("host_machine_id").is_none(), "{app}");

    // The app's next refresh reports what its local daemon said it is.
    let (status, tokens) = send(
        &state,
        refresh_reporting(
            &desktop.refresh,
            serde_json::json!({"host_machine_id": machine_id}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tokens}");
    let app = listed_device(&state, &phone, &desktop.device.id.to_string()).await;
    assert_eq!(app["host_machine_id"], machine_id, "{app}");

    // Another account's machine, garbage, or a phone reporting one: nothing.
    let other = actor(&state, ConnectDeviceKind::Daemon, Some("theirs")).await;
    let theirs = other.device.machine_id.unwrap().to_string();
    let token = tokens["refresh_token"].as_str().unwrap().to_owned();
    let (status, _) = send(
        &state,
        refresh_reporting(&token, serde_json::json!({"host_machine_id": theirs})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let app = listed_device(&state, &phone, &desktop.device.id.to_string()).await;
    assert_eq!(app["host_machine_id"], machine_id, "{app}");
    let (status, _) = send(
        &state,
        refresh_reporting(
            &phone.refresh,
            serde_json::json!({"host_machine_id": machine_id}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let listed = listed_device(&state, &phone, &phone.device.id.to_string()).await;
    assert!(listed.get("host_machine_id").is_none(), "{listed}");
    let (status, _) = send(
        &state,
        refresh_reporting(
            &daemon.refresh,
            serde_json::json!({"host_machine_id": "not-a-uuid"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn names_people_gave_before_the_upgrade_survive_and_made_up_ones_are_replaced() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let renamed = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let automatic = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let older = actor_with_subject(&state, ConnectDeviceKind::Web, None, &subject).await;
    // Two computers: one a person renamed in 2.3.0, one still named after its
    // machine.
    let renamed_pc =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("studio"), &subject).await;
    let plain_pc =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("garage"), &subject).await;
    for (actor, name) in [(&renamed_pc, "Studio desk"), (&plain_pc, "garage")] {
        sqlx::query("UPDATE devices SET name = $2, name_set_by_person = false WHERE id = $1")
            .bind(actor.device.id)
            .bind(name)
            .execute(state.store.pool())
            .await
            .unwrap();
    }
    // As a relay before 0013 left them: no mark on any of them.
    for (actor, name) in [
        (&renamed, "Work phone"),
        (&automatic, "rein · Edge"),
        (&older, "h4rn · Chrome"),
    ] {
        sqlx::query("UPDATE devices SET name = $2, name_set_by_person = false WHERE id = $1")
            .bind(actor.device.id)
            .bind(name)
            .execute(state.store.pool())
            .await
            .unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../migrations/0014_device_names_set_by_people.sql"
    ))
    .execute(state.store.pool())
    .await
    .unwrap();
    // ADR-141: a computer renamed under Devices before computer names is
    // renamed itself, so its daemon takes that name; one nobody renamed
    // keeps its machine's.
    let renamed_machine = renamed_pc
        .device
        .machine_id
        .expect("a daemon has a machine");
    let plain_machine = plain_pc.device.machine_id.expect("a daemon has a machine");
    for _ in 0..2 {
        sqlx::raw_sql(include_str!(
            "../migrations/0019_computer_names_from_devices.sql"
        ))
        .execute(state.store.pool())
        .await
        .unwrap();
    }
    assert_eq!(
        listed_machine(&state, &renamed, renamed_machine).await["name"],
        "Studio desk"
    );
    assert_eq!(
        listed_machine(&state, &renamed, plain_machine).await["name"],
        "garage"
    );

    for actor in [&renamed, &automatic, &older] {
        let (status, body) = send(
            &state,
            refresh_reporting(
                &actor.refresh,
                serde_json::json!({"device_name": "Reported", "platform": "windows"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    for (actor, expected) in [
        (&renamed, "Work phone"),
        (&automatic, "Reported"),
        (&older, "Reported"),
    ] {
        let listed = listed_device(&state, &renamed, &actor.device.id.to_string()).await;
        assert_eq!(listed["name"], expected, "{listed}");
    }

    // The next `reind login` of each computer: the renamed one keeps its name,
    // the other takes the name its daemon registers with.
    for (actor, machine) in [(&renamed_pc, "studio"), (&plain_pc, "garage")] {
        let proof = SigningKey::from_bytes(&actor.seed)
            .verifying_key()
            .as_bytes()
            .to_vec();
        state
            .store
            .complete_login(
                "test",
                "https://idp.test",
                &subject,
                None,
                true,
                None,
                None,
                serde_json::json!({"sub": subject}),
                rein_connect::store::NewDevice {
                    kind: ConnectDeviceKind::Daemon,
                    name: format!("{machine}-host"),
                    proof_public_key: proof,
                    noise_static_public_key: None,
                    platform: Some("windows".to_string()),
                    machine_name: Some(machine.to_string()),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("log the computer in again: {error:?}"));
    }
    let listed = listed_device(&state, &renamed, &renamed_pc.device.id.to_string()).await;
    assert_eq!(listed["name"], "Studio desk", "{listed}");
    // Signing in again leaves each machine's name alone (ADR-141).
    assert_eq!(
        listed_machine(&state, &renamed, renamed_machine).await["name"],
        "Studio desk"
    );
    let listed = listed_device(&state, &renamed, &plain_pc.device.id.to_string()).await;
    assert_eq!(listed["name"], "garage-host", "{listed}");
}

/// Migration 0025: the links an older relay wrote for the account's devices
/// take the full default; what the owner chose for a pairing stays (ADR-289).
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_upgrade_raises_account_links_and_leaves_pairings_alone() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let daemon =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("older"), &subject).await;
    let machine_id = daemon.device.machine_id.expect("a daemon has a machine");
    let linked = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let paired = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let older: Vec<String> = ["view", "approve", "terminal", "files"]
        .map(ToOwned::to_owned)
        .to_vec();
    for (actor, origin) in [(&linked, "account"), (&paired, "pairing")] {
        sqlx::query(
            "INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(machine_id)
        .bind(actor.device.id)
        .bind(&older)
        .bind(origin)
        .execute(state.store.pool())
        .await
        .unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../migrations/0025_account_links_full_access.sql"
    ))
    .execute(state.store.pool())
    .await
    .unwrap();
    assert_eq!(
        link_row(&state, machine_id, linked.device.id).await,
        account_link()
    );
    assert_eq!(
        link_row(&state, machine_id, paired.device.id).await,
        Some((older, "pairing".to_string()))
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_daemon_without_admin_still_cannot_remove_or_rename_another_device() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let first =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("first"), &subject).await;
    let second =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("second"), &subject).await;
    // A daemon is a computer, not the person: removing devices is not an
    // account action for it. The first computer is paired with the second
    // with `view` only, so it holds no `admin` there.
    sqlx::query(
        "INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
         VALUES ($1, $2, $3, 'pairing')",
    )
    .bind(second.device.machine_id.expect("a daemon has a machine"))
    .bind(first.device.id)
    .bind(vec!["view".to_string()])
    .execute(state.store.pool())
    .await
    .unwrap();
    let path = format!("/v1/devices/{}", second.device.id);
    let (status, body) = send(&state, request(Method::DELETE, &path, Some(&first), None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "scope_required");
    let (status, body) = send(
        &state,
        request(
            Method::PATCH,
            &path,
            Some(&first),
            Some(serde_json::json!({"name": "taken over"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // A computer's daemon row renames the computer, which no other computer
    // may do, whatever it holds (ADR-141).
    assert_eq!(body["code"], "machine_rename_forbidden");
    let (status, _) = send(&state, request(Method::GET, "/v1/me", Some(&second), None)).await;
    assert_eq!(status, StatusCode::OK, "the second computer is untouched");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn rotate_session_does_not_deadlock_on_a_one_connection_pool() {
    // Regression test: `rotate_session` holds a transaction open while reading
    // the successor's token scopes. Querying `&self.pool` from inside that
    // transaction deadlocks whenever `database_max_connections` concurrent
    // refreshes run (reproduced deterministically with max_connections = 1).
    let state = test_state_with(|config| {
        config.database_max_connections = 1;
    })
    .await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    // Normal rotation.
    let first = tokio::time::timeout(
        Duration::from_secs(5),
        state.store.rotate_session(
            &state.keystore,
            &state.config,
            &state.envelope,
            &phone.refresh,
            None,
            None,
        ),
    )
    .await
    .expect("rotation must not deadlock on a 1-connection pool")
    .expect("first rotation");
    // Grace-window replay also reads scopes inside the same transaction.
    let replay = tokio::time::timeout(
        Duration::from_secs(5),
        state.store.rotate_session(
            &state.keystore,
            &state.config,
            &state.envelope,
            &phone.refresh,
            None,
            None,
        ),
    )
    .await
    .expect("grace replay must not deadlock on a 1-connection pool")
    .expect("grace replay");
    assert_eq!(replay.tokens.refresh_token, first.tokens.refresh_token);
}

/// A computer's name (ADR-141): the computer itself or any app of the account
/// renames it, every device of the account hears it at once, its daemon's
/// device row follows, and no name gives it its host name back.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_computer_is_renamed_by_itself_or_an_app_and_every_device_hears_it() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let pc = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let other_pc =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("orion"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let stranger = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let machine_id = pc.device.machine_id.expect("a daemon has a machine");
    let path = format!("/v1/machines/{machine_id}/name");
    let rename = |actor: &Actor, name: serde_json::Value| {
        request(
            Method::PUT,
            &path,
            Some(actor),
            Some(serde_json::json!({ "name": name })),
        )
    };
    // The computer reported its own host first.
    let (status, body) = send(
        &state,
        request(
            Method::PUT,
            &format!("/v1/machines/{machine_id}/hosts"),
            Some(&pc),
            Some(serde_json::json!({"hosts": [
                {"name": "atlas", "kind": "host", "distro": null},
                {"name": "Ubuntu", "kind": "wsl", "distro": "Ubuntu"}
            ]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut watcher = relay_socket(&base, &phone).await;
    synced(&mut watcher).await;
    let renamed_to = |name: &'static str| {
        move |event: &rein_protocol::RelayServerEvent| {
            matches!(event, rein_protocol::RelayServerEvent::MachineRenamed { renamed }
                if renamed.machine_id == machine_id.to_string() && renamed.name == name)
        }
    };

    // The computer passes on a rename made through it.
    let (status, body) = send(&state, rename(&pc, "Big box".into())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Big box");
    next_event(&mut watcher, renamed_to("Big box")).await;
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "Big box"
    );
    let row = listed_device(&state, &phone, &pc.device.id.to_string()).await;
    assert_eq!(row["name"], "Big box", "{row}");

    // An app of the account renames it while it is out of reach.
    let (status, body) = send(&state, rename(&phone, "  Studio ".into())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Studio");
    next_event(&mut watcher, renamed_to("Studio")).await;

    // Another computer may not, another account can't see it, and a name the
    // computer could not have is refused.
    let (status, body) = send(&state, rename(&other_pc, "mine".into())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "machine_rename_forbidden");
    let (status, _) = send(&state, rename(&stranger, "mine".into())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let too_long = "x".repeat(rein_protocol::COMPUTER_NAME_MAX_CHARS + 1);
    let (status, body) = send(&state, rename(&phone, too_long.into())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_machine_name");
    let (status, _) = send(&state, rename(&phone, "two\nlines".into())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "Studio"
    );

    // No name: its own host's, not a WSL distribution's.
    let (status, body) = send(&state, rename(&phone, serde_json::Value::Null)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "atlas");
    next_event(&mut watcher, renamed_to("atlas")).await;

    // Renaming the computer's row under Devices renames the computer.
    let device_path = format!("/v1/devices/{}", pc.device.id);
    let (status, body) = send(
        &state,
        request(
            Method::PATCH,
            &device_path,
            Some(&phone),
            Some(serde_json::json!({"name": "Desk"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    next_event(&mut watcher, renamed_to("Desk")).await;
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "Desk"
    );
    let (status, _) = send(
        &state,
        request(
            Method::PATCH,
            &device_path,
            Some(&phone),
            Some(serde_json::json!({"name": "y".repeat(100)})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a computer's rules apply");

    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE target_id = $1 AND action = 'machine.renamed'",
    )
    .bind(machine_id.to_string())
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(audited, 4);
}

/// Both routes that rename a computer follow one rule (ADR-141): another
/// computer of the account may use neither, even holding `admin` by the
/// unpaired default, and a refused rename changes and broadcasts nothing.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn another_computer_renames_a_computer_by_neither_route() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let pc = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let other_pc =
        actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("orion"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = pc.device.machine_id.expect("a daemon has a machine");
    // The other computer was never paired with anything: it holds every
    // scope, `admin` included, on the account's machines.
    let scopes: Vec<String> = state
        .store
        .machine_scopes(machine_id, other_pc.device.id)
        .await
        .unwrap()
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect();
    assert!(scopes.iter().any(|scope| scope == "admin"), "{scopes:?}");

    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut watcher = relay_socket(&base, &phone).await;
    synced(&mut watcher).await;

    let device_path = format!("/v1/devices/{}", pc.device.id);
    let machine_path = format!("/v1/machines/{machine_id}/name");
    let body = Some(serde_json::json!({"name": "mine"}));
    for (method, path) in [(Method::PATCH, &device_path), (Method::PUT, &machine_path)] {
        let (status, answer) =
            send(&state, request(method, path, Some(&other_pc), body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        assert_eq!(answer["code"], "machine_rename_forbidden", "{answer}");
    }
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "atlas"
    );
    let row = listed_device(&state, &phone, &pc.device.id.to_string()).await;
    assert_eq!(row["name"], pc.device.name.as_str(), "{row}");

    // The computer renames its own row, to a name nobody else asked for:
    // the first rename anyone hears of is this one, so neither refused
    // rename was broadcast.
    let (status, answer) = send(
        &state,
        request(
            Method::PATCH,
            &device_path,
            Some(&pc),
            Some(serde_json::json!({"name": "atlas two"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["name"], "atlas two");
    let heard = next_event(&mut watcher, |event| {
        matches!(
            event,
            rein_protocol::RelayServerEvent::MachineRenamed { .. }
        )
    })
    .await;
    let rein_protocol::RelayServerEvent::MachineRenamed { renamed } = heard else {
        unreachable!()
    };
    assert_eq!(renamed.name, "atlas two", "a refused rename was broadcast");
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "atlas two"
    );
}

/// Signs a daemon in to `subject`'s account under `name` with `seed`'s
/// proof key, as `reind login` does, and gives it a live session.
async fn daemon_signs_in(state: &AppState, subject: &str, seed: [u8; 32], name: &str) -> Actor {
    let proof = SigningKey::from_bytes(&seed)
        .verifying_key()
        .as_bytes()
        .to_vec();
    let (user, device) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            subject,
            None,
            true,
            None,
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Daemon,
                name: name.to_string(),
                proof_public_key: proof,
                noise_static_public_key: Some(random_bytes(32)),
                platform: Some("linux".to_string()),
                machine_name: Some(name.to_string()),
            },
        )
        .await
        .unwrap_or_else(|error| panic!("sign {name} in: {error:?}"));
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
        user,
        device,
        seed,
        access: issued.tokens.access_token,
        refresh: issued.tokens.refresh_token,
    }
}

fn new_seed() -> [u8; 32] {
    random_bytes(32).as_slice().try_into().unwrap()
}

async fn end_sessions(state: &AppState, device: Uuid) {
    sqlx::query(
        "UPDATE sessions SET expires_at = now() - interval '1 minute' WHERE device_id = $1",
    )
    .bind(device)
    .execute(state.store.pool())
    .await
    .unwrap();
}

async fn machine_daemon(state: &AppState, machine: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT daemon_device_id FROM machines WHERE id = $1")
        .bind(machine)
        .fetch_one(state.store.pool())
        .await
        .unwrap()
}

/// Two computers whose default names match, such as two PCs' "Ubuntu" WSL
/// distributions, each keep their own machine (ADR-141): a sign-in reuses a
/// machine by name only when no live daemon holds it. A computer signing in
/// again with a new key after its old one was signed out still finds its
/// machine.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_computers_with_one_name_each_keep_their_own_machine() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let first = daemon_signs_in(&state, &subject, new_seed(), "Ubuntu").await;
    let second = daemon_signs_in(&state, &subject, new_seed(), "Ubuntu").await;
    let first_machine = first.device.machine_id.expect("a daemon has a machine");
    let second_machine = second.device.machine_id.expect("a daemon has a machine");
    assert_ne!(first_machine, second_machine, "the second took the first's");
    assert_eq!(
        machine_daemon(&state, first_machine).await,
        Some(first.device.id)
    );
    assert_eq!(
        machine_daemon(&state, second_machine).await,
        Some(second.device.id)
    );
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    for machine in [first_machine, second_machine] {
        assert_eq!(
            listed_machine(&state, &phone, machine).await["name"],
            "Ubuntu"
        );
    }

    // The first computer's daemon is signed out for good (reinstalled with a
    // new key): the new one picks its machine up by name.
    end_sessions(&state, first.device.id).await;
    let reinstalled = daemon_signs_in(&state, &subject, new_seed(), "Ubuntu").await;
    assert_eq!(reinstalled.device.machine_id, Some(first_machine));
    assert_eq!(
        machine_daemon(&state, first_machine).await,
        Some(reinstalled.device.id)
    );
}

/// Only a machine's current daemon renames it as the computer (ADR-141). A
/// daemon whose machine was since picked up by another sign-in under the
/// same name still points at it, and is refused on both routes.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_daemon_that_lost_its_machine_renames_it_by_neither_route() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let old = daemon_signs_in(&state, &subject, new_seed(), "atlas").await;
    let machine_id = old.device.machine_id.expect("a daemon has a machine");
    end_sessions(&state, old.device.id).await;
    let new = daemon_signs_in(&state, &subject, new_seed(), "atlas").await;
    assert_eq!(new.device.machine_id, Some(machine_id), "picked up by name");
    assert_eq!(
        machine_daemon(&state, machine_id).await,
        Some(new.device.id)
    );
    // The old daemon still holds a token and still points at the machine.
    let issued = state
        .store
        .issue_session(
            &state.keystore,
            &state.config,
            old.user.id,
            old.device.id,
            None,
            None,
        )
        .await
        .expect("issue session");
    let old = Actor {
        device: state.store.device(old.device.id).await.unwrap(),
        access: issued.tokens.access_token,
        refresh: issued.tokens.refresh_token,
        ..old
    };
    assert_eq!(old.device.machine_id, Some(machine_id));

    let new_device_path = format!("/v1/devices/{}", new.device.id);
    let machine_path = format!("/v1/machines/{machine_id}/name");
    let body = Some(serde_json::json!({"name": "stale"}));
    for (method, path) in [
        (Method::PATCH, &new_device_path),
        (Method::PUT, &machine_path),
    ] {
        let (status, answer) = send(&state, request(method, path, Some(&old), body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        assert_eq!(answer["code"], "machine_rename_forbidden", "{answer}");
    }
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "atlas"
    );
    // The current daemon may.
    let (status, answer) = send(
        &state,
        request(Method::PUT, &machine_path, Some(&new), body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["name"], "stale");
}

/// The computer rule applies only to a computer's row under Devices: an
/// app's own row keeps the device rule (120 bytes), so a 100-character name
/// a computer may not have still names a desktop app (ADR-141).
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_long_name_still_names_an_app_but_not_a_computer() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let pc = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let desktop = actor_with_subject(&state, ConnectDeviceKind::Desktop, None, &subject).await;
    let long = "y".repeat(100);
    assert!(long.chars().count() > rein_protocol::COMPUTER_NAME_MAX_CHARS);
    let rename = |target: Uuid| {
        request(
            Method::PATCH,
            &format!("/v1/devices/{target}"),
            Some(&desktop),
            Some(serde_json::json!({"name": long})),
        )
    };
    let (status, answer) = send(&state, rename(desktop.device.id)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["name"], long.as_str());
    let (status, answer) = send(&state, rename(pc.device.id)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "invalid_machine_name", "{answer}");
}

/// A computer's name fits in what rein-connect keeps (ADR-141): 41 Chinese
/// characters are under 64 characters but over 120 bytes. Either route
/// refuses it whole, changing neither row and broadcasting nothing, and a
/// name either route took signs in again.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_name_over_the_bytes_rein_connect_keeps_changes_nothing() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let pc = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = pc.device.machine_id.expect("a daemon has a machine");
    let (base, _server) = serve_relay(&state, std::future::pending()).await;
    let mut watcher = relay_socket(&base, &phone).await;
    synced(&mut watcher).await;

    let wide = "界".repeat(41);
    assert!(wide.chars().count() <= rein_protocol::COMPUTER_NAME_MAX_CHARS);
    let device_path = format!("/v1/devices/{}", pc.device.id);
    let machine_path = format!("/v1/machines/{machine_id}/name");
    for (method, path) in [(Method::PATCH, &device_path), (Method::PUT, &machine_path)] {
        let (status, answer) = send(
            &state,
            request(
                method,
                path,
                Some(&phone),
                Some(serde_json::json!({ "name": wide })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {answer}");
        assert_eq!(answer["code"], "invalid_machine_name", "{answer}");
    }
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "atlas"
    );
    let row = listed_device(&state, &phone, &pc.device.id.to_string()).await;
    assert_eq!(row["name"], pc.device.name.as_str(), "{row}");

    // 40 fit. The Devices route answers with the row its one transaction
    // renamed, and the next rename anyone hears of is this one.
    let fits = "界".repeat(40);
    let (status, answer) = send(
        &state,
        request(
            Method::PATCH,
            &device_path,
            Some(&phone),
            Some(serde_json::json!({ "name": fits })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["name"], fits.as_str());
    let heard = next_event(&mut watcher, |event| {
        matches!(
            event,
            rein_protocol::RelayServerEvent::MachineRenamed { .. }
        )
    })
    .await;
    let rein_protocol::RelayServerEvent::MachineRenamed { renamed } = heard else {
        unreachable!()
    };
    assert_eq!(renamed.name, fits, "a refused rename was broadcast");

    // A daemon's sign-in checks its name with the same rule: the name the
    // Devices route took signs in again, and one it refused is refused here
    // too, before anything is stored. (This mock has no provider, so a name
    // that passes fails on later.)
    let start = |name: &str| {
        request(
            Method::POST,
            "/v1/auth/device/start",
            None,
            Some(serde_json::json!({
                "provider": "test",
                "device": {
                    "name": name,
                    "kind": "daemon",
                    "proof_public_key": b64(SigningKey::from_bytes(&pc.seed).verifying_key().as_bytes()),
                    "noise_static_public_key": b64(&random_bytes(32)),
                    "platform": "linux",
                    "machine_name": name,
                },
            })),
        )
    };
    let (status, answer) = send(&state, start(&wide)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer["code"] == "invalid_machine_name" || answer["code"] == "invalid_device_name",
        "{answer}"
    );
    // Under 120 bytes but over 64 characters: only the computer rule refuses
    // it, and a daemon's sign-in follows it.
    let long = "x".repeat(rein_protocol::COMPUTER_NAME_MAX_CHARS + 1);
    let (status, answer) = send(&state, start(&long)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "invalid_machine_name", "{answer}");
    let (_, answer) = send(&state, start(&fits)).await;
    assert_ne!(answer["code"], "invalid_machine_name", "{answer}");
    assert_ne!(answer["code"], "invalid_device_name", "{answer}");
}

/// Signing in again never renames the computer (ADR-141). A rename made
/// through rein-connect while the computer was signed out survives its next
/// sign-in under the old name, with the same proof key, so its daemon takes
/// it; a rename made on the computer meanwhile is pushed after and wins.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn signing_in_again_keeps_a_rename_made_while_signed_out() {
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let pc = actor_with_subject(&state, ConnectDeviceKind::Daemon, Some("atlas"), &subject).await;
    let phone = actor_with_subject(&state, ConnectDeviceKind::Mobile, None, &subject).await;
    let machine_id = pc.device.machine_id.expect("a daemon has a machine");
    let rename = |actor: &Actor, name: &str| {
        request(
            Method::PUT,
            &format!("/v1/machines/{machine_id}/name"),
            Some(actor),
            Some(serde_json::json!({ "name": name })),
        )
    };
    let sign_in_again = || async {
        let proof = SigningKey::from_bytes(&pc.seed)
            .verifying_key()
            .as_bytes()
            .to_vec();
        state
            .store
            .complete_login(
                "test",
                "https://idp.test",
                &subject,
                None,
                true,
                None,
                None,
                serde_json::json!({"sub": subject}),
                rein_connect::store::NewDevice {
                    kind: ConnectDeviceKind::Daemon,
                    name: "atlas".to_string(),
                    proof_public_key: proof,
                    noise_static_public_key: None,
                    platform: Some("linux".to_string()),
                    machine_name: Some("atlas".to_string()),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("sign the computer in again: {error:?}"));
    };

    // Renamed from the phone while the computer is signed out.
    let (status, answer) = send(&state, rename(&phone, "Studio")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    sign_in_again().await;
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "Studio"
    );
    let row = listed_device(&state, &phone, &pc.device.id.to_string()).await;
    assert_eq!(row["name"], "Studio", "{row}");

    // Renamed on the computer too while it was out (`reind name Desk`, still
    // pending): after signing in it pushes, and its name wins.
    sign_in_again().await;
    let pc_again = Actor {
        user: pc.user.clone(),
        device: state.store.device(pc.device.id).await.unwrap(),
        seed: pc.seed,
        access: pc.access.clone(),
        refresh: pc.refresh.clone(),
    };
    let (status, answer) = send(&state, rename(&pc_again, "Desk")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        listed_machine(&state, &phone, machine_id).await["name"],
        "Desk"
    );
}

// ---------------------------------------------------------------------------
// WP34: push delivery is concurrent, durable and superseded (ADR-219).
// ---------------------------------------------------------------------------

/// A relay configuration whose FCM and APNs both point at `server`.
fn push_config(server: &MockServer) -> Config {
    use p256::pkcs8::EncodePrivateKey as _;
    let key = p256::ecdsa::SigningKey::random(&mut rand_core::OsRng);
    let pem = key
        .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
        .expect("encode PKCS#8 PEM")
        .to_string();
    Config {
        fcm_service_account: Some(service_account(server, "demo")),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        apns_key: Some(pem),
        apns_key_id: Some("KEYID12345".to_string()),
        apns_team_id: Some("TEAM123456".to_string()),
        apns_url: server.uri(),
        apns_topic: "dev.spwnd.rein".to_string(),
        ..Config::default()
    }
}

/// A device of `subject`'s account, signed in through a store of its own, so
/// the relay's sign-in alert task never hears of it. These tests count and
/// order the outbox's rows, and a relay writes a sign-in alert for every
/// registered phone whatever senders it has (ADR-219, amended 2026-12-21);
/// when that task would run is not up to the test.
async fn push_actor(state: &AppState, kind: ConnectDeviceKind, subject: &str) -> Actor {
    let quiet = AppState {
        store: rein_connect::store::Store::from_pool(state.store.pool().clone()),
        ..state.clone()
    };
    actor_with_subject(&quiet, kind, None, subject).await
}

async fn fcm_token_ok(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(server)
        .await;
}

/// An alert service with an outbox over both senders of `config`, its group
/// window closed by hand. It seals with the state's own KEK, as every relay
/// sharing a database does.
fn outbox_service(
    state: &AppState,
    config: &Config,
    request_timeout: Duration,
) -> Arc<AlertService> {
    let envelope = &state.envelope;
    Arc::new(
        AlertService::new(
            state.store.clone(),
            Arc::new(
                FcmClient::new(config, reqwest::Client::new())
                    .with_request_timeout(request_timeout),
            ),
            Arc::new(
                rein_connect::apns::ApnsClient::new(config, reqwest::Client::new())
                    .with_request_timeout(request_timeout),
            ),
            Duration::from_secs(60),
            Duration::from_secs(120),
        )
        .manual_flush()
        .with_outbox(envelope.clone()),
    )
}

async fn register_phone(state: &AppState, phone: &Actor, token: &str, platform: &str) {
    state
        .store
        .register_push_device(
            phone.user.id,
            &phone.device.id.to_string(),
            token,
            platform,
            (platform == "android").then_some("dev.spwnd.rein"),
            Some("1.1.0"),
            true,
            false,
        )
        .await
        .expect("register the phone");
}

async fn outbox_rows(state: &AppState, user_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM push_outbox WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(state.store.pool())
        .await
        .expect("count outbox rows")
}

/// FCM requests that carried `token`.
async fn fcm_requests_for(server: &MockServer, token: &str) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).unwrap())
        .filter(|body| body["message"]["token"] == token)
        .collect()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn one_hung_phone_never_holds_up_the_others_and_is_tried_once() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // The first phone's route hangs past the request deadline.
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .and(body_string_contains("hung-fcm-token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"name": "x"}))
                .set_delay(Duration::from_secs(4)),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let hung = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let fine = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    // Registered first, so a one-by-one delivery would wait on it first.
    register_phone(&state, &hung, "hung-fcm-token", "android").await;
    register_phone(&state, &fine, "fine-fcm-token", "android").await;
    let service = outbox_service(&state, &config, Duration::from_secs(2));

    service
        .ingest(
            hung.user.id,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "ask",
            ),
        )
        .await;
    let flushing = {
        let service = Arc::clone(&service);
        let user = hung.user.id;
        tokio::spawn(async move { service.flush(user).await })
    };
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(
        fcm_requests_for(&server, "fine-fcm-token").await.len(),
        1,
        "the second phone waited on the first phone's hung request"
    );
    flushing.await.expect("flush");
    // A request with no answer may have reached FCM: it is never sent again,
    // and nothing waits in the outbox for it.
    assert_eq!(
        fcm_requests_for(&server, "hung-fcm-token").await.len(),
        1,
        "a timed-out send was tried again and could show twice"
    );
    assert_eq!(outbox_rows(&state, hung.user.id).await, 0);
    assert_eq!(service.retry_due_for(hung.user.id).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_provider_blip_is_retried_from_postgres_after_a_restart_and_delivered_once() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // Two answers of 503 asking for a one-second wait, then FCM recovers.
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "1")
                .set_body_string("unavailable"),
        )
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    register_phone(&state, &phone, "blip-fcm-token", "android").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));

    let thread = ThreadId::new_uuid_v7();
    service
        .ingest(
            phone.user.id,
            alert_activity(&thread, AgentAlertState::Approval, Utc::now(), "ask"),
        )
        .await;
    service.flush(phone.user.id).await;
    assert_eq!(fcm_requests_for(&server, "blip-fcm-token").await.len(), 1);
    assert_eq!(
        outbox_rows(&state, phone.user.id).await,
        1,
        "a 503 lost the alert instead of keeping it for another attempt"
    );
    // The alert is stored sealed: no thread title in Postgres.
    let readable: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM push_outbox
         WHERE user_id = $1 AND position(convert_to('Thread ask', 'UTF8') in ciphertext) > 0",
    )
    .bind(phone.user.id)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(readable, 0, "the outbox stored the thread title readable");

    // Not due yet: Retry-After asked for a second.
    assert_eq!(service.retry_due_for(phone.user.id).await, 0);

    // The relay restarts: a new service with the same KEK picks it up.
    drop(service);
    let restarted = outbox_service(&state, &config, Duration::from_secs(5));
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert_eq!(restarted.retry_due_for(phone.user.id).await, 1);
    assert_eq!(
        outbox_rows(&state, phone.user.id).await,
        1,
        "still waiting after the second 503"
    );
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert_eq!(restarted.retry_due_for(phone.user.id).await, 1);
    assert_eq!(outbox_rows(&state, phone.user.id).await, 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        restarted.retry_due_for(phone.user.id).await,
        0,
        "a delivered alert was sent again"
    );

    let sends = fcm_requests_for(&server, "blip-fcm-token").await;
    assert_eq!(sends.len(), 3, "two 503s and one delivery");
    for send in &sends {
        assert_eq!(send["message"]["data"]["state"], "approval");
        assert_eq!(send["message"]["data"]["thread_id"], thread.to_string());
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn expired_and_abandoned_retries_are_dropped_unsent() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let first = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let second = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    register_phone(&state, &first, "expired-fcm-token", "android").await;
    register_phone(&state, &second, "abandoned-fcm-token", "android").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    service
        .ingest(
            first.user.id,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Input,
                Utc::now(),
                "ask",
            ),
        )
        .await;
    service.flush(first.user.id).await;
    assert_eq!(outbox_rows(&state, first.user.id).await, 2);
    // One ran out of time; the other's send started on a relay that stopped
    // before FCM answered, so FCM may have taken it.
    let pool = state.store.pool();
    sqlx::query(
        "UPDATE push_outbox SET next_attempt_at = now(), expires_at = now() - interval '1 second'
         WHERE push_device_id = (SELECT id FROM push_devices WHERE token = 'expired-fcm-token')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE push_outbox SET next_attempt_at = now(),
                sending_until = now() - interval '1 second'
         WHERE push_device_id = (SELECT id FROM push_devices WHERE token = 'abandoned-fcm-token')",
    )
    .execute(pool)
    .await
    .unwrap();
    let before = server.received_requests().await.unwrap().len();
    assert_eq!(service.retry_due_for(first.user.id).await, 0);
    assert_eq!(outbox_rows(&state, first.user.id).await, 0);
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        before,
        "an expired or abandoned alert was sent"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_approval_answered_while_it_waits_is_never_sent() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    // Apple is down for the iPhone's first attempt.
    Mock::given(method("POST"))
        .and(wiremock::matchers::path_regex("^/3/device/"))
        .respond_with(ResponseTemplate::new(503).set_body_json(serde_json::json!({
            "reason": "ServiceUnavailable",
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path_regex("^/3/device/"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = android.user.id;
    register_phone(&state, &android, "answered-fcm-token", "android").await;
    let iphone_token = apns_device_token();
    register_phone(&state, &iphone, &iphone_token, "ios").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let machine = Uuid::now_v7();

    // Answered inside the group window: the approval never leaves; the turn
    // that runs again does (Android only).
    let quick = ThreadId::new_uuid_v7();
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&quick, AgentAlertState::Approval, Utc::now(), "q-ask"),
        )
        .await;
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&quick, AgentAlertState::Working, Utc::now(), "q-run"),
        )
        .await;
    service.flush(user).await;
    let states: Vec<String> = fcm_requests_for(&server, "answered-fcm-token")
        .await
        .iter()
        .map(|body| {
            body["message"]["data"]["state"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        states,
        vec!["working"],
        "an approval answered inside the window still buzzed"
    );
    let apns_path = format!("/3/device/{iphone_token}");
    let apns_sends = |requests: Vec<wiremock::Request>| {
        requests
            .into_iter()
            .filter(|request| request.url.path() == apns_path)
            .collect::<Vec<_>>()
    };
    assert!(
        apns_sends(server.received_requests().await.unwrap()).is_empty(),
        "the iPhone was told about an approval already answered"
    );

    // Asked and sent: Android takes it, Apple is down for the iPhone, so it
    // waits in the outbox. Then the approval is answered: the turn runs again,
    // and the waiting iPhone alert is dropped rather than sent late.
    let slow = ThreadId::new_uuid_v7();
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&slow, AgentAlertState::Approval, Utc::now(), "s-ask"),
        )
        .await;
    service.flush(user).await;
    let first = apns_sends(server.received_requests().await.unwrap());
    assert_eq!(first.len(), 1);
    // The iPhone alert names its thread for APNs, so the thread's next
    // alert replaces it on the lock screen.
    assert_eq!(
        first[0].headers["apns-collapse-id"],
        rein_connect::alerts::thread_key(&machine.to_string(), slow.as_str()).as_str()
    );
    assert!(first[0].headers.get("apns-id").is_some());
    assert_eq!(outbox_rows(&state, user).await, 1);
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&slow, AgentAlertState::Working, Utc::now(), "s-run"),
        )
        .await;
    service.flush(user).await;
    assert_eq!(
        outbox_rows(&state, user).await,
        0,
        "the answered approval still waited to be sent"
    );
    sqlx::query("UPDATE push_outbox SET next_attempt_at = now() WHERE user_id = $1")
        .bind(user)
        .execute(state.store.pool())
        .await
        .unwrap();
    assert_eq!(service.retry_due_for(user).await, 0);
    assert_eq!(
        apns_sends(server.received_requests().await.unwrap()).len(),
        1,
        "the iPhone got the answered approval late"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_token_apns_keeps_refusing_is_marked_dead_after_a_day_and_swept() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path_regex("^/3/device/"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "reason": "BadDeviceToken",
        })))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let token = apns_device_token();
    register_phone(&state, &phone, &token, "ios").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let user = phone.user.id;
    let pool = state.store.pool();
    let ask = |label: &str| {
        alert_activity(
            &ThreadId::new_uuid_v7(),
            AgentAlertState::Approval,
            Utc::now(),
            label,
        )
    };

    // Three refusals inside a day are not enough: a relay pointed at the
    // wrong APNs host for an hour must not silence every iPhone.
    for label in ["one", "two", "three"] {
        service.ingest(user, ask(label)).await;
        service.flush(user).await;
    }
    assert_eq!(state.store.push_devices(user).await.unwrap().len(), 1);
    let strikes: i32 =
        sqlx::query_scalar("SELECT token_strikes FROM push_devices WHERE token = $1")
            .bind(&token)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(strikes, 3);
    assert_eq!(
        outbox_rows(&state, user).await,
        0,
        "a refused token was kept for a retry"
    );

    // The first refusal was more than a day ago: the next one marks it dead.
    sqlx::query(
        "UPDATE push_devices SET first_strike_at = now() - interval '25 hours' WHERE token = $1",
    )
    .bind(&token)
    .execute(pool)
    .await
    .unwrap();
    service.ingest(user, ask("four")).await;
    service.flush(user).await;
    assert!(
        state.store.push_devices(user).await.unwrap().is_empty(),
        "a dead token is still sent alerts"
    );
    let before = server.received_requests().await.unwrap().len();
    service.ingest(user, ask("five")).await;
    service.flush(user).await;
    assert_eq!(server.received_requests().await.unwrap().len(), before);

    // Registering again (a new install, or the app fixed) clears it.
    register_phone(&state, &phone, &token, "ios").await;
    assert_eq!(state.store.push_devices(user).await.unwrap().len(), 1);
    sqlx::query(
        "UPDATE push_devices SET token_strikes = 9, first_strike_at = now() - interval '2 days',
                dead_at = now() WHERE token = $1",
    )
    .bind(&token)
    .execute(pool)
    .await
    .unwrap();
    // The retention sweep deletes a dead registration.
    let swept = state.store.sweep_push_devices(None).await.unwrap();
    assert!(swept >= 1);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM push_devices WHERE token = $1")
        .bind(&token)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_delivery_clears_a_tokens_strikes() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path_regex("^/3/device/"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let token = apns_device_token();
    register_phone(&state, &phone, &token, "ios").await;
    let pool = state.store.pool();
    sqlx::query(
        "UPDATE push_devices SET token_strikes = 2, first_strike_at = now() - interval '2 hours'
         WHERE token = $1",
    )
    .bind(&token)
    .execute(pool)
    .await
    .unwrap();
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    service
        .ingest(
            phone.user.id,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Completed,
                Utc::now(),
                "done",
            ),
        )
        .await;
    service.flush(phone.user.id).await;
    let (strikes, first): (i32, Option<chrono::DateTime<Utc>>) =
        sqlx::query_as("SELECT token_strikes, first_strike_at FROM push_devices WHERE token = $1")
            .bind(&token)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(strikes, 0);
    assert!(first.is_none());
}

// ---------------------------------------------------------------------------
// WP34 council fixes: the outbox is written first and sent one ordered stream
// per phone, rechecked as it is sent (ADR-219).
// ---------------------------------------------------------------------------

/// APNs requests that carried `token`.
async fn apns_requests_for(server: &MockServer, token: &str) -> usize {
    let device = format!("/3/device/{token}");
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path() == device)
        .count()
}

/// The `state` of each FCM request for `token`, in the order FCM got them.
async fn fcm_states_for(server: &MockServer, token: &str) -> Vec<String> {
    fcm_requests_for(server, token)
        .await
        .iter()
        .map(|body| {
            body["message"]["data"]["state"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

/// FCM requests whose alert carries `needle` (a thread title).
async fn fcm_requests_with(server: &MockServer, needle: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .filter(|request| String::from_utf8_lossy(&request.body).contains(needle))
        .count()
}

/// Makes every waiting alert of the account due now, instead of sleeping out
/// its backoff.
async fn make_due(state: &AppState, user_id: Uuid) {
    sqlx::query(
        "UPDATE push_outbox SET next_attempt_at = now()
         WHERE user_id = $1 AND sending_until IS NULL",
    )
    .bind(user_id)
    .execute(state.store.pool())
    .await
    .expect("make the outbox due");
}

fn fcm_503() -> ResponseTemplate {
    ResponseTemplate::new(503)
        .insert_header("retry-after", "1")
        .set_body_string("unavailable")
}

fn apns_503() -> ResponseTemplate {
    ResponseTemplate::new(503)
        .insert_header("retry-after", "1")
        .set_body_json(serde_json::json!({"reason": "ServiceUnavailable"}))
}

fn fcm_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"}))
}

fn fcm_send_path() -> wiremock::matchers::PathExactMatcher {
    path("/v1/projects/demo/messages:send")
}

fn apns_path() -> wiremock::matchers::PathRegexMatcher {
    wiremock::matchers::path_regex("^/3/device/")
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_restart_with_more_due_alerts_than_send_slots_loses_none() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // The first attempt at each of twelve phones is turned away, then FCM
    // hangs past every deadline.
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(12)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok().set_delay(Duration::from_secs(20)))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let mut tokens = Vec::new();
    let mut user = Uuid::nil();
    for index in 0..12 {
        let phone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
        let token = format!("slot-{index}-{}", Uuid::now_v7());
        register_phone(&state, &phone, &token, "android").await;
        tokens.push(token);
        user = phone.user.id;
    }
    let first = outbox_service(&state, &config, Duration::from_secs(15));
    first
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "slots",
            ),
        )
        .await;
    first.flush(user).await;
    assert_eq!(outbox_rows(&state, user).await, 12);
    make_due(&state, user).await;

    // The relay takes only as many as it can send at once, then stops while
    // those sends hang.
    let sending = {
        let first = Arc::clone(&first);
        tokio::spawn(async move { first.retry_due_for(user).await })
    };
    tokio::time::sleep(Duration::from_millis(800)).await;
    let claimed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM push_outbox WHERE user_id = $1 AND sending_until IS NOT NULL",
    )
    .bind(user)
    .fetch_one(state.store.pool())
    .await
    .unwrap();
    assert_eq!(
        claimed, 10,
        "the relay claimed alerts it had no free slot to send"
    );
    sending.abort();
    let _ = sending.await;
    drop(first);
    // Their claims run out: those ten may have reached FCM.
    sqlx::query(
        "UPDATE push_outbox SET sending_until = now() - interval '1 second'
         WHERE user_id = $1 AND sending_until IS NOT NULL",
    )
    .bind(user)
    .execute(state.store.pool())
    .await
    .unwrap();

    server.reset().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let restarted = outbox_service(&state, &config, Duration::from_secs(5));
    assert_eq!(
        restarted.retry_due_for(user).await,
        2,
        "the two alerts never started were lost to the stopped relay's claim"
    );
    let mut resent = 0;
    for token in &tokens {
        resent += fcm_requests_for(&server, token).await.len();
    }
    assert_eq!(
        resent, 2,
        "only the two unstarted alerts go out; the ten in flight are never sent twice"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_waiting_alert_is_checked_again_when_it_is_sent() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let removed = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let moved = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let kept = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = kept.user.id;
    register_phone(&state, &removed, "recheck-removed-token", "android").await;
    register_phone(&state, &moved, "recheck-moved-token", "android").await;
    register_phone(&state, &kept, "recheck-kept-token", "android").await;
    let pool = state.store.pool();
    // A computer with its main host switched on.
    let machine = Uuid::now_v7();
    sqlx::query("INSERT INTO machines (id, user_id, name) VALUES ($1, $2, 'atlas')")
        .bind(machine)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO machine_hosts (id, machine_id, name, kind) VALUES ($1, $2, 'atlas', 'host')",
    )
    .bind(Uuid::now_v7())
    .bind(machine)
    .execute(pool)
    .await
    .unwrap();
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "recheck",
            ),
        )
        .await;
    service.flush(user).await;
    assert_eq!(outbox_rows(&state, user).await, 3);

    // While they wait, one phone is removed (its registration row survives,
    // the second line of defence) and another registration leaves the
    // account.
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(removed.device.id)
        .execute(pool)
        .await
        .unwrap();
    let other = actor(&state, ConnectDeviceKind::Mobile, None).await;
    sqlx::query("UPDATE push_devices SET user_id = $1 WHERE token = 'recheck-moved-token'")
        .bind(other.user.id)
        .execute(pool)
        .await
        .unwrap();
    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 1);
    assert_eq!(
        fcm_requests_for(&server, "recheck-kept-token").await.len(),
        2
    );
    assert_eq!(
        fcm_requests_for(&server, "recheck-removed-token")
            .await
            .len(),
        1,
        "a removed phone got the alert from the cached token"
    );
    assert_eq!(
        fcm_requests_for(&server, "recheck-moved-token").await.len(),
        1,
        "a registration that left the account got its old account's alert"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);

    // A computer switched off mutes what it already asked for.
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Input,
                Utc::now(),
                "muted",
            ),
        )
        .await;
    service.flush(user).await;
    assert_eq!(outbox_rows(&state, user).await, 1);
    sqlx::query(
        "INSERT INTO machine_host_settings (machine_id, name, enabled) VALUES ($1, 'atlas', false)",
    )
    .bind(machine)
    .execute(pool)
    .await
    .unwrap();
    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 0);
    assert_eq!(
        fcm_requests_with(&server, "Thread muted").await,
        1,
        "a switched-off computer's alert was sent"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_refused_approval_answered_through_another_relay_never_buzzes() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    // Apple takes its time, then turns the first attempt away.
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(apns_503().set_delay(Duration::from_millis(1_500)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let iphone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let user = iphone.user.id;
    let token = apns_device_token();
    register_phone(&state, &iphone, &token, "ios").await;
    let first = outbox_service(&state, &config, Duration::from_secs(5));
    let second = outbox_service(&state, &config, Duration::from_secs(5));
    let machine = Uuid::now_v7();
    let thread = ThreadId::new_uuid_v7();

    first
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Approval, Utc::now(), "ask"),
        )
        .await;
    let sending = {
        let first = Arc::clone(&first);
        tokio::spawn(async move { first.flush(user).await })
    };
    // While Apple is still answering, the approval is answered: the turn
    // runs again, and that frame reaches the other relay.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(apns_requests_for(&server, &token).await, 1);
    second
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Working, Utc::now(), "run"),
        )
        .await;
    second.flush(user).await;
    sending.await.expect("flush");
    assert_eq!(
        outbox_rows(&state, user).await,
        0,
        "the answered approval was put back for another attempt"
    );
    make_due(&state, user).await;
    assert_eq!(first.retry_due_for(user).await, 0);
    assert_eq!(second.retry_due_for(user).await, 0);
    assert_eq!(
        apns_requests_for(&server, &token).await,
        1,
        "an answered approval buzzed the iPhone"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_refused_finish_survives_the_next_turn_and_comes_first_on_android() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(apns_503())
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = android.user.id;
    register_phone(&state, &android, "finish-first-fcm-token", "android").await;
    let iphone_token = apns_device_token();
    register_phone(&state, &iphone, &iphone_token, "ios").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let machine = Uuid::now_v7();
    let thread = ThreadId::new_uuid_v7();

    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Completed, Utc::now(), "done"),
        )
        .await;
    service.flush(user).await;
    assert_eq!(outbox_rows(&state, user).await, 2, "both phones refused");
    // A queued message starts the next turn at once.
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Working, Utc::now(), "next"),
        )
        .await;
    service.flush(user).await;
    assert_eq!(
        outbox_rows(&state, user).await,
        3,
        "the next turn's start dropped a waiting finish"
    );
    assert_eq!(
        fcm_states_for(&server, "finish-first-fcm-token").await,
        vec!["completed"],
        "Android's Live Update went out ahead of the finish it follows"
    );

    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 3);
    assert_eq!(
        fcm_states_for(&server, "finish-first-fcm-token").await,
        vec!["completed", "completed", "working"],
        "Android must get the finish, then the next turn's update"
    );
    assert_eq!(
        apns_requests_for(&server, &iphone_token).await,
        2,
        "the iPhone lost its finish to a turn start it is never sent"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn one_phone_gets_its_alerts_in_order_across_two_relays() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // The first alert is turned away once, and its second attempt is slow.
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .and(body_string_contains("Thread order-one"))
        .respond_with(fcm_503())
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .and(body_string_contains("Thread order-one"))
        .respond_with(fcm_ok().set_delay(Duration::from_millis(1_500)))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let user = phone.user.id;
    register_phone(&state, &phone, "ordered-fcm-token", "android").await;
    let first = outbox_service(&state, &config, Duration::from_secs(5));
    let second = outbox_service(&state, &config, Duration::from_secs(5));

    first
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "order-one",
            ),
        )
        .await;
    first.flush(user).await;
    // A newer alert for the same phone waits behind the older one.
    first
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Input,
                Utc::now(),
                "order-two",
            ),
        )
        .await;
    first.flush(user).await;
    assert_eq!(
        fcm_requests_with(&server, "Thread order-two").await,
        0,
        "a fresh alert overtook the phone's waiting one"
    );
    assert_eq!(outbox_rows(&state, user).await, 2);

    make_due(&state, user).await;
    let one = {
        let first = Arc::clone(&first);
        tokio::spawn(async move { first.retry_due_for(user).await })
    };
    let two = {
        let second = Arc::clone(&second);
        tokio::spawn(async move { second.retry_due_for(user).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(fcm_requests_with(&server, "Thread order-one").await, 2);
    assert_eq!(
        fcm_requests_with(&server, "Thread order-two").await,
        0,
        "the other relay sent the newer alert while the older one was in flight"
    );
    let taken = one.await.unwrap() + two.await.unwrap();
    assert_eq!(taken, 2, "each alert is taken once across both relays");
    let order: Vec<bool> = fcm_requests_for(&server, "ordered-fcm-token")
        .await
        .iter()
        .map(|body| body.to_string().contains("Thread order-two"))
        .collect();
    assert_eq!(order, vec![false, false, true]);
    assert_eq!(outbox_rows(&state, user).await, 0);
}

/// Makes `push_outbox` writes for an account fail on demand: a write the
/// relay makes, refused by Postgres itself.
async fn install_outbox_failures(state: &AppState) {
    let pool = state.store.pool();
    for statement in [
        "CREATE TABLE IF NOT EXISTS test_push_outbox_failures (
             user_id UUID PRIMARY KEY,
             inserts_until TIMESTAMPTZ,
             reschedules_until TIMESTAMPTZ)",
        "CREATE OR REPLACE FUNCTION test_fail_push_outbox() RETURNS trigger AS $$
         BEGIN
           IF TG_OP = 'INSERT' AND EXISTS (
                SELECT 1 FROM test_push_outbox_failures f
                WHERE f.user_id = NEW.user_id AND f.inserts_until > clock_timestamp()) THEN
             RAISE EXCEPTION 'test: the outbox write failed';
           END IF;
           IF TG_OP = 'UPDATE' AND OLD.sending_until IS NOT NULL AND NEW.sending_until IS NULL
              AND EXISTS (
                SELECT 1 FROM test_push_outbox_failures f
                WHERE f.user_id = NEW.user_id AND f.reschedules_until > clock_timestamp()) THEN
             RAISE EXCEPTION 'test: the outbox write failed';
           END IF;
           RETURN NEW;
         END $$ LANGUAGE plpgsql",
        "DROP TRIGGER IF EXISTS test_fail_push_outbox ON push_outbox",
        "CREATE TRIGGER test_fail_push_outbox BEFORE INSERT OR UPDATE ON push_outbox
             FOR EACH ROW EXECUTE FUNCTION test_fail_push_outbox()",
    ] {
        sqlx::query(statement)
            .execute(pool)
            .await
            .expect("install the outbox failure trigger");
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_interrupted_outbox_write_reaches_only_the_phones_that_missed_it() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .and(body_string_contains("interrupted-hung-token"))
        .respond_with(fcm_ok().set_delay(Duration::from_secs(4)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .and(body_string_contains("Thread second"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "30")
                .set_body_json(serde_json::json!({"reason": "ServiceUnavailable"})),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    install_outbox_failures(&state).await;
    let subject = Uuid::now_v7().to_string();
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = android.user.id;
    register_phone(&state, &android, "interrupted-fcm-token", "android").await;
    let iphone_token = apns_device_token();
    register_phone(&state, &iphone, &iphone_token, "ios").await;
    let service = outbox_service(&state, &config, Duration::from_secs(2));
    let pool = state.store.pool();

    // The write before any send fails for a moment. The daemon has already
    // dropped its copy, so the relay writes it again by itself: every phone
    // gets it once, with no replay of the transition.
    sqlx::query(
        "INSERT INTO test_push_outbox_failures (user_id, inserts_until)
         VALUES ($1, clock_timestamp() + interval '700 milliseconds')",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    let thread = ThreadId::new_uuid_v7();
    let ask = alert_activity(&thread, AgentAlertState::Approval, Utc::now(), "first");
    service.ingest(user, ask.clone()).await;
    service.flush(user).await;
    assert_eq!(
        fcm_requests_for(&server, "interrupted-fcm-token")
            .await
            .len(),
        1,
        "an alert whose first outbox write failed was lost"
    );
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 1);
    sqlx::query("DELETE FROM test_push_outbox_failures WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    // Once written, a replay is dropped as before.
    service.ingest(user, ask).await;
    service.flush(user).await;
    assert_eq!(
        fcm_requests_for(&server, "interrupted-fcm-token")
            .await
            .len(),
        1
    );
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 1);

    // Android takes the next alert, a third phone's request times out, and
    // Apple turns the iPhone away; recording that refusal fails for a
    // moment. The iPhone still gets it, and neither of the others twice.
    let hung = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    register_phone(&state, &hung, "interrupted-hung-token", "android").await;
    sqlx::query(
        "INSERT INTO test_push_outbox_failures (user_id, reschedules_until)
         VALUES ($1, clock_timestamp() + interval '600 milliseconds')",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    service
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Input,
                Utc::now(),
                "second",
            ),
        )
        .await;
    service.flush(user).await;
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 2);
    assert_eq!(
        outbox_rows(&state, user).await,
        1,
        "the iPhone's refused alert was lost when its write failed"
    );
    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 1);
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 3);
    assert_eq!(
        fcm_requests_for(&server, "interrupted-fcm-token")
            .await
            .len(),
        2,
        "the phone that took the alert got it again"
    );
    assert_eq!(
        fcm_requests_for(&server, "interrupted-hung-token")
            .await
            .len(),
        1,
        "a send that timed out was tried again"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
    sqlx::query("DELETE FROM test_push_outbox_failures WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_relay_without_apns_leaves_iphone_alerts_to_one_with_it() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let fcm_only_config = Config {
        apns_key: None,
        ..push_config(&server)
    };
    let apns_only_config = Config {
        fcm_service_account: None,
        ..push_config(&server)
    };
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = iphone.user.id;
    let token = apns_device_token();
    register_phone(&state, &iphone, &token, "ios").await;
    register_phone(&state, &android, "platform-fcm-token", "android").await;
    let full = outbox_service(&state, &config, Duration::from_secs(5));
    let fcm_only = outbox_service(&state, &fcm_only_config, Duration::from_secs(5));
    let apns_only = outbox_service(&state, &apns_only_config, Duration::from_secs(5));

    // The relay that takes the frame has no APNs sender: it still writes the
    // iPhone's alert, sends only Android's, and leaves the iPhone's waiting.
    fcm_only
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "platform",
            ),
        )
        .await;
    fcm_only.flush(user).await;
    assert_eq!(
        fcm_requests_for(&server, "platform-fcm-token").await.len(),
        1
    );
    assert_eq!(
        outbox_rows(&state, user).await,
        1,
        "a relay with no APNs sender wrote nothing for the iPhone"
    );
    assert_eq!(
        fcm_only.retry_due_for(user).await,
        0,
        "a relay with no APNs sender took an iPhone alert"
    );
    assert_eq!(apns_requests_for(&server, &token).await, 0);
    let ours: chrono::DateTime<Utc> =
        sqlx::query_scalar("SELECT next_attempt_at FROM push_outbox WHERE user_id = $1")
            .bind(user)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_ne!(
        state.store.next_push_send_at(&["android"]).await.unwrap(),
        Some(ours),
        "a relay with no APNs sender woke up for an iPhone alert"
    );
    assert!(
        state
            .store
            .next_push_send_at(&["ios"])
            .await
            .unwrap()
            .is_some_and(|at| at <= ours)
    );
    assert_eq!(full.retry_due_for(user).await, 1);
    assert_eq!(apns_requests_for(&server, &token).await, 1);
    assert_eq!(outbox_rows(&state, user).await, 0);

    // The same the other way: a relay with only APNs writes Android's Live
    // Update for a relay that has FCM.
    apns_only
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Working,
                Utc::now(),
                "platform-run",
            ),
        )
        .await;
    apns_only.flush(user).await;
    assert_eq!(
        outbox_rows(&state, user).await,
        1,
        "a relay with no FCM sender wrote no Live Update"
    );
    assert_eq!(apns_only.retry_due_for(user).await, 0);
    assert_eq!(fcm_only.retry_due_for(user).await, 1);
    assert_eq!(
        fcm_states_for(&server, "platform-fcm-token").await,
        vec!["approval", "working"]
    );
    assert_eq!(apns_requests_for(&server, &token).await, 1);
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_refused_finish_is_never_sent_past_the_completion_cutoff() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    // Two accounts, so each finish is its phone's first alert.
    let early_phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let late_phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    register_phone(&state, &early_phone, "cutoff-early-token", "android").await;
    register_phone(&state, &late_phone, "cutoff-late-token", "android").await;
    // The completion cutoff is 120 s.
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let pool = state.store.pool();

    let early_at = Utc::now() - chrono::Duration::seconds(100);
    let late_at = Utc::now() - chrono::Duration::seconds(118);
    for (phone, at, label) in [
        (&early_phone, early_at, "early"),
        (&late_phone, late_at, "late"),
    ] {
        service
            .ingest(
                phone.user.id,
                alert_activity(
                    &ThreadId::new_uuid_v7(),
                    AgentAlertState::Completed,
                    at,
                    label,
                ),
            )
            .await;
        service.flush(phone.user.id).await;
        // Turned away; it waits only until 120 s after it finished, not five
        // minutes from the first attempt.
        let expiry: chrono::DateTime<Utc> =
            sqlx::query_scalar("SELECT expires_at FROM push_outbox WHERE user_id = $1")
                .bind(phone.user.id)
                .fetch_one(pool)
                .await
                .expect("the refused finish waits");
        let off = (expiry - (at + chrono::Duration::seconds(120)))
            .num_milliseconds()
            .abs();
        assert!(
            off < 5,
            "a finish's retries must end at the cutoff, {off} ms off"
        );
    }

    // Past the late one's cutoff, before the early one's.
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    make_due(&state, early_phone.user.id).await;
    make_due(&state, late_phone.user.id).await;
    assert_eq!(service.retry_due_for(late_phone.user.id).await, 0);
    assert_eq!(service.retry_due_for(early_phone.user.id).await, 1);
    assert_eq!(
        fcm_requests_for(&server, "cutoff-early-token").await.len(),
        2
    );
    assert_eq!(
        fcm_requests_for(&server, "cutoff-late-token").await.len(),
        1,
        "a finish was sent past the completion cutoff"
    );
    assert_eq!(outbox_rows(&state, late_phone.user.id).await, 0);
    assert_eq!(outbox_rows(&state, early_phone.user.id).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn strikes_follow_the_registration_they_were_earned_on() {
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let token = apns_device_token();
    register_phone(&state, &phone, &token, "ios").await;
    let pool = state.store.pool();
    let row = state
        .store
        .push_device(phone.user.id, &phone.device.id.to_string())
        .await
        .unwrap()
        .expect("registered");
    sqlx::query(
        "UPDATE push_devices SET token_strikes = 2, first_strike_at = now() - interval '25 hours'
         WHERE id = $1",
    )
    .bind(row.id)
    .execute(pool)
    .await
    .unwrap();
    let day = Duration::from_secs(24 * 60 * 60);

    // A third refusal marks it dead while another send to it is still in
    // flight; that send is then taken. The token works, so the success wins
    // whatever order they land in.
    assert!(
        state
            .store
            .strike_push_device(row.id, row.updated_at, 3, day)
            .await
            .unwrap()
    );
    state
        .store
        .clear_push_strikes(row.id, row.updated_at)
        .await
        .unwrap();
    let (strikes, first, dead): (
        i32,
        Option<chrono::DateTime<Utc>>,
        Option<chrono::DateTime<Utc>>,
    ) = sqlx::query_as(
        "SELECT token_strikes, first_strike_at, dead_at FROM push_devices WHERE id = $1",
    )
    .bind(row.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((strikes, first, dead), (0, None, None));
    state.store.sweep_push_devices(None).await.unwrap();
    assert_eq!(
        state.store.push_devices(phone.user.id).await.unwrap().len(),
        1,
        "a phone that just took an alert was swept as dead"
    );

    // The phone registers again; an answer to a send made before that
    // counts neither for nor against the new registration.
    tokio::time::sleep(Duration::from_millis(5)).await;
    register_phone(&state, &phone, &token, "ios").await;
    sqlx::query(
        "UPDATE push_devices SET token_strikes = 2, first_strike_at = now() - interval '25 hours'
         WHERE id = $1",
    )
    .bind(row.id)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        !state
            .store
            .strike_push_device(row.id, row.updated_at, 3, day)
            .await
            .unwrap()
    );
    state
        .store
        .clear_push_strikes(row.id, row.updated_at)
        .await
        .unwrap();
    let strikes: i32 = sqlx::query_scalar("SELECT token_strikes FROM push_devices WHERE id = $1")
        .bind(row.id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        strikes, 2,
        "an old send's answer changed the new registration"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_retried_sign_in_alert_needs_its_code_to_be_still_waiting() {
    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_503())
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let phone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let laptop = push_actor(&state, ConnectDeviceKind::Web, &subject).await;
    let user = phone.user.id;
    register_phone(&state, &phone, "sign-in-fcm-token", "android").await;
    let pool = state.store.pool();
    let wait_with = |code: &'static str| {
        sqlx::query(
            "INSERT INTO device_approvals (device_id, user_id, code, expires_at)
             VALUES ($1, $2, $3, now() + interval '10 minutes')
             ON CONFLICT (device_id) DO UPDATE SET code = excluded.code,
                 expires_at = excluded.expires_at",
        )
        .bind(laptop.device.id)
        .bind(user)
        .bind(code)
    };
    let sign_in = |code: &str| rein_connect::store::NewSignIn {
        user_id: user,
        device_id: laptop.device.id,
        name: "Laptop".to_string(),
        kind: "web".to_string(),
        approval_code: Some(code.to_string()),
    };
    let service = outbox_service(&state, &config, Duration::from_secs(5));

    wait_with("111111").execute(pool).await.unwrap();
    service.notify_new_sign_in(&sign_in("111111")).await;
    assert_eq!(outbox_rows(&state, user).await, 1);
    // The laptop signs in again and gets a new code. Its alert waits behind
    // the phone's first one.
    wait_with("222222").execute(pool).await.unwrap();
    service.notify_new_sign_in(&sign_in("222222")).await;
    assert_eq!(outbox_rows(&state, user).await, 2);
    assert_eq!(fcm_requests_with(&server, "222222").await, 0);
    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 2);
    assert_eq!(
        fcm_requests_with(&server, "111111").await,
        1,
        "a replaced approval code was sent again"
    );
    assert_eq!(fcm_requests_with(&server, "222222").await, 1);
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_grouped_request_waits_until_every_thread_in_it_is_answered() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(apns_503())
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let iphone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let user = iphone.user.id;
    let token = apns_device_token();
    register_phone(&state, &iphone, &token, "ios").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let machine = Uuid::now_v7();
    let one = ThreadId::new_uuid_v7();
    let two = ThreadId::new_uuid_v7();

    for (thread, label) in [(&one, "group-one"), (&two, "group-two")] {
        service
            .ingest_from(
                user,
                Some(machine),
                alert_activity(thread, AgentAlertState::Approval, Utc::now(), label),
            )
            .await;
    }
    service.flush(user).await;
    assert_eq!(apns_requests_for(&server, &token).await, 1);
    assert_eq!(outbox_rows(&state, user).await, 1);
    // One of the two is answered: the other still needs the person.
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&one, AgentAlertState::Working, Utc::now(), "group-one-run"),
        )
        .await;
    service.flush(user).await;
    assert_eq!(outbox_rows(&state, user).await, 1);
    // Both answered: "2 agents need attention" is not sent late.
    service
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&two, AgentAlertState::Working, Utc::now(), "group-two-run"),
        )
        .await;
    service.flush(user).await;
    make_due(&state, user).await;
    assert_eq!(service.retry_due_for(user).await, 0);
    assert_eq!(
        apns_requests_for(&server, &token).await,
        1,
        "a grouped request answered everywhere was sent late"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn push_status_does_not_report_a_dead_registration() {
    let server = MockServer::start().await;
    let account = service_account(&server, "demo");
    let state = test_state_with(move |config| config.fcm_service_account = Some(account)).await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    register_phone(
        &state,
        &phone,
        &format!("status-{}", Uuid::now_v7()),
        "android",
    )
    .await;
    let (code, body) = send(
        &state,
        request(Method::GET, "/v1/push/status", Some(&phone), None),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["registered"], true);
    assert_eq!(body["devices"], 1);
    sqlx::query("UPDATE push_devices SET dead_at = now() WHERE user_id = $1")
        .bind(phone.user.id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let (code, body) = send(
        &state,
        request(Method::GET, "/v1/push/status", Some(&phone), None),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        body["registered"], false,
        "a registration that gets no alerts was reported as registered"
    );
    assert_eq!(body["devices"], 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn only_a_relay_with_the_outbox_loop_on_retries_by_itself() {
    use rein_protocol::{AgentAlertState, ThreadId};

    for looping in [false, true] {
        let server = MockServer::start().await;
        fcm_token_ok(&server).await;
        Mock::given(method("POST"))
            .and(fcm_send_path())
            .respond_with(fcm_503())
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(fcm_send_path())
            .respond_with(fcm_ok())
            .mount(&server)
            .await;
        let push = push_config(&server);
        let state = test_state_with(move |config| {
            config.fcm_service_account = push.fcm_service_account.clone();
            config.fcm_token_url = push.fcm_token_url.clone();
            config.fcm_url = push.fcm_url.clone();
            config.push_group_window_ms = 50;
            config.push_outbox_loop = looping;
        })
        .await;
        let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
        let token = format!("loop-{looping}-{}", Uuid::now_v7());
        register_phone(&state, &phone, &token, "android").await;
        state
            .alerts
            .ingest(
                phone.user.id,
                alert_activity(
                    &ThreadId::new_uuid_v7(),
                    AgentAlertState::Approval,
                    Utc::now(),
                    "loop",
                ),
            )
            .await;
        let mut sent = 0;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            sent = fcm_requests_for(&server, &token).await.len();
            if sent == 2 {
                break;
            }
        }
        assert_eq!(
            sent,
            if looping { 2 } else { 1 },
            "outbox loop on: {looping}"
        );
        if !looping {
            assert_eq!(outbox_rows(&state, phone.user.id).await, 1);
            sqlx::query("DELETE FROM push_outbox WHERE user_id = $1")
                .bind(phone.user.id)
                .execute(state.store.pool())
                .await
                .unwrap();
        }
    }
}

// ---------------------------------------------------------------------------
// Final-pass follow-ups to WP34 (ADR-219, amended 2026-12-21).
// ---------------------------------------------------------------------------

/// FCM's answer for a token it no longer knows.
fn fcm_unregistered() -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_json(serde_json::json!({
        "error": {
            "status": "NOT_FOUND",
            "details": [{
                "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                "errorCode": "UNREGISTERED"
            }]
        }
    }))
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_finish_one_relay_holds_goes_before_the_turn_another_relay_starts() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = android.user.id;
    register_phone(&state, &android, "held-finish-fcm-token", "android").await;
    let iphone_token = apns_device_token();
    register_phone(&state, &iphone, &iphone_token, "ios").await;
    let relay_a = outbox_service(&state, &config, Duration::from_secs(5));
    let relay_b = outbox_service(&state, &config, Duration::from_secs(5));
    let machine = Uuid::now_v7();
    let thread = ThreadId::new_uuid_v7();

    // Relay A takes the finish and holds it for its group window.
    relay_a
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Completed, Utc::now(), "held-done"),
        )
        .await;
    // The daemon reconnects to relay B, where a queued message starts the
    // next turn before A has written the finish.
    relay_b
        .ingest_from(
            user,
            Some(machine),
            alert_activity(&thread, AgentAlertState::Working, Utc::now(), "held-run"),
        )
        .await;
    relay_b.flush(user).await;
    assert!(
        fcm_states_for(&server, "held-finish-fcm-token")
            .await
            .is_empty(),
        "the next turn's Live Update went out ahead of the finish another relay holds"
    );
    assert_eq!(outbox_rows(&state, user).await, 1);
    assert_eq!(relay_b.retry_due_for(user).await, 0);

    // A's window closes: Android gets the finish, then the Live Update that
    // waited for it; the iPhone gets the finish.
    relay_a.flush(user).await;
    assert_eq!(
        fcm_states_for(&server, "held-finish-fcm-token").await,
        vec!["completed", "working"],
        "a late finish replaced the next turn's Live Update"
    );
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 1);
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_relay_with_no_sender_still_deletes_expired_alerts() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let android = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = android.user.id;
    register_phone(&state, &android, "senderless-fcm-token", "android").await;
    register_phone(&state, &iphone, &apns_device_token(), "ios").await;
    // Neither FCM nor APNs is set up.
    let senderless = Config::default();
    let relay = outbox_service(&state, &senderless, Duration::from_secs(5));
    relay
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Approval,
                Utc::now(),
                "senderless",
            ),
        )
        .await;
    relay.flush(user).await;
    assert_eq!(
        outbox_rows(&state, user).await,
        2,
        "the alert was not left for a relay that can send it"
    );

    // Nobody sent them, and they expired. The relay restarts, still with
    // no sender, and its first pass deletes them.
    sqlx::query(
        "UPDATE push_outbox SET expires_at = now() - interval '1 second' WHERE user_id = $1",
    )
    .bind(user)
    .execute(state.store.pool())
    .await
    .unwrap();
    drop(relay);
    let restarted = outbox_service(&state, &senderless, Duration::from_secs(5));
    assert_eq!(restarted.retry_due_for(user).await, 0);
    assert_eq!(
        outbox_rows(&state, user).await,
        0,
        "expired alerts stayed in Postgres on a relay with no sender"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_late_unregistered_answer_keeps_the_registration_made_since() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_unregistered().set_delay(Duration::from_millis(1_500)))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let user = phone.user.id;
    let token = format!("late-unregistered-{}", Uuid::now_v7());
    register_phone(&state, &phone, &token, "android").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let ask = |label: &str| {
        alert_activity(
            &ThreadId::new_uuid_v7(),
            AgentAlertState::Approval,
            Utc::now(),
            label,
        )
    };

    service.ingest(user, ask("late-one")).await;
    let sending = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.flush(user).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fcm_requests_for(&server, &token).await.len(), 1);
    // The phone registers again while FCM's answer is on its way.
    register_phone(&state, &phone, &token, "android").await;
    sending.await.expect("flush");
    assert!(
        state
            .store
            .push_device(user, &phone.device.id.to_string())
            .await
            .unwrap()
            .is_some(),
        "an answer about the old registration removed the newer one"
    );

    // The same answer about the registration as it stands removes it.
    service.ingest(user, ask("late-two")).await;
    service.flush(user).await;
    assert!(
        state
            .store
            .push_device(user, &phone.device.id.to_string())
            .await
            .unwrap()
            .is_none()
    );
}

/// Registers through the API, as an app does; `finished` is left out when
/// `None`, as by an app from before ADR-269.
async fn register_over_http(
    state: &AppState,
    phone: &Actor,
    token: &str,
    platform: &str,
    finished: Option<bool>,
) {
    let choices = match finished {
        Some(finished) => serde_json::json!({ "finished": finished }),
        None => serde_json::json!({}),
    };
    register_with(state, phone, token, platform, choices).await;
}

/// Registers through the API with `choices` added to the request.
async fn register_with(
    state: &AppState,
    phone: &Actor,
    token: &str,
    platform: &str,
    choices: serde_json::Value,
) {
    let mut body = serde_json::json!({
        "device_id": phone.device.id.to_string(),
        "token": token,
        "platform": platform,
        "package_name": "dev.spwnd.rein",
        "app_version": "1.1.0",
    });
    for (key, value) in choices.as_object().expect("choices") {
        body[key.as_str()] = value.clone();
    }
    let (status, answer) = send(
        state,
        request(Method::PUT, "/v1/push/devices", Some(phone), Some(body)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_phone_that_muted_finished_turns_still_gets_everything_else() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let muted = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let muted_iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let older = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = muted.user.id;
    let iphone_token = apns_device_token();
    register_over_http(&state, &muted, "muted-fcm-token", "android", Some(false)).await;
    register_over_http(&state, &muted_iphone, &iphone_token, "ios", Some(false)).await;
    register_over_http(&state, &older, "older-fcm-token", "android", None).await;
    for (phone, finished) in [(&muted, false), (&older, true)] {
        let (status, body) = send(
            &state,
            request(Method::GET, "/v1/push/status", Some(phone), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["finished"], finished, "{body}");
    }
    let service = outbox_service(&state, &config, Duration::from_secs(5));

    // One thread at a time: every state but the finish reaches every phone.
    let states = [
        AgentAlertState::Approval,
        AgentAlertState::Input,
        AgentAlertState::Limit,
        AgentAlertState::Failed,
        AgentAlertState::Completed,
    ];
    for state in states {
        service
            .ingest(
                user,
                alert_activity(&ThreadId::new_uuid_v7(), state, Utc::now(), state.as_str()),
            )
            .await;
        service.flush(user).await;
    }
    assert_eq!(
        fcm_states_for(&server, "older-fcm-token").await,
        ["approval", "input", "limit", "failed", "completed"]
    );
    assert_eq!(
        fcm_states_for(&server, "muted-fcm-token").await,
        ["approval", "input", "limit", "failed"]
    );
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 4);

    // A failure that lands with two finishes: the group for one phone, the
    // failure's own alert for the others.
    let failed = ThreadId::new_uuid_v7();
    for (thread, state, label) in [
        (
            &ThreadId::new_uuid_v7(),
            AgentAlertState::Completed,
            "mix-a",
        ),
        (&failed, AgentAlertState::Failed, "mix-b"),
        (
            &ThreadId::new_uuid_v7(),
            AgentAlertState::Completed,
            "mix-c",
        ),
    ] {
        service
            .ingest(user, alert_activity(thread, state, Utc::now(), label))
            .await;
    }
    service.flush(user).await;
    let group = fcm_requests_for(&server, "older-fcm-token").await;
    assert_eq!(group.last().unwrap()["message"]["data"]["count"], "3");
    let own = fcm_requests_for(&server, "muted-fcm-token").await;
    assert_eq!(own.len(), 5, "the grouped failure was muted with the group");
    let data = &own.last().unwrap()["message"]["data"];
    assert_eq!(data["count"], "1");
    assert_eq!(data["state"], "failed");
    assert_eq!(data["thread_id"], failed.to_string());
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 5);
    assert_eq!(outbox_rows(&state, user).await, 0);

    // The person turns them on again.
    register_over_http(&state, &muted, "muted-fcm-token", "android", Some(true)).await;
    service
        .ingest(
            user,
            alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Completed,
                Utc::now(),
                "on-again",
            ),
        )
        .await;
    service.flush(user).await;
    let states = fcm_states_for(&server, "muted-fcm-token").await;
    assert_eq!(states.last().map(String::as_str), Some("completed"));
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_finish_waiting_when_the_phone_mutes_them_is_never_sent() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // FCM turns the finish away, for longer than this test runs.
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "60"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let phone = actor(&state, ConnectDeviceKind::Mobile, None).await;
    let user = phone.user.id;
    register_phone(&state, &phone, "late-mute-fcm-token", "android").await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    // The finish is refused and waits; the failure queues behind it.
    for (state, label) in [
        (AgentAlertState::Completed, "waiting-finish"),
        (AgentAlertState::Failed, "waiting-failure"),
    ] {
        service
            .ingest(
                user,
                alert_activity(&ThreadId::new_uuid_v7(), state, Utc::now(), label),
            )
            .await;
        service.flush(user).await;
    }
    assert_eq!(outbox_rows(&state, user).await, 2);

    register_over_http(
        &state,
        &phone,
        "late-mute-fcm-token",
        "android",
        Some(false),
    )
    .await;
    make_due(&state, user).await;
    service.retry_due_for(user).await;
    assert_eq!(
        fcm_states_for(&server, "late-mute-fcm-token").await,
        ["completed", "failed"],
        "only the first, refused attempt carried the finish"
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

/// What FCM was sent for `token`, in order: a clear, or an alert's state.
async fn fcm_frames_for(server: &MockServer, token: &str) -> Vec<String> {
    fcm_requests_for(server, token)
        .await
        .iter()
        .map(|body| {
            let data = &body["message"]["data"];
            if data["rein_alert"] == "clear" {
                "clear".to_string()
            } else {
                data["state"].as_str().unwrap_or_default().to_string()
            }
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_muted_finish_clears_the_thread_only_on_a_build_that_handles_it() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(apns_path())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let subject = Uuid::now_v7().to_string();
    let clearing = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let older = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let iphone = push_actor(&state, ConnectDeviceKind::Mobile, &subject).await;
    let user = clearing.user.id;
    let iphone_token = apns_device_token();
    let muted = serde_json::json!({ "finished": false, "clears": true });
    register_with(
        &state,
        &clearing,
        "clearing-fcm-token",
        "android",
        muted.clone(),
    )
    .await;
    register_over_http(&state, &older, "older-fcm-token", "android", Some(false)).await;
    // An iPhone is never sent one, whatever it says.
    register_with(&state, &iphone, &iphone_token, "ios", muted).await;
    for (phone, clears) in [(&clearing, true), (&older, false), (&iphone, false)] {
        let (status, body) = send(
            &state,
            request(Method::GET, "/v1/push/status", Some(phone), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["clears"], clears, "{body}");
    }

    // A turn that asks, finishes, and starts again at once.
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let thread = ThreadId::new_uuid_v7();
    let start = Utc::now();
    let finished_at = start + chrono::Duration::milliseconds(20);
    for (state, at, label) in [
        (AgentAlertState::Working, start, "first"),
        (AgentAlertState::Completed, finished_at, "finish"),
        (
            AgentAlertState::Working,
            start + chrono::Duration::milliseconds(30),
            "second",
        ),
    ] {
        service
            .ingest(user, alert_activity(&thread, state, at, label))
            .await;
        if label == "first" {
            // Sent before the finish arrives, which would replace it.
            service.flush(user).await;
        }
    }
    service.flush(user).await;
    assert_eq!(
        fcm_frames_for(&server, "clearing-fcm-token").await,
        ["working", "clear", "working"]
    );
    assert_eq!(
        fcm_frames_for(&server, "older-fcm-token").await,
        ["working", "working"]
    );
    assert_eq!(apns_requests_for(&server, &iphone_token).await, 0);
    let sent = fcm_requests_for(&server, "clearing-fcm-token").await;
    assert_eq!(
        sent[1]["message"]["data"],
        serde_json::json!({
            "rein_alert": "clear",
            "thread_id": thread.to_string(),
            "at": finished_at.timestamp_micros().to_string(),
        })
    );
    // The phone orders the clear between the two turns by the same stamp.
    let at = |index: usize| -> i64 {
        sent[index]["message"]["data"]["at"]
            .as_str()
            .expect("at")
            .parse()
            .expect("microseconds")
    };
    assert!(at(0) < at(1) && at(1) < at(2));

    // Two finishes and a failure together: the failure's alert and one clear
    // per finished thread.
    for (state, label) in [
        (AgentAlertState::Completed, "group-a"),
        (AgentAlertState::Failed, "group-b"),
        (AgentAlertState::Completed, "group-c"),
    ] {
        service
            .ingest(
                user,
                alert_activity(&ThreadId::new_uuid_v7(), state, Utc::now(), label),
            )
            .await;
    }
    service.flush(user).await;
    assert_eq!(
        fcm_frames_for(&server, "clearing-fcm-token").await[3..],
        ["failed", "clear", "clear"]
    );
    assert_eq!(
        fcm_frames_for(&server, "older-fcm-token").await[2..],
        ["failed"]
    );
    assert_eq!(outbox_rows(&state, user).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_waiting_clear_follows_the_outbox_rules() {
    use rein_protocol::{AgentAlertState, ThreadId};

    let server = MockServer::start().await;
    fcm_token_ok(&server).await;
    // FCM turns each phone's first attempt away, for longer than this test runs.
    for token in [
        "retried-token",
        "downgraded-token",
        "late-token",
        "expired-token",
    ] {
        Mock::given(method("POST"))
            .and(fcm_send_path())
            .and(body_string_contains(token))
            .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "60"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(fcm_send_path())
        .respond_with(fcm_ok())
        .mount(&server)
        .await;
    let config = push_config(&server);
    let state = test_state().await;
    let service = outbox_service(&state, &config, Duration::from_secs(5));
    let muted = serde_json::json!({ "finished": false, "clears": true });
    // Each phone is its own account, so one's rows never wait for another's.
    let finish = |token: &'static str, choices: serde_json::Value| {
        let (state, service) = (&state, &service);
        async move {
            let phone = actor(state, ConnectDeviceKind::Mobile, None).await;
            register_with(state, &phone, token, "android", choices).await;
            let activity = alert_activity(
                &ThreadId::new_uuid_v7(),
                AgentAlertState::Completed,
                Utc::now(),
                token,
            );
            service.ingest(phone.user.id, activity).await;
            service.flush(phone.user.id).await;
            assert_eq!(outbox_rows(state, phone.user.id).await, 1, "{token}");
            phone
        }
    };

    // Refused, then taken on the next attempt.
    let retried = finish("retried-token", muted.clone()).await;
    make_due(&state, retried.user.id).await;
    service.retry_due_for(retried.user.id).await;
    assert_eq!(
        fcm_frames_for(&server, "retried-token").await,
        ["clear", "clear"]
    );

    // An older build registered while it waited: it would show the frame.
    let downgraded = finish("downgraded-token", muted.clone()).await;
    register_over_http(
        &state,
        &downgraded,
        "downgraded-token",
        "android",
        Some(false),
    )
    .await;
    make_due(&state, downgraded.user.id).await;
    service.retry_due_for(downgraded.user.id).await;
    assert_eq!(
        fcm_frames_for(&server, "downgraded-token").await,
        ["clear"],
        "only the attempt from before"
    );

    // A finish the phone muted while it waited goes as a clear.
    let late = finish("late-token", serde_json::json!({ "clears": true })).await;
    register_with(&state, &late, "late-token", "android", muted.clone()).await;
    make_due(&state, late.user.id).await;
    service.retry_due_for(late.user.id).await;
    assert_eq!(
        fcm_frames_for(&server, "late-token").await,
        ["completed", "clear"]
    );

    // Past the finish's expiry it is dropped unsent.
    let expired = finish("expired-token", muted).await;
    sqlx::query("UPDATE push_outbox SET expires_at = now() WHERE user_id = $1")
        .bind(expired.user.id)
        .execute(state.store.pool())
        .await
        .expect("expire the clear");
    make_due(&state, expired.user.id).await;
    service.retry_due_for(expired.user.id).await;
    assert_eq!(fcm_frames_for(&server, "expired-token").await, ["clear"]);

    for phone in [&retried, &downgraded, &late, &expired] {
        assert_eq!(outbox_rows(&state, phone.user.id).await, 0);
    }
}
