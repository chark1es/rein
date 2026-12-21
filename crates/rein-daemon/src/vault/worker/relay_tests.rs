//! The vault task against the real rein-connect: its router, its Postgres
//! schema and its vault routes, in process (final council C).
//!
//! The worker's other tests use an in-process stand-in for the relay that
//! hands records back exactly as pushed. The real relay stores the edit id
//! and the author as Postgres UUIDs and serves them back in their canonical
//! spelling; both are bound into each record's associated data, so a
//! spelling mismatch made every record unreadable on every other computer
//! while the stand-in kept passing (final council C P0-1). Here two daemons
//! seal, push, pull and open every kind of record, a delete included,
//! through the shipping relay.
//!
//! Ignored by default because it needs Postgres. `./scripts/test-connect.sh`
//! starts one, sets `REIN_TEST_DATABASE_URL` and runs it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use chrono::Utc;
use ed25519_dalek::{Signer as _, SigningKey};
use rein_connect::api::{AppState, build_state, router};
use rein_connect::config::Config;
use rein_connect::crypto::{b64, random_b64, random_bytes};
use rein_connect::dpop::canonical_proof;
use rein_mcp::sync::SyncDevice;
use rein_mcp::sync_store::{SyncStore, Trust, TrustLevel};
use rein_memory::MemoryStore;
use rein_memory::layers::{LayerId, LayerStore};
use rein_memory::store::{Actor, NewMemory};
use rein_protocol::ConnectDeviceKind;
use rein_protocol::{MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus};
use rein_vault::VaultKeyStore;
use rein_vault::client::{ClientError, Method, VaultRequest, VaultResponse};
use rein_vault::keystore::MemoryVaultKeyStore;
use tower::ServiceExt as _;

use super::*;
use crate::vault::{KeyStores, VaultAccount, VaultApi};

const CONNECT_URL: &str = "http://localhost:8787";

fn database_url() -> String {
    rein_protocol::legacy::env_var("REIN_TEST_DATABASE_URL").expect(
        "REIN_TEST_DATABASE_URL must be set; run ./scripts/test-connect.sh instead of cargo test directly",
    )
}

async fn connect_state() -> AppState {
    let mut config = Config {
        public_base_url: CONNECT_URL.to_string(),
        database_url: database_url(),
        kek: random_b64(32),
        signing_key: Some(random_b64(32)),
        allow_insecure: true,
        ..Config::default()
    };
    config.rate_limits.per_ip_per_minute = 100_000;
    config.rate_limits.auth_per_minute = 10_000;
    build_state(config).await.expect("build relay state")
}

/// One signed-in device of the account, talking to the in-process relay
/// with its own proof key, as the daemon's Connect client does.
#[derive(Clone)]
struct Signed {
    state: AppState,
    user_id: String,
    device_id: String,
    seed: [u8; 32],
    access: String,
    noise: [u8; 32],
}

async fn sign_in(state: &AppState, subject: &str, kind: ConnectDeviceKind, name: &str) -> Signed {
    let seed: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
    let noise: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
    let proof = SigningKey::from_bytes(&seed)
        .verifying_key()
        .as_bytes()
        .to_vec();
    let daemon = kind == ConnectDeviceKind::Daemon;
    let (user, row) = state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Vault Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind,
                name: name.to_string(),
                proof_public_key: proof,
                noise_static_public_key: daemon
                    .then(|| rein_mcp::seal::public_key(&noise).to_vec()),
                platform: Some("linux".to_string()),
                machine_name: daemon.then(|| name.to_string()),
            },
        )
        .await
        .expect("complete login");
    let issued = state
        .store
        .issue_session(&state.keystore, &state.config, user.id, row.id, None, None)
        .await
        .expect("issue session");
    Signed {
        state: state.clone(),
        user_id: user.id.to_string(),
        device_id: row.id.to_string(),
        seed,
        access: issued.tokens.access_token,
        noise,
    }
}

impl Signed {
    async fn send(&self, request: VaultRequest) -> VaultResponse {
        let method = request.method.as_str();
        let timestamp = Utc::now().timestamp();
        let nonce = random_b64(16);
        let signature = SigningKey::from_bytes(&self.seed)
            .sign(canonical_proof(method, request.path, timestamp, &nonce).as_bytes())
            .to_bytes();
        let mut builder = Request::builder()
            .method(method)
            .uri(request.path)
            .header("authorization", format!("Bearer {}", self.access))
            .header("x-rein-proof", b64(&signature))
            .header("x-rein-timestamp", timestamp.to_string())
            .header("x-rein-nonce", nonce);
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        let body = match request.body {
            Some(body) => {
                builder = builder.header("content-type", "application/json");
                Body::from(body)
            }
            None => Body::empty(),
        };
        let response = router(self.state.clone())
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        VaultResponse {
            status,
            body: body.to_vec(),
        }
    }

    fn sync_device(&self, name: &str) -> SyncDevice {
        SyncDevice {
            device_id: self.device_id.clone(),
            name: name.to_owned(),
            noise_public: rein_mcp::seal::public_key(&self.noise),
        }
    }
}

/// The daemon's Connect client, over the real relay.
struct RelayApi {
    me: Signed,
    devices: Vec<SyncDevice>,
}

#[async_trait::async_trait]
impl VaultApi for RelayApi {
    fn session(&self) -> Option<String> {
        Some("session".into())
    }

    fn account(&self, _session: &str) -> Option<VaultAccount> {
        Some(VaultAccount {
            connect_url: CONNECT_URL.into(),
            user_id: self.me.user_id.clone(),
            device_id: self.me.device_id.clone(),
        })
    }

    async fn devices(&self, _session: &str) -> Result<Vec<SyncDevice>, String> {
        Ok(self.devices.clone())
    }

    async fn send(
        &self,
        _session: &str,
        request: VaultRequest,
    ) -> Result<VaultResponse, ClientError> {
        Ok(self.me.send(request).await)
    }
}

struct Computer {
    vault: Arc<VaultService>,
    store: MemoryStore,
    trust: SyncStore,
    signed: Signed,
}

async fn computer(signed: &Signed, devices: Vec<SyncDevice>) -> Computer {
    let store = MemoryStore::in_memory().await.unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let trust = SyncStore::open(pool.clone()).await.unwrap();
    sqlx::query("INSERT INTO mcp_sync_state (key, value) VALUES ('account', ?)")
        .bind(&signed.user_id)
        .execute(&pool)
        .await
        .unwrap();
    let keys: Arc<dyn VaultKeyStore> = Arc::new(MemoryVaultKeyStore::default());
    let key_stores: KeyStores = Arc::new(move |_account: &str| Arc::clone(&keys));
    let vault = VaultService::new(
        store.clone(),
        Arc::new(RelayApi {
            me: signed.clone(),
            devices,
        }),
        signed.noise,
        key_stores,
        Arc::new(|| true),
        Some(pool),
    );
    Computer {
        vault,
        store,
        trust,
        signed: signed.clone(),
    }
}

/// `from`'s person confirmed `to`, with the key `to` shows.
async fn confirm(from: &Computer, to: &Computer) {
    from.trust
        .put_trust(&Trust {
            device_id: to.signed.device_id.clone(),
            key: base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                rein_mcp::seal::public_key(&to.signed.noise),
            ),
            level: TrustLevel::Confirmed,
            told: None,
        })
        .await
        .unwrap();
}

fn person_note(title: &str, body: &str) -> NewMemory {
    NewMemory {
        kind: Some(MemoryKind::Preference),
        scope_kind: MemoryScopeKind::Global,
        scope_id: "global".into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: vec!["synced".into()],
        origin: MemoryOrigin::UserAuthored,
        status: MemoryStatus::Active,
        pinned: false,
        accepted: true,
        local_only: false,
        external_ctx: false,
        origin_model: None,
        proposal: None,
        source_harness: None,
        source_thread_id: None,
        source_turn_id: None,
        expires_at: None,
    }
}

async fn body_of(store: &MemoryStore, id: &rein_protocol::MemoryId) -> Option<String> {
    store
        .get(id, &rein_memory::Access::Everything)
        .await
        .unwrap()
        .map(|note| note.body)
}

/// Two computers seal, push, pull and open every kind of record (a note, a
/// project record, an instruction layer, an edit and a delete) through the
/// real rein-connect, both ways. Nothing is set aside as unreadable.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_daemons_sync_every_kind_through_the_real_relay() {
    let state = connect_state().await;
    let subject = format!("vault-e2e-{}", uuid::Uuid::now_v7());
    let a_signed = sign_in(&state, &subject, ConnectDeviceKind::Daemon, "desk").await;
    let b_signed = sign_in(&state, &subject, ConnectDeviceKind::Daemon, "laptop").await;
    let app = sign_in(&state, &subject, ConnectDeviceKind::Desktop, "app").await;
    let switched = app
        .send(VaultRequest {
            method: Method::Put,
            path: "/v1/vault/switch",
            body: Some(br#"{"vault_sync":true}"#.to_vec()),
            headers: Vec::new(),
        })
        .await;
    assert_eq!(
        switched.status,
        200,
        "{}",
        String::from_utf8_lossy(&switched.body)
    );
    let devices = vec![a_signed.sync_device("desk"), b_signed.sync_device("laptop")];
    let a = computer(&a_signed, devices.clone()).await;
    let b = computer(&b_signed, devices).await;
    confirm(&a, &b).await;
    confirm(&b, &a).await;

    // Every kind on A: two notes, a layer and a project record.
    let kept = a
        .store
        .insert(person_note("Editor", "Prefers Helix."), &Actor::User, "t")
        .await
        .unwrap();
    let doomed = a
        .store
        .insert(person_note("Shell", "Uses fish."), &Actor::User, "t")
        .await
        .unwrap();
    LayerStore::new(a.store.clone())
        .put(
            &LayerId::Global,
            "Answer in British English.",
            true,
            0,
            "person",
            Utc::now(),
        )
        .await
        .unwrap();
    let project = format!("git:{}", "a".repeat(40));
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, remotes_json, \
         created_at, updated_at) VALUES (?, 'rein', '[\"github.com/acme/rein\"]', ?, ?)",
    )
    .bind(&project)
    .bind("2026-12-01T00:00:00.000000Z")
    .bind("2026-12-01T00:00:00.000000Z")
    .execute(a.store.pool_for_tests())
    .await
    .unwrap();

    // A makes the key, wraps it for B and pushes; B opens all of it.
    assert_eq!(a.vault.sync_once().await, Round::Done);
    assert_eq!(b.vault.sync_once().await, Round::Done);
    assert_eq!(
        body_of(&b.store, &kept.id).await.as_deref(),
        Some("Prefers Helix.")
    );
    assert_eq!(
        body_of(&b.store, &doomed.id).await.as_deref(),
        Some("Uses fish.")
    );
    let layer = LayerStore::new(b.store.clone())
        .get(&LayerId::Global)
        .await
        .unwrap()
        .expect("the layer arrived");
    assert_eq!(layer.body, "Answer in British English.");
    let remotes: String =
        sqlx::query_scalar("SELECT remotes_json FROM memory_project_registry WHERE project_id = ?")
            .bind(&project)
            .fetch_one(b.store.pool_for_tests())
            .await
            .expect("the project record arrived");
    assert_eq!(remotes, "[\"github.com/acme/rein\"]");

    // A deletes one note; B edits the other. Both arrive the other way.
    a.store.delete(&doomed.id, &Actor::User).await.unwrap();
    b.store
        .update(
            &kept.id,
            rein_memory::store::Change {
                body: Some("Prefers Helix with the default keymap.".into()),
                ..rein_memory::store::Change::default()
            },
            &Actor::User,
            "t",
            None,
        )
        .await
        .unwrap();
    assert_eq!(a.vault.sync_once().await, Round::Done);
    assert_eq!(b.vault.sync_once().await, Round::Done);
    assert_eq!(a.vault.sync_once().await, Round::Done);
    assert_eq!(body_of(&b.store, &doomed.id).await, None);
    assert!(
        b.store
            .is_tombstoned(
                &rein_memory::model::content_hash("Shell", "Uses fish."),
                MemoryScopeKind::Global,
                "global",
            )
            .await
            .unwrap()
    );
    assert_eq!(
        body_of(&a.store, &kept.id).await.as_deref(),
        Some("Prefers Helix with the default keymap.")
    );

    // Nothing was set aside as unreadable, on either computer.
    for computer in [&a, &b] {
        let status = computer.vault.status().await;
        assert_eq!(status.unreadable, 0);
        assert_eq!(status.waiting, 0);
        assert!(status.quarantined.is_empty());
    }
    // rein-connect holds only ciphertext.
    let rows: Vec<(Vec<u8>,)> =
        sqlx::query_as("SELECT ciphertext FROM vault_records WHERE user_id = $1::uuid")
            .bind(&a_signed.user_id)
            .fetch_all(&sqlx::PgPool::connect(&database_url()).await.unwrap())
            .await
            .unwrap();
    assert_eq!(rows.len(), 4, "two notes, a layer and a project record");
    for (ciphertext,) in rows {
        assert!(!ciphertext.windows(5).any(|window| window == b"Helix"));
    }
}
