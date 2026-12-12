//! Postgres-backed MCP sync tests (ADR-136).
//!
//! Real daemons' sync (rein-mcp, each with its own hub, registry, secret
//! store and X25519 key) talk to the real router and schema. They prove that
//! rein-connect stores only ciphertext of secret values, hands packets only
//! to the same account's approved machines, gets a new machine its values
//! from one that holds them, and drops a revoked machine's packets with it.
//!
//! Ignored by default. Run it with `./scripts/test-connect.sh`, which starts
//! Postgres and sets `REIN_TEST_DATABASE_URL` (ADR-029).

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::Utc;
use ed25519_dalek::{Signer as _, SigningKey};
use http_body_util::BodyExt;
use rein_connect::api::{AppState, build_state, router};
use rein_connect::config::Config;
use rein_connect::crypto::{b64, random_b64, random_bytes};
use rein_connect::dpop::canonical_proof;
use rein_mcp::hub::McpHub;
use rein_mcp::registry::{RegistryStore, SqliteRegistry};
use rein_mcp::secrets::{MemorySecretStore, SecretStore};
use rein_mcp::sync::{McpSync, McpSyncApi, SyncAccount, SyncDevice, SyncError};
use rein_mcp::upstream::UpstreamLimits;
use rein_protocol::library_sync::LibrarySwitch;
use rein_protocol::{
    ConnectDeviceKind, ConnectMeResponse, HostId, McpEnabledMatrix, McpSealedPacket,
    McpSecretInput, McpServerInput, McpSyncPull, McpSyncPullResponse, McpSyncPush,
    McpSyncPushResponse, McpSyncState, McpTransportInput,
};
use tower::ServiceExt as _;
use uuid::Uuid;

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
    seed: [u8; 32],
    access: String,
}

async fn actor(state: &AppState, subject: &str, noise_public: [u8; 32], machine: &str) -> Actor {
    let seed: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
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
            Some(&format!("{subject}@example.test")),
            true,
            Some("MCP Tester"),
            None,
            serde_json::json!({"sub": subject}),
            rein_connect::store::NewDevice {
                kind: ConnectDeviceKind::Daemon,
                name: machine.to_string(),
                proof_public_key: proof,
                noise_static_public_key: Some(noise_public.to_vec()),
                platform: Some("linux".to_string()),
                machine_name: Some(machine.to_string()),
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
        seed,
        access: issued.tokens.access_token,
    }
}

fn request(
    method: Method,
    path: &str,
    actor: &Actor,
    body: Option<Vec<u8>>,
    revision: Option<i64>,
) -> Request<Body> {
    let timestamp = Utc::now().timestamp();
    let nonce = random_b64(16);
    let signature = SigningKey::from_bytes(&actor.seed)
        .sign(canonical_proof(method.as_str(), path, timestamp, &nonce).as_bytes())
        .to_bytes();
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {}", actor.access))
        .header("x-rein-proof", b64(&signature))
        .header("x-rein-timestamp", timestamp.to_string())
        .header("x-rein-nonce", nonce);
    if let Some(revision) = revision {
        builder = builder.header(
            rein_protocol::LIBRARY_SYNC_REVISION_HEADER,
            revision.to_string(),
        );
    }
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn send(state: &AppState, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, value)
}

/// A daemon's MCP sync API over the real router.
struct TestApi {
    state: AppState,
    actor: Actor,
    /// The next push's answer is lost after the relay took it.
    lose_answer: std::sync::atomic::AtomicBool,
    /// The server id of every entry this machine pushed.
    pushed: std::sync::Mutex<Vec<String>>,
}

impl TestApi {
    fn session(&self) -> String {
        format!("session {}", self.actor.device_id)
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        revision: Option<i64>,
    ) -> Result<T, SyncError> {
        let (status, body) = send(
            &self.state,
            request(method, path, &self.actor, body, revision),
        )
        .await;
        if status == StatusCode::FORBIDDEN && body["code"] == rein_protocol::LIBRARY_SYNC_OFF {
            return Err(SyncError::Off);
        }
        if status != StatusCode::OK {
            return Err(SyncError::Failed(format!("{status}: {body}")));
        }
        serde_json::from_value(body).map_err(|error| SyncError::Failed(error.to_string()))
    }
}

#[async_trait]
impl McpSyncApi for TestApi {
    fn session(&self) -> Option<String> {
        Some(TestApi::session(self))
    }

    fn account(&self, _session: &str) -> Option<SyncAccount> {
        Some(SyncAccount {
            user_id: self.actor.user_id.to_string(),
            device_id: self.actor.device_id.to_string(),
        })
    }

    async fn devices(&self, _session: &str) -> Result<Vec<SyncDevice>, SyncError> {
        let me: ConnectMeResponse = self.call(Method::GET, "/v1/me", None, None).await?;
        Ok(rein_mcp::sync::sync_devices(me))
    }

    async fn library_sync(&self, _session: &str) -> Result<LibrarySwitch, SyncError> {
        let switch: rein_protocol::LibrarySyncResponse = self
            .call(Method::GET, "/v1/me/library-sync", None, None)
            .await?;
        Ok(LibrarySwitch {
            on: switch.library_sync,
            revision: Some(switch.revision),
        })
    }

    async fn push(
        &self,
        _session: &str,
        request: McpSyncPush,
        revision: Option<i64>,
    ) -> Result<McpSyncPushResponse, SyncError> {
        self.pushed
            .lock()
            .unwrap()
            .extend(request.entries.iter().map(|entry| entry.server_id.clone()));
        let answer = self
            .call(
                Method::POST,
                "/v1/mcp/sync/push",
                Some(serde_json::to_vec(&request).unwrap()),
                revision,
            )
            .await?;
        if self
            .lose_answer
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(SyncError::Failed("the connection dropped".into()));
        }
        Ok(answer)
    }

    async fn pull(
        &self,
        _session: &str,
        request: McpSyncPull,
    ) -> Result<McpSyncPullResponse, SyncError> {
        self.call(
            Method::POST,
            "/v1/mcp/sync/pull",
            Some(serde_json::to_vec(&request).unwrap()),
            None,
        )
        .await
    }
}

struct Machine {
    _dir: tempfile::TempDir,
    /// This machine's X25519 public key.
    public: [u8; 32],
    registry: Arc<SqliteRegistry>,
    hub: Arc<McpHub>,
    secrets: Arc<MemorySecretStore>,
    sync: Arc<McpSync>,
    api: Arc<TestApi>,
}

async fn machine(state: &AppState, subject: &str, name: &str) -> Machine {
    let secret: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
    let actor = actor(state, subject, rein_mcp::seal::public_key(&secret), name).await;
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(
        SqliteRegistry::open(dir.path().join("mcp.db"))
            .await
            .unwrap(),
    );
    let secrets = Arc::new(MemorySecretStore::new());
    let hub = Arc::new(
        McpHub::open(
            HostId::new(format!("host_{name}")),
            Arc::clone(&registry) as Arc<dyn RegistryStore>,
            Arc::clone(&secrets) as Arc<dyn SecretStore>,
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    let api = Arc::new(TestApi {
        state: state.clone(),
        actor,
        lose_answer: std::sync::atomic::AtomicBool::new(false),
        pushed: std::sync::Mutex::new(Vec::new()),
    });
    let sync = McpSync::open(
        Arc::clone(&hub),
        &registry,
        Some(Arc::clone(&api) as Arc<dyn McpSyncApi>),
        secret,
    )
    .await
    .unwrap();
    Machine {
        _dir: dir,
        public: rein_mcp::seal::public_key(&secret),
        registry,
        hub,
        secrets,
        sync,
        api,
    }
}

/// The machine's daemon comes back with a new X25519 key (a reinstall that
/// kept its device), registered with rein-connect as daemons do.
async fn rekey(state: &AppState, machine: &mut Machine) {
    let secret: [u8; 32] = random_bytes(32).as_slice().try_into().unwrap();
    machine.public = rein_mcp::seal::public_key(&secret);
    state
        .store
        .set_device_noise_key(machine.api.actor.device_id, &machine.public)
        .await
        .unwrap();
    machine.sync = McpSync::open(
        Arc::clone(&machine.hub),
        &machine.registry,
        Some(Arc::clone(&machine.api) as Arc<dyn McpSyncApi>),
        secret,
    )
    .await
    .unwrap();
}

// Built at runtime: the repository holds no secret-shaped literal.
fn token(tag: &str) -> String {
    format!("tok-{tag}-{}", "z4".repeat(14))
}

fn server(name: &str, value: String) -> McpServerInput {
    McpServerInput {
        name: name.into(),
        transport: McpTransportInput::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "server".into()],
            cwd: None,
            env: vec![McpSecretInput {
                name: "TOKEN".into(),
                value: Some(value),
            }],
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    }
}

async fn value_of(machine: &Machine, name: &str) -> Option<String> {
    let record = machine.hub.registry().get(name).await.unwrap()?;
    let id = record.transport.secrets().first()?.secret_id.clone();
    machine.secrets.get(&id).unwrap()
}

/// The person confirms `who` on `on`, comparing its fingerprint.
async fn confirm(on: &Machine, who: &Machine) {
    on.hub
        .handle_request(rein_protocol::McpRequest::ConfirmSyncMachine {
            device_id: who.api.actor.device_id.to_string(),
            fingerprint: rein_protocol::mcp_sync::fingerprint(&who.public),
            send: true,
        })
        .await
        .unwrap();
}

/// Makes every machine trust every other one, as the person confirming
/// them would. Machines trust only themselves until then.
async fn trust_all(machines: &[&Machine]) {
    for on in machines {
        for who in machines {
            if on.api.actor.device_id != who.api.actor.device_id {
                confirm(on, who).await;
            }
        }
    }
}

/// The person accepts `confirmer` on `new`, which `confirmer` confirmed
/// (review round 7: confirmation on both sides): `new` hears of it and asks,
/// the person accepts, and `new` says at once that it opens `confirmer`'s
/// packets; rein-connect wakes `confirmer`, which sees the need and seals
/// for it with the sync that wakes (until then `new` opens nobody's).
async fn accepts(new: &Machine, confirmer: &Machine) {
    new.sync.sync_now().await;
    confirm(new, confirmer).await;
    new.sync.sync_now().await;
    confirmer.sync.sync_now().await;
    confirmer.sync.sync_now().await;
}

async fn pool() -> sqlx::PgPool {
    sqlx::PgPool::connect(&database_url()).await.unwrap()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn values_reach_only_the_accounts_machines_and_only_as_ciphertext() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    let stranger = machine(&state, &format!("other-{}", Uuid::now_v7()), "theirs").await;
    trust_all(&[&a, &b]).await;

    a.hub.upsert(server("github", token("a"))).await.unwrap();
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    let status = b.sync.sync_now().await;
    assert_eq!(status.state, McpSyncState::Synced, "{status:?}");
    assert_eq!(value_of(&b, "github").await, Some(token("a")));

    // Nothing rein-connect stores holds the value.
    let pool = pool().await;
    let user = a.api.actor.user_id;
    let rows: Vec<(Vec<u8>,)> =
        sqlx::query_as("SELECT ciphertext FROM mcp_sync_entries WHERE user_id = $1")
            .bind(user)
            .fetch_all(&pool)
            .await
            .unwrap();
    let packets: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT recipient_device_id, sealed FROM mcp_sync_packets WHERE user_id = $1",
    )
    .bind(user)
    .fetch_all(&pool)
    .await
    .unwrap();
    let needle = token("a").into_bytes();
    for bytes in rows
        .iter()
        .map(|row| &row.0)
        .chain(packets.iter().map(|row| &row.1))
    {
        assert!(!bytes.windows(needle.len()).any(|window| window == needle));
    }
    // Sealed for the other machine only.
    let recipients: Vec<Uuid> = packets.iter().map(|row| row.0).collect();
    assert_eq!(recipients, vec![b.api.actor.device_id]);

    // Another account sees none of it, and a packet addressed to its
    // machine is not stored.
    assert_eq!(stranger.sync.sync_now().await.waiting, 0);
    assert!(stranger.hub.registry().list().await.unwrap().is_empty());
    let entry_revision: (i64, String, String, String) = sqlx::query_as(
        "SELECT revision, version, server_id, edit_id FROM mcp_sync_entries WHERE user_id = $1",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    let switch: rein_protocol::LibrarySyncResponse = a
        .api
        .call(Method::GET, "/v1/me/library-sync", None, None)
        .await
        .unwrap();
    let answer: McpSyncPushResponse = a
        .api
        .call(
            Method::POST,
            "/v1/mcp/sync/push",
            Some(
                serde_json::to_vec(&McpSyncPush {
                    confirmations: Vec::new(),
                    entries: Vec::new(),
                    packets: vec![McpSealedPacket {
                        server_id: entry_revision.2,
                        revision: entry_revision.0,
                        version: entry_revision.1,
                        edit_id: entry_revision.3,
                        recipient_device_id: stranger.api.actor.device_id.to_string(),
                        recipient_key: None,
                        sender_device_id: String::new(),
                        sender_key: None,
                        sealed: "AAAA".into(),
                    }],
                })
                .unwrap(),
            ),
            Some(switch.revision),
        )
        .await
        .unwrap();
    assert_eq!(answer.packets_stored, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_new_machine_gets_its_values_resealed_and_a_revoked_one_loses_them() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    a.hub.upsert(server("linear", token("lin"))).await.unwrap();
    a.sync.sync_now().await;

    let c = machine(&state, &subject, "new-laptop").await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 1);
    assert!(status.awaiting_confirmation);
    assert!(c.hub.registry().get("linear").await.unwrap().is_none());

    // A learns C lacks it and asks; nothing is sealed for C until the
    // person confirms C on A.
    let status = a.sync.sync_now().await;
    assert_eq!(status.confirm.len(), 1, "{status:?}");
    assert_eq!(
        status.confirm[0].fingerprint,
        rein_protocol::mcp_sync::fingerprint(&c.public)
    );
    assert_eq!(c.sync.sync_now().await.waiting, 1);
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    accepts(&c, &a).await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 0, "{status:?}");
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));

    // Revoking C deletes what was sealed for it, in the same transaction.
    let pool = pool().await;
    let count = |device: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_sync_packets WHERE recipient_device_id = $1",
            )
            .bind(device)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(count(c.api.actor.device_id).await, 1);
    state
        .store
        .revoke_device(c.api.actor.user_id, c.api.actor.device_id)
        .await
        .unwrap();
    assert_eq!(count(c.api.actor.device_id).await, 0);

    // The switch off: a push is refused before anything is stored.
    state
        .store
        .set_library_sync(a.api.actor.user_id, false)
        .await
        .unwrap();
    a.hub.upsert(server("linear", token("two"))).await.unwrap();
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Off);
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM mcp_sync_entries WHERE user_id = $1")
            .bind(a.api.actor.user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(revision, 1, "nothing stored while off");
}

/// ADR-136 rule 3 (review round 5): rein-connect keeps a packet for a
/// machine only from a machine it opens packets from, and counts the machine
/// as lacking the values until one of those sealed them. A and C confirm
/// each other; B confirms C too, but C did not confirm B. B rotates:
/// its packet for C is not kept, so the need stays, A seals it again, and C
/// gets the token from A. Before, B's packet, which C cannot open, met the
/// need and C waited for good.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_packet_a_machine_does_not_open_never_stands_in_for_one_it_does() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "studio").await;
    trust_all(&[&a, &b]).await;
    b.hub.upsert(server("github", token("one"))).await.unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    let c = machine(&state, &subject, "new-laptop").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    confirm(&a, &c).await;
    confirm(&b, &c).await;
    a.sync.sync_now().await;
    accepts(&c, &a).await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("one")));

    b.hub.upsert(server("github", token("two"))).await.unwrap();
    b.sync.sync_now().await;
    let pool = pool().await;
    let from_b: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_sync_packets
          WHERE recipient_device_id = $1 AND sender_device_id = $2",
    )
    .bind(c.api.actor.device_id)
    .bind(b.api.actor.device_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(from_b, 0, "C does not open B's packets");
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(
        value_of(&c, "github").await,
        Some(token("two")),
        "{status:?}"
    );
    assert_eq!(status.waiting, 0);
}

/// A daemon socket of `actor`'s on the relay, to see the notices it gets.
async fn socket(state: &AppState, actor: &Actor) -> rein_connect::relay::outbox::Outbox {
    let (tx, rx) = rein_connect::relay::outbox(1 << 20, 64);
    state
        .relay
        .register(rein_connect::relay::Peer {
            device_id: actor.device_id,
            connection_id: Uuid::now_v7(),
            announces_hello: false,
            user_id: actor.user_id,
            machine_id: None,
            kind: "daemon".to_string(),
            tx,
            connected_at: Utc::now(),
        })
        .await;
    rx
}

/// Review round 6 (GPT P1, DeepSeek P2): whose packets a machine opens is
/// exact. A new machine C that said it opens nobody's (nobody confirmed it
/// yet) gets nothing kept for it; A and B confirm C, B first to push, and
/// B's packet never stands in for A's: the person accepts A on C, C says so
/// at once, rein-connect wakes A (the other machines) right then, and A
/// seals for C.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn an_empty_receive_list_opens_nobody_and_a_new_one_wakes_the_others() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "studio").await;
    trust_all(&[&a, &b]).await;
    b.hub.upsert(server("github", token("one"))).await.unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    let c = machine(&state, &subject, "new-laptop").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    confirm(&b, &c).await;
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    let pool = pool().await;
    let packets_for_c = |sender: Uuid| {
        let pool = pool.clone();
        let recipient = c.api.actor.device_id;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_sync_packets
                  WHERE recipient_device_id = $1 AND sender_device_id = $2",
            )
            .bind(recipient)
            .bind(sender)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        packets_for_c(b.api.actor.device_id).await,
        0,
        "C opens nobody's yet"
    );

    // The person accepts A on C, and C says it opens A's: A hears of it at
    // once.
    let mut a_socket = socket(&state, &a.api.actor).await;
    c.sync.sync_now().await;
    assert_eq!(
        packets_for_c(b.api.actor.device_id).await,
        0,
        "statements alone open nothing"
    );
    while a_socket.try_recv().is_ok() {}
    confirm(&c, &a).await;
    c.sync.sync_now().await;
    let notice = tokio::time::timeout(std::time::Duration::from_secs(3), a_socket.recv())
        .await
        .ok()
        .flatten();
    assert!(
        matches!(
            notice,
            Some(rein_protocol::RelayServerEvent::SyncChanged {
                kind: rein_protocol::LibrarySyncKind::Mcp,
                ..
            })
        ),
        "A was not woken: {notice:?}"
    );
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(
        value_of(&c, "github").await,
        Some(token("one")),
        "{status:?}"
    );
    assert_eq!(packets_for_c(a.api.actor.device_id).await, 1, "from A");
    assert_eq!(packets_for_c(b.api.actor.device_id).await, 0);
}

/// Review round 6 (GPT P1): packets follow keys. A packet sealed to a key
/// its machine no longer has never counts as delivered: B changes its key
/// before it pulls the packet A sealed to its old one, so B lacks the values
/// again, A asks the person about B's new key, and once it is confirmed the
/// values reach B under it.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_packet_sealed_to_an_old_key_never_counts_and_the_new_key_gets_the_values() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let mut b = machine(&state, &subject, "studio").await;
    trust_all(&[&a, &b]).await;
    a.hub.upsert(server("github", token("one"))).await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("one")));

    // A rotates: sealed to B's key. B changes its key before it pulls.
    a.hub.upsert(server("github", token("two"))).await.unwrap();
    a.sync.sync_now().await;
    rekey(&state, &mut b).await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.waiting, 1, "{status:?}");
    assert_eq!(value_of(&b, "github").await, Some(token("one")));

    // B lacks it again: A, which confirmed B's old key, asks about the new.
    let status = a.sync.sync_now().await;
    let fingerprint = rein_protocol::mcp_sync::fingerprint(&b.public);
    assert!(
        status
            .confirm
            .iter()
            .any(|ask| ask.device_id == b.api.actor.device_id.to_string()
                && ask.fingerprint == fingerprint),
        "{status:?}"
    );
    confirm(&a, &b).await;
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(
        value_of(&b, "github").await,
        Some(token("two")),
        "{status:?}"
    );
    assert_eq!(status.waiting, 0);
}

/// Review round 7 (GPT P1): the key a packet was sealed with travels end to
/// end. A rotates and its packet for B is stored; then A's key changes
/// before B pulls. rein-connect neither serves that packet nor counts it as
/// B's values. A packet sealed with A's old key that arrives after the
/// change (it was on its way) is not stored, so it can never be recorded
/// under the new key and stand in for one B can open; one naming no key is
/// not stored either.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_packet_sealed_with_a_senders_old_key_is_never_served_or_counted() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let mut a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "studio").await;
    trust_all(&[&a, &b]).await;
    a.hub.upsert(server("github", token("one"))).await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    a.hub.upsert(server("github", token("two"))).await.unwrap();
    a.sync.sync_now().await;
    let old_key = b64(&a.public);
    let server_id = a.hub.registry().get("github").await.unwrap().unwrap().id;
    rekey(&state, &mut a).await;

    // B's pull: the packet sealed with A's old key is not served, and B
    // still lacks the values.
    let pull: rein_protocol::McpSyncPullResponse = b
        .api
        .call(
            Method::POST,
            "/v1/mcp/sync/pull",
            Some(
                serde_json::to_vec(&rein_protocol::McpSyncPull {
                    since: None,
                    waiting: vec![server_id.clone()],
                    edits: Vec::new(),
                    opens_from: Some(vec![a.api.actor.device_id.to_string()]),
                })
                .unwrap(),
            ),
            None,
        )
        .await
        .unwrap();
    assert!(pull.packets.is_empty(), "{:?}", pull.packets);
    let b_id = b.api.actor.device_id.to_string();
    assert!(
        pull.needs
            .iter()
            .any(|need| need.server_id == server_id && need.recipient_device_id == b_id),
        "{:?}",
        pull.needs
    );

    // A packet sealed with the old key arrives now: not stored. One with
    // the key A has now is (its bytes are A's business; the relay cannot
    // read them).
    let pool = pool().await;
    let (revision, version, edit_id): (i64, String, String) = sqlx::query_as(
        "SELECT revision, version, edit_id FROM mcp_sync_entries
          WHERE user_id = $1 AND server_id = $2",
    )
    .bind(a.api.actor.user_id)
    .bind(&server_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let switch: rein_protocol::LibrarySyncResponse = a
        .api
        .call(Method::GET, "/v1/me/library-sync", None, None)
        .await
        .unwrap();
    let push = |sender_key: Option<String>| {
        serde_json::to_vec(&McpSyncPush {
            confirmations: Vec::new(),
            entries: Vec::new(),
            packets: vec![McpSealedPacket {
                server_id: server_id.clone(),
                revision,
                version: version.clone(),
                edit_id: edit_id.clone(),
                recipient_device_id: b_id.clone(),
                recipient_key: Some(b64(&b.public)),
                sender_device_id: String::new(),
                sender_key,
                sealed: "AAAA".into(),
            }],
        })
        .unwrap()
    };
    for stale in [Some(old_key), None] {
        let answer: McpSyncPushResponse = a
            .api
            .call(
                Method::POST,
                "/v1/mcp/sync/push",
                Some(push(stale.clone())),
                Some(switch.revision),
            )
            .await
            .unwrap();
        assert_eq!(answer.packets_stored, 0, "{stale:?}");
    }
    let answer: McpSyncPushResponse = a
        .api
        .call(
            Method::POST,
            "/v1/mcp/sync/push",
            Some(push(Some(b64(&a.public)))),
            Some(switch.revision),
        )
        .await
        .unwrap();
    assert_eq!(answer.packets_stored, 1);
}

/// Rule 7 (ADR-136): an MCP push without the switch revision it was
/// prepared under is refused, and every write of a push commits together:
/// a switch change racing it never leaves a stored definition behind a push
/// the daemon was told failed.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_push_needs_the_switch_revision_and_commits_whole() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;

    let entry = |server_id: &str| {
        let definition = rein_protocol::McpSyncDefinition {
            name: server_id.to_owned(),
            transport: rein_protocol::McpTransportView::Stdio {
                command: "npx".into(),
                args: Vec::new(),
                cwd: None,
                env_keys: Vec::new(),
            },
            tags: Vec::new(),
            enabled: McpEnabledMatrix::default(),
        };
        rein_protocol::McpSyncEntry {
            server_id: server_id.to_owned(),
            name: server_id.to_owned(),
            revision: 1,
            version: rein_protocol::McpSyncDefinition::version_of(server_id, Some(&definition)),
            edit_id: format!("edit-{server_id}"),
            definition: Some(definition),
            deleted: false,
            updated_at: Utc::now(),
            updated_by: None,
        }
    };
    let body = |entry: &rein_protocol::McpSyncEntry| {
        serde_json::to_vec(&McpSyncPush {
            confirmations: Vec::new(),
            entries: vec![entry.clone()],
            // Many packets: an answer that wrote them one transaction at a
            // time had many points for the switch to move between.
            packets: (0..24)
                .map(|_| McpSealedPacket {
                    server_id: entry.server_id.clone(),
                    revision: entry.revision,
                    version: entry.version.clone(),
                    edit_id: entry.edit_id.clone(),
                    recipient_device_id: b.api.actor.device_id.to_string(),
                    recipient_key: None,
                    sender_device_id: String::new(),
                    sender_key: None,
                    sealed: "AAAA".into(),
                })
                .collect(),
        })
        .unwrap()
    };

    // No revision: refused before anything is read or stored.
    let first = entry("srv_norev");
    let (status, answer) = send(
        &state,
        request(
            Method::POST,
            "/v1/mcp/sync/push",
            &a.api.actor,
            Some(body(&first)),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "library_sync_revision_required");
    let pool = pool().await;
    let user = a.api.actor.user_id;
    let stored = |server_id: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_sync_entries WHERE user_id = $1 AND server_id = $2",
            )
            .bind(user)
            .bind(server_id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(stored(first.server_id.clone()).await, 0);

    // A switch write landing in the middle of a push. The recipient's device
    // row is held so the push stops at its first packet with its definition
    // already decided; the switch write then queues behind the push, and
    // the row is let go. Written one transaction per write, the definition
    // committed, the switch moved, the next packet was refused and the
    // daemon was told the whole push failed. In one transaction the push
    // either commits whole before the switch moves, or not at all.
    let switch: rein_protocol::LibrarySyncResponse = a
        .api
        .call(Method::GET, "/v1/me/library-sync", None, None)
        .await
        .unwrap();
    let raced = entry("srv_raced");
    let mut hold = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM devices WHERE id = $1 FOR UPDATE")
        .bind(b.api.actor.device_id)
        .execute(&mut *hold)
        .await
        .unwrap();
    let push = tokio::spawn({
        let state = state.clone();
        let request = request(
            Method::POST,
            "/v1/mcp/sync/push",
            &a.api.actor,
            Some(body(&raced)),
            Some(switch.revision),
        );
        async move { send(&state, request).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let flip = tokio::spawn({
        let state = state.clone();
        async move { state.store.set_library_sync(user, false).await.unwrap() }
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    hold.rollback().await.unwrap();
    let (status, answer) = push.await.unwrap();
    flip.await.unwrap();
    let rows = stored(raced.server_id.clone()).await;
    if status == StatusCode::OK {
        assert_eq!(rows, 1, "answered stored, nothing stored: {answer}");
    } else {
        assert_eq!(
            rows, 0,
            "answered refused ({status} {answer}), yet a definition was stored"
        );
    }
}

/// Rule 6 (ADR-136): revoking the machine that sealed a packet deletes it
/// with the revocation, so the recipient's need comes back and another
/// machine that holds the values seals them again.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn revoking_a_sender_gets_its_recipients_values_from_another_holder() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    let c = machine(&state, &subject, "tower").await;
    trust_all(&[&a, &b, &c]).await;

    a.hub.upsert(server("github", token("a"))).await.unwrap();
    a.sync.sync_now().await;
    // C opens its packet; B has not synced yet.
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("a")));

    let pool = pool().await;
    let from_a: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mcp_sync_packets WHERE sender_device_id = $1")
            .bind(a.api.actor.device_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(from_a > 0);
    state
        .store
        .revoke_device(a.api.actor.user_id, a.api.actor.device_id)
        .await
        .unwrap();
    let from_a: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mcp_sync_packets WHERE sender_device_id = $1")
            .bind(a.api.actor.device_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(from_a, 0, "the revoked machine's packets went with it");

    // B now lacks the values: C, which holds them, seals them for B.
    let status = b.sync.sync_now().await;
    assert_eq!(status.waiting, 1, "{status:?}");
    c.sync.sync_now().await;
    c.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.waiting, 0, "{status:?}");
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
}

/// Rule 2 (ADR-136) on the real relay: two machines rotate one token at
/// once. Same definition, two edits: the relay stores one, refuses the other
/// as stale and keeps only packets of the edit it stored, so all three
/// machines end with the same token.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_token_only_edits_are_two_edits_on_the_relay() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    let c = machine(&state, &subject, "tower").await;
    trust_all(&[&a, &b, &c]).await;
    a.hub.upsert(server("github", token("one"))).await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("one")));

    b.hub.upsert(server("github", token("b"))).await.unwrap();
    c.hub.upsert(server("github", token("c"))).await.unwrap();
    b.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
        c.sync.sync_now().await;
    }
    for machine in [&a, &b, &c] {
        assert_eq!(value_of(machine, "github").await, Some(token("b")));
    }
    let pool = pool().await;
    let user = a.api.actor.user_id;
    let edits: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT p.edit_id FROM mcp_sync_packets p
           JOIN mcp_sync_entries e USING (user_id, server_id)
          WHERE p.user_id = $1 AND p.revision = e.revision",
    )
    .bind(user)
    .fetch_all(&pool)
    .await
    .unwrap();
    let stored: String =
        sqlx::query_scalar("SELECT edit_id FROM mcp_sync_entries WHERE user_id = $1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(edits, vec![(stored,)]);

    // A removal travels sealed like a definition (rule 3): the relay keeps a
    // packet for it per machine, and each machine removes the server.
    a.hub.remove("github").await.unwrap();
    a.sync.sync_now().await;
    let tombstone_packets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_sync_packets p
           JOIN mcp_sync_entries e USING (user_id, server_id)
          WHERE p.user_id = $1 AND e.deleted AND p.revision = e.revision",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tombstone_packets, 2);
    b.sync.sync_now().await;
    c.sync.sync_now().await;
    assert!(b.hub.registry().get("github").await.unwrap().is_none());
    assert!(c.hub.registry().get("github").await.unwrap().is_none());
}

/// A device still waiting for approval (ADR-121) is not one of the
/// account's machines for MCP sync: it is never listed to sync, so it is
/// never asked about or sealed to, and the relay refuses its pulls. Once
/// approved and confirmed, it gets its values; revoking it drops every
/// statement to, from or about it with its packets.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_device_waiting_for_approval_is_never_sealed_to() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    a.hub.upsert(server("github", token("a"))).await.unwrap();
    a.sync.sync_now().await;
    state
        .store
        .set_require_device_approval(a.api.actor.user_id, true)
        .await
        .unwrap();
    let c = machine(&state, &subject, "new-laptop").await;
    let listed = a.api.devices("").await.unwrap();
    assert!(
        listed
            .iter()
            .all(|device| device.device_id != c.api.actor.device_id.to_string()),
        "a waiting device is not listed for sync"
    );
    let status = a.sync.sync_now().await;
    assert!(status.confirm.is_empty(), "{status:?}");
    assert!(c.sync.sync_now().await.state != McpSyncState::Synced);

    // Approved, it is listed; confirmed, it gets the value.
    state
        .store
        .approve_waiting_device(a.api.actor.user_id, c.api.actor.device_id)
        .await
        .unwrap();
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    accepts(&c, &a).await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("a")));

    let pool = pool().await;
    let statements = |device: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_sync_confirmations
                  WHERE recipient_device_id = $1 OR sender_device_id = $1",
            )
            .bind(device)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(statements(c.api.actor.device_id).await > 0);
    state
        .store
        .revoke_device(c.api.actor.user_id, c.api.actor.device_id)
        .await
        .unwrap();
    assert_eq!(statements(c.api.actor.device_id).await, 0);
}

/// Review round 2: a pull's cursor never moves past a definition it left
/// out. A push commits after the pull read the definitions and before it
/// read the packets (the definitions are out of the answer, the push's
/// packet would be in it); the answer's cursor still stops short of both,
/// so the next pull brings the definition.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_push_between_a_pulls_reads_is_never_skipped() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    trust_all(&[&a, &b]).await;
    a.hub.upsert(server("github", token("a"))).await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;

    let user = b.api.actor.user_id;
    let device = b.api.actor.device_id;
    let pull = |since: Option<String>| McpSyncPull {
        since,
        ..McpSyncPull::default()
    };
    let first = rein_connect::mcp_sync::pull_as(&state, user, device, pull(None), async {})
        .await
        .unwrap();
    a.hub.upsert(server("linear", token("l"))).await.unwrap();
    let raced =
        rein_connect::mcp_sync::pull_as(&state, user, device, pull(first.etag.clone()), async {
            a.sync.sync_now().await;
        })
        .await
        .unwrap();
    let next =
        rein_connect::mcp_sync::pull_as(&state, user, device, pull(raced.etag.clone()), async {})
            .await
            .unwrap();
    let linear = raced
        .entries
        .iter()
        .chain(&next.entries)
        .find(|entry| entry.name == "linear");
    let Some(linear) = linear else {
        panic!(
            "the definition was skipped: {:?} then {:?}",
            raced.entries, next.entries
        );
    };
    // Its packet comes with it, in the same answer or the next.
    assert!(
        raced
            .packets
            .iter()
            .chain(&next.packets)
            .any(|packet| packet.server_id == linear.server_id)
    );
    // And the daemon ends with it.
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "linear").await, Some(token("l")));
}

/// A definition of `server_id` at `revision` as edit `edit_id`, pushed raw.
fn raw_entry(server_id: &str, revision: i64, edit_id: &str) -> rein_protocol::McpSyncEntry {
    let definition = rein_protocol::McpSyncDefinition {
        name: server_id.to_owned(),
        transport: rein_protocol::McpTransportView::Stdio {
            command: "npx".into(),
            args: Vec::new(),
            cwd: None,
            env_keys: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    };
    rein_protocol::McpSyncEntry {
        server_id: server_id.to_owned(),
        name: server_id.to_owned(),
        revision,
        version: rein_protocol::McpSyncDefinition::version_of(server_id, Some(&definition)),
        edit_id: edit_id.to_owned(),
        definition: Some(definition),
        deleted: false,
        updated_at: Utc::now(),
        updated_by: None,
    }
}

/// A push of `entries` with one packet each for `recipient`.
fn raw_push(entries: &[rein_protocol::McpSyncEntry], recipient: Uuid) -> Vec<u8> {
    serde_json::to_vec(&McpSyncPush {
        confirmations: Vec::new(),
        entries: entries.to_vec(),
        packets: entries
            .iter()
            .map(|entry| McpSealedPacket {
                server_id: entry.server_id.clone(),
                revision: entry.revision,
                version: entry.version.clone(),
                edit_id: entry.edit_id.clone(),
                recipient_device_id: recipient.to_string(),
                recipient_key: None,
                sender_device_id: String::new(),
                sender_key: None,
                sealed: "AAAA".into(),
            })
            .collect(),
    })
    .unwrap()
}

/// Waits until some backend other than `except` is blocked by `blocker`.
async fn blocked_by(pool: &sqlx::PgPool, blocker: i32, except: &[i32]) -> i32 {
    for _ in 0..400 {
        let waiting: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity
              WHERE $1 = ANY(pg_blocking_pids(pid)) AND NOT (pid = ANY($2))
              LIMIT 1",
        )
        .bind(blocker)
        .bind(except)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(pid) = waiting {
            return pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("nothing was blocked by backend {blocker}");
}

/// Review round 3: two first pushes of one server overlap (a push that
/// timed out and is still running on the relay, and the change made after
/// it). The first stops inside its transaction after deciding its definition
/// (the recipient's device row is held); the second arrives while it is
/// there. Before the account's push lock, the second read "no row" and was
/// accepted as revision 1 as well, overwriting the first, while machines that
/// had the first ignored the second at the same revision. Now the second
/// waits for the first and is refused as stale.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn two_first_pushes_of_one_server_are_never_both_revision_one() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    let switch: rein_protocol::LibrarySyncResponse = a
        .api
        .call(Method::GET, "/v1/me/library-sync", None, None)
        .await
        .unwrap();
    let pool = pool().await;
    let recipient = b.api.actor.device_id;

    let mut hold = pool.acquire().await.unwrap();
    let hold_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    sqlx::query("BEGIN").execute(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM devices WHERE id = $1 FOR UPDATE")
        .bind(recipient)
        .execute(&mut *hold)
        .await
        .unwrap();
    let push = |edit: &str| {
        let state = state.clone();
        let request = request(
            Method::POST,
            "/v1/mcp/sync/push",
            &a.api.actor,
            Some(raw_push(&[raw_entry("srv_first", 1, edit)], recipient)),
            Some(switch.revision),
        );
        tokio::spawn(async move { send(&state, request).await })
    };
    let first = push("edit-first");
    let first_pid = blocked_by(&pool, hold_pid, &[]).await;
    let second = push("edit-second");
    blocked_by(&pool, first_pid, &[hold_pid]).await;
    sqlx::query("ROLLBACK").execute(&mut *hold).await.unwrap();

    let mut accepted = Vec::new();
    for push in [first, second] {
        let (status, answer) = push.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{answer}");
        let answer: McpSyncPushResponse = serde_json::from_value(answer).unwrap();
        let ack = &answer.acks[0];
        if ack.accepted {
            accepted.push(ack.edit_id.clone());
        } else {
            assert_eq!(ack.refusal, Some(rein_protocol::McpSyncRefusal::Stale));
            assert_eq!(ack.stored_revision, Some(1));
        }
    }
    assert_eq!(accepted, vec!["edit-first".to_owned()]);
    let stored: String = sqlx::query_scalar(
        "SELECT edit_id FROM mcp_sync_entries WHERE user_id = $1 AND server_id = 'srv_first'",
    )
    .bind(a.api.actor.user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, "edit-first");
}

/// Review round 3: rein-connect records what it decided for every edit, and
/// a pull can ask. An accepted edit is answered with its revision even after
/// the server moved on; a refused one stays refused; and an edit it never
/// saw is refused when asked, so a push of it that lands afterwards (a
/// request still running when its machine gave up) is refused as well.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn every_edit_is_decided_once_and_a_pull_can_ask_what_became_of_it() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    let switch: rein_protocol::LibrarySyncResponse = a
        .api
        .call(Method::GET, "/v1/me/library-sync", None, None)
        .await
        .unwrap();
    let recipient = b.api.actor.device_id;
    let push = |entry: rein_protocol::McpSyncEntry| {
        let api = Arc::clone(&a.api);
        async move {
            let answer: McpSyncPushResponse = api
                .call(
                    Method::POST,
                    "/v1/mcp/sync/push",
                    Some(raw_push(&[entry], recipient)),
                    Some(switch.revision),
                )
                .await
                .unwrap();
            answer.acks[0].clone()
        }
    };
    assert!(push(raw_entry("srv_asked", 1, "one")).await.accepted);
    assert!(push(raw_entry("srv_asked", 2, "two")).await.accepted);
    let stale = push(raw_entry("srv_asked", 2, "rival")).await;
    assert!(!stale.accepted);

    let ask = |edits: &[(&str, &str)]| McpSyncPull {
        since: None,
        waiting: Vec::new(),
        edits: edits
            .iter()
            .map(|(server_id, edit_id)| rein_protocol::McpEditQuery {
                server_id: (*server_id).to_owned(),
                edit_id: (*edit_id).to_owned(),
            })
            .collect(),
        opens_from: None,
    };
    let user = a.api.actor.user_id;
    let device = a.api.actor.device_id;
    let answer = rein_connect::mcp_sync::pull_as(
        &state,
        user,
        device,
        ask(&[
            ("srv_asked", "one"),
            ("srv_asked", "rival"),
            ("srv_late", "late"),
        ]),
        async {},
    )
    .await
    .unwrap();
    let of = |edit: &str| {
        answer
            .edits
            .iter()
            .find(|decision| decision.edit_id == edit)
            .cloned()
            .unwrap()
    };
    assert!(of("one").accepted);
    assert_eq!(of("one").revision, Some(1));
    assert!(!of("rival").accepted);
    assert!(!of("late").accepted, "never seen: refused when asked");

    // The push of the edit asked about lands now: refused, nothing stored.
    let late = push(raw_entry("srv_late", 1, "late")).await;
    assert!(!late.accepted);
    let pool = pool().await;
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_sync_entries WHERE user_id = $1 AND server_id = 'srv_late'",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 0);
    // The rival stays refused, even at a revision that would be newer.
    assert!(!push(raw_entry("srv_asked", 3, "rival")).await.accepted);
}

/// Review round 4: a refusal is replayed with its reason. B pushes its own
/// "github" while A's is synced; rein-connect refuses it because the name is
/// taken, and the answer is lost. B retries the same edit and gets the same
/// answer, name taken by A's server, so it keeps a same-name conflict for the
/// person and holds its server back, rather than a "changed elsewhere"
/// conflict (a stale refusal) after which it pushed its never-synced server
/// again.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_retried_name_conflict_gets_the_same_answer() {
    let state = test_state().await;
    let subject = format!("mcp-{}", Uuid::now_v7());
    let a = machine(&state, &subject, "desk").await;
    let b = machine(&state, &subject, "laptop").await;
    a.hub.upsert(server("github", token("a"))).await.unwrap();
    a.sync.sync_now().await;
    b.hub.upsert(server("github", token("b"))).await.unwrap();
    let b_id = b.hub.registry().get("github").await.unwrap().unwrap().id;
    b.api
        .lose_answer
        .store(true, std::sync::atomic::Ordering::SeqCst);
    b.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    assert_eq!(
        status.conflicts[0].kind,
        rein_protocol::McpSyncConflictKind::SameName,
        "{status:?}"
    );
    let pushes = |api: &TestApi| {
        api.pushed
            .lock()
            .unwrap()
            .iter()
            .filter(|server| **server == b_id)
            .count()
    };
    let before = pushes(&b.api);
    for _ in 0..2 {
        b.sync.sync_now().await;
    }
    assert_eq!(pushes(&b.api), before, "held back, not pushed again");
    assert_eq!(value_of(&b, "github").await, Some(token("b")));
}
