//! Postgres-backed vault relay tests (ADR-248).
//!
//! Real daemons' vault keys and records (rein-vault: the account vault key,
//! record sealing, trusted wraps and the typed client) against the real
//! router and schema. They prove the genesis and epoch claims have one
//! winner, pushes are ordered per record by compare-and-swap and are
//! idempotent, a delete and an edit of one record share one slot, pulls page
//! through everything once, limits hold, keys reach only machines the person
//! confirmed, and a revoke deletes the machine's wraps.
//!
//! Ignored by default. Run it with `./scripts/test-connect.sh`, which starts
//! Postgres and sets `REIN_TEST_DATABASE_URL` (ADR-029).

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use chrono::Utc;
use ed25519_dalek::{Signer as _, SigningKey};
use http_body_util::BodyExt;
use rein_connect::api::{AppState, build_state, router};
use rein_connect::config::Config;
use rein_connect::crypto::{b64, random_b64, random_bytes};
use rein_connect::dpop::canonical_proof;
use rein_protocol::ConnectDeviceKind;
use rein_protocol::vault_sync::{
    VAULT_MAX_PADDED, VAULT_PAD, VAULT_TAG_LEN, VaultEpochChange, VaultKind, VaultPushOutcome,
    VaultRecord, VaultRefusal, VaultWrap,
};
use rein_vault::client::{
    ClientError, Method, VaultClient, VaultRequest, VaultResponse, VaultTransport,
};
use rein_vault::keys::{ClaimOutcome, claim_genesis, receive_keys, rotate, share_keys};
use rein_vault::keystore::{MemoryVaultKeyStore, VaultKeyStore};
use rein_vault::{LocalMachine, TrustedPeers, VaultKeyRing};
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
    config.rate_limits.per_ip_per_minute = 100_000;
    config.rate_limits.auth_per_minute = 10_000;
    build_state(config).await.expect("build relay state")
}

/// One device of an account, signed in through the store.
struct Device {
    state: AppState,
    user_id: Uuid,
    device_id: Uuid,
    seed: [u8; 32],
    access: String,
    /// The X25519 secret (its Noise key) for a daemon.
    noise: [u8; 32],
    user_text: String,
    id_text: String,
}

async fn device(state: &AppState, subject: &str, kind: ConnectDeviceKind, name: &str) -> Device {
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
    Device {
        state: state.clone(),
        user_id: user.id,
        device_id: row.id,
        seed,
        access: issued.tokens.access_token,
        noise,
        user_text: user.id.to_string(),
        id_text: row.id.to_string(),
    }
}

async fn daemon(state: &AppState, subject: &str, name: &str) -> Device {
    device(state, subject, ConnectDeviceKind::Daemon, name).await
}

impl Device {
    fn user(&self) -> String {
        self.user_text.clone()
    }

    fn id(&self) -> String {
        self.id_text.clone()
    }

    fn me(&self) -> LocalMachine<'_> {
        LocalMachine {
            user_id: &self.user_text,
            device_id: &self.id_text,
            secret: &self.noise,
        }
    }

    fn public(&self) -> [u8; 32] {
        rein_mcp::seal::public_key(&self.noise)
    }
}

#[async_trait]
impl VaultTransport for Device {
    async fn send(&self, request: VaultRequest) -> Result<VaultResponse, ClientError> {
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
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Ok(VaultResponse {
            status,
            body: body.to_vec(),
        })
    }
}

fn client(device: &Device) -> VaultClient<&Device> {
    VaultClient::new(device)
}

#[async_trait]
impl VaultTransport for &Device {
    async fn send(&self, request: VaultRequest) -> Result<VaultResponse, ClientError> {
        (*self).send(request).await
    }
}

/// The machines a daemon's person confirmed, with the keys they compared.
struct Peers(HashMap<String, [u8; 32]>);

impl Peers {
    fn of(devices: &[&Device]) -> Self {
        Self(
            devices
                .iter()
                .map(|device| (device.id(), device.public()))
                .collect(),
        )
    }
}

impl TrustedPeers for Peers {
    fn confirmed_key(&self, device_id: &str) -> Option<[u8; 32]> {
        self.0.get(device_id).copied()
    }
}

/// Turns vault sync on from an app of the account; returns the revision.
async fn switch_on(state: &AppState, subject: &str) -> i64 {
    let app = device(state, subject, ConnectDeviceKind::Desktop, "app").await;
    set_switch(&app, true).await
}

async fn set_switch(app: &Device, on: bool) -> i64 {
    let response = app
        .send(VaultRequest {
            method: Method::Put,
            path: "/v1/vault/switch",
            body: Some(serde_json::to_vec(&serde_json::json!({ "vault_sync": on })).unwrap()),
            headers: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["vault_sync"], on);
    body["revision"].as_i64().unwrap()
}

/// A daemon with the account's key: claims genesis.
async fn genesis(device: &Device) -> (MemoryVaultKeyStore, VaultKeyRing) {
    let store = MemoryVaultKeyStore::default();
    assert_eq!(
        claim_genesis(&client(device), &store).await.unwrap(),
        ClaimOutcome::Won(1)
    );
    let ring = VaultKeyRing::new(store.load().unwrap().keys);
    (store, ring)
}

fn record(
    ring: &VaultKeyRing,
    device: &Device,
    logical: &str,
    base_rev: u64,
    deleted: bool,
    body: &str,
) -> VaultRecord {
    let rid = ring.index_key().unwrap().rid(VaultKind::Memory, logical);
    ring.seal_record(
        &device.user(),
        &device.id(),
        VaultKind::Memory,
        &rid,
        base_rev,
        &Uuid::now_v7().to_string(),
        deleted,
        body.as_bytes(),
    )
    .unwrap()
}

async fn push_one(device: &Device, revision: i64, record: &VaultRecord) -> VaultPushOutcome {
    let answer = client(device)
        .push(revision, vec![record.clone()])
        .await
        .unwrap();
    assert_eq!(answer.acks.len(), 1);
    answer.acks[0].outcome
}

async fn pool() -> sqlx::PgPool {
    sqlx::PgPool::connect(&database_url()).await.unwrap()
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn genesis_and_epoch_claims_each_have_one_winner() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let b = daemon(&state, &subject, "laptop").await;
    let (store_a, store_b) = (
        MemoryVaultKeyStore::default(),
        MemoryVaultKeyStore::default(),
    );
    let (client_a, client_b) = (client(&a), client(&b));

    // Two daemons make the account's first key at once: one wins, and the
    // loser discards its candidate before sealing anything (F5).
    let (one, two) = tokio::join!(
        claim_genesis(&client_a, &store_a),
        claim_genesis(&client_b, &store_b)
    );
    let outcomes = [one.unwrap(), two.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ClaimOutcome::Won(1))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert!(outcomes.contains(&ClaimOutcome::Lost(1)));
    let (winner, loser) = if outcomes[0] == ClaimOutcome::Won(1) {
        (&store_a, &store_b)
    } else {
        (&store_b, &store_a)
    };
    let held = winner.load().unwrap();
    assert_eq!(held.keys.len(), 1);
    assert!(held.pending.is_empty());
    let lost = loser.load().unwrap();
    assert!(lost.keys.is_empty() && lost.pending.is_empty());
    // A retry of the winning claim wins again; the account keeps one key.
    let key_id = held.keys[0].key_id_b64();
    let again = client_a.genesis(key_id.clone()).await.unwrap();
    assert!(again.won);
    assert_eq!((again.epoch, again.key_id.as_str()), (1, key_id.as_str()));

    // Two rotations from epoch 1 at once: one wins epoch 2.
    let (one, two) = tokio::join!(
        rotate(&client_a, &store_a, 1),
        rotate(&client_b, &store_b, 1)
    );
    let outcomes = [one.unwrap(), two.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ClaimOutcome::Won(2))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert!(outcomes.contains(&ClaimOutcome::Lost(2)));
    // Review round 1 (P1-1): the genesis winner's retry still wins epoch 1
    // after the rotation, and says which epoch is current.
    let again = client_a.genesis(key_id.clone()).await.unwrap();
    assert!(again.won);
    assert_eq!((again.epoch, again.current_epoch), (1, 2));
    assert_eq!(again.key_id, key_id);
    let other = client_a
        .genesis(rein_vault::VaultKey::generate(1).unwrap().key_id_b64())
        .await
        .unwrap();
    assert!(!other.won);
    assert_eq!(other.epoch, 2);
    // A late rotation from the old epoch learns the current one.
    let late = client_a
        .epoch(&VaultEpochChange {
            from: 1,
            to: 2,
            key_id: rein_vault::VaultKey::generate(2).unwrap().key_id_b64(),
        })
        .await
        .unwrap();
    assert!(!late.won);
    assert_eq!(late.epoch, 2);
    // A jump is refused.
    let jump = client_a
        .epoch(&VaultEpochChange {
            from: 2,
            to: 4,
            key_id: key_id.clone(),
        })
        .await;
    assert!(matches!(
        jump,
        Err(ClientError::Refused { status: 400, .. })
    ));
    let keys = client_a.wraps().await.unwrap().keys;
    assert_eq!(
        keys.iter().map(|key| key.epoch).collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn pushes_are_ordered_per_record_and_idempotent() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let b = daemon(&state, &subject, "laptop").await;
    let revision = switch_on(&state, &subject).await;
    let (_store, ring) = genesis(&a).await;
    // B holds the same key (shared by a wrap in the trust test below).
    let ring_b = ring.clone();

    // A create on base 0 is revision 1 at the next sequence.
    let create = record(&ring, &a, "mem_1", 0, false, "first");
    let accepted = push_one(&a, revision, &create).await;
    let VaultPushOutcome::Accepted { rev: 1, seq } = accepted else {
        panic!("{accepted:?}");
    };
    // The same create from B (another edit) is stale.
    let late = record(&ring_b, &b, "mem_1", 0, false, "also first");
    assert_eq!(
        push_one(&b, revision, &late).await,
        VaultPushOutcome::Stale { stored_rev: 1 }
    );
    // An edit pushed again gets the same answer, and nothing moves.
    assert_eq!(push_one(&a, revision, &create).await, accepted);
    let edit = record(&ring, &a, "mem_1", 1, false, "second");
    assert!(matches!(
        push_one(&a, revision, &edit).await,
        VaultPushOutcome::Accepted { rev: 2, seq: s } if s == seq + 1
    ));
    // B's refused edit, sent again, is still stale (at the revision now).
    // Stale edits take no row (review round 1), so the merged record may
    // reuse the edit id on the new base and goes in.
    assert_eq!(
        push_one(&b, revision, &late).await,
        VaultPushOutcome::Stale { stored_rev: 2 }
    );
    let merged = ring_b
        .seal_record(
            &b.user(),
            &b.id(),
            VaultKind::Memory,
            &late.rid,
            2,
            &late.edit_id,
            false,
            b"merged",
        )
        .unwrap();
    assert!(matches!(
        push_one(&b, revision, &merged).await,
        VaultPushOutcome::Accepted { rev: 3, .. }
    ));
    // A stale push on a record that does not exist answers 0 and keeps
    // nothing.
    let db = pool().await;
    let decisions = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM vault_edits WHERE user_id = $1")
            .bind(a.user_id)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let before = decisions().await;
    let nowhere = record(&ring, &a, "mem_nowhere", 5, false, "{}");
    assert_eq!(
        push_one(&a, revision, &nowhere).await,
        VaultPushOutcome::Stale { stored_rev: 0 }
    );
    assert_eq!(decisions().await, before);

    // A delete on the stored revision is accepted; an edit on the old base
    // is then stale (DL-51: one slot for both).
    let delete = record(&ring_b, &b, "mem_1", 3, true, "{\"deleted_by\":\"person\"}");
    assert!(matches!(
        push_one(&b, revision, &delete).await,
        VaultPushOutcome::Accepted { rev: 4, .. }
    ));
    let offline_edit = record(&ring, &a, "mem_1", 3, false, "edited offline");
    assert_eq!(
        push_one(&a, revision, &offline_edit).await,
        VaultPushOutcome::Stale { stored_rev: 4 }
    );
    // And the other order: an edit first, then a delete on the old base.
    let note = record(&ring, &a, "mem_2", 0, false, "note");
    push_one(&a, revision, &note).await;
    let edit = record(&ring_b, &b, "mem_2", 1, false, "note, edited");
    assert!(matches!(
        push_one(&b, revision, &edit).await,
        VaultPushOutcome::Accepted { rev: 2, .. }
    ));
    let late_delete = record(&ring, &a, "mem_2", 1, true, "{}");
    assert_eq!(
        push_one(&a, revision, &late_delete).await,
        VaultPushOutcome::Stale { stored_rev: 2 }
    );

    // The pulled tombstone opens, bound to its slot; the relay never held
    // the text.
    let pulled = client(&b).pull(0, None).await.unwrap();
    let tombstone = pulled
        .records
        .iter()
        .find(|stored| stored.rid == delete.rid)
        .unwrap();
    assert!(tombstone.deleted);
    assert_eq!(tombstone.rev, 4);
    assert_eq!(
        ring_b.open_record(&b.user(), tombstone).unwrap(),
        b"{\"deleted_by\":\"person\"}"
    );
    let rows: Vec<(Vec<u8>,)> =
        sqlx::query_as("SELECT ciphertext FROM vault_records WHERE user_id = $1")
            .bind(a.user_id)
            .fetch_all(&pool().await)
            .await
            .unwrap();
    let needle = b"note, edited";
    assert!(
        rows.iter()
            .all(|(bytes,)| !bytes.windows(needle.len()).any(|window| window == needle))
    );

    // A record that names another author is refused whole.
    let forged = record(&ring, &a, "mem_3", 0, false, "x");
    assert!(matches!(
        client(&b).push(revision, vec![forged]).await,
        Err(ClientError::Refused { status: 400, .. })
    ));

    // After a rotation, a record sealed under the old epoch is refused and
    // not decided: sealed again under the new key, the same edit goes in.
    let store_a = MemoryVaultKeyStore::default();
    store_a
        .save(&rein_vault::StoredKeys {
            keys: ring.keys().cloned().collect(),
            ..rein_vault::StoredKeys::default()
        })
        .unwrap();
    assert_eq!(
        rotate(&client(&a), &store_a, 1).await.unwrap(),
        ClaimOutcome::Won(2)
    );
    let old = record(&ring, &a, "mem_4", 0, false, "old key");
    assert_eq!(
        push_one(&a, revision, &old).await,
        VaultPushOutcome::Refused {
            reason: VaultRefusal::OldEpoch,
            epoch: Some(2)
        }
    );
    let ring2 = VaultKeyRing::new(store_a.load().unwrap().keys);
    let resealed = ring2
        .seal_record(
            &a.user(),
            &a.id(),
            VaultKind::Memory,
            &old.rid,
            0,
            &old.edit_id,
            false,
            b"new key",
        )
        .unwrap();
    assert!(matches!(
        push_one(&a, revision, &resealed).await,
        VaultPushOutcome::Accepted { rev: 1, .. }
    ));
    // The epoch-1 record still opens after the rotation.
    let pulled = client(&a).pull(0, None).await.unwrap();
    let first = pulled
        .records
        .iter()
        .find(|stored| stored.rid == note.rid)
        .unwrap();
    assert_eq!(first.epoch, 1);
    assert_eq!(
        ring2.open_record(&a.user(), first).unwrap(),
        b"note, edited"
    );
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn pulls_page_through_everything_once_in_order() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let revision = switch_on(&state, &subject).await;
    let (_store, ring) = genesis(&a).await;
    let mut all = Vec::new();
    for batch in 0..3 {
        let records: Vec<VaultRecord> = (0..100)
            .map(|n| record(&ring, &a, &format!("mem_{batch}_{n}"), 0, false, "{}"))
            .collect();
        all.extend(records.iter().map(|record| record.rid.clone()));
        let answer = client(&a).push(revision, records).await.unwrap();
        assert!(
            answer
                .acks
                .iter()
                .all(|ack| matches!(ack.outcome, VaultPushOutcome::Accepted { rev: 1, .. }))
        );
    }
    // Two records change again: each comes once, at its new place.
    for logical in ["mem_0_0", "mem_1_7"] {
        let edit = record(&ring, &a, logical, 1, false, "{\"e\":1}");
        push_one(&a, revision, &edit).await;
    }

    let mut seen = Vec::new();
    let mut after = 0;
    let mut last_seq = 0;
    loop {
        let page = client(&a).pull(after, Some(70)).await.unwrap();
        assert!(page.records.len() <= 70);
        for stored in &page.records {
            assert!(stored.seq > last_seq, "sequence order");
            last_seq = stored.seq;
            seen.push((stored.rid.clone(), stored.rev));
        }
        after = page.next_seq;
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seen.len(), 300);
    let unique: HashSet<&String> = seen.iter().map(|(rid, _)| rid).collect();
    assert_eq!(unique.len(), 300);
    assert_eq!(unique, all.iter().collect::<HashSet<_>>());
    assert_eq!(seen.iter().filter(|(_, rev)| *rev == 2).count(), 2);
    assert_eq!(after, 302, "the cursor ends at the account's clock");
    let empty = client(&a).pull(after, None).await.unwrap();
    assert!(empty.records.is_empty() && !empty.has_more);
    assert_eq!(empty.next_seq, 302);

    // The retention sweep removes decisions older than 30 days and takes
    // them off the account's count.
    let db = pool().await;
    sqlx::query(
        "UPDATE vault_edits SET decided_at = now() - interval '31 days'
          WHERE user_id = $1 AND rev = 1",
    )
    .bind(a.user_id)
    .execute(&db)
    .await
    .unwrap();
    let swept = rein_connect::vault_sync::sweep_edits(
        &state.store,
        Utc::now() - chrono::Duration::days(30),
    )
    .await
    .unwrap();
    assert!(swept >= 300);
    let (rows, counted): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM vault_edits WHERE user_id = $1),
                (SELECT edit_decisions FROM vault_clock WHERE user_id = $1)",
    )
    .bind(a.user_id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((rows, counted), (2, 2));
}

/// A ciphertext-shaped record of `padded` plaintext bytes (not sealed: the
/// relay checks sizes only).
fn raw_record(device: &Device, rid_seed: usize, padded: usize) -> VaultRecord {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    VaultRecord {
        kind: VaultKind::Project,
        rid: format!("{rid_seed:0>22}"),
        base_rev: 0,
        edit_id: Uuid::now_v7().to_string(),
        epoch: 1,
        author_device: device.id(),
        deleted: false,
        nonce: engine.encode([0u8; 24]),
        ciphertext: engine.encode(vec![7u8; padded + VAULT_TAG_LEN]),
    }
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn push_limits_hold() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let revision = switch_on(&state, &subject).await;
    let (_store, ring) = genesis(&a).await;
    let refused = |result: Result<_, ClientError>, code: &str| match result {
        Err(ClientError::Refused { code: got, .. }) => assert_eq!(got, code),
        other => panic!("expected {code}, got {other:?}"),
    };

    // More than 256 records.
    let many: Vec<VaultRecord> = (0..257).map(|n| raw_record(&a, n, VAULT_PAD)).collect();
    refused(
        client(&a).push(revision, many).await,
        "vault_push_too_large",
    );
    // More than 4 MiB together (256 records of 16 KiB).
    let big: Vec<VaultRecord> = (0..256)
        .map(|n| raw_record(&a, n, VAULT_MAX_PADDED))
        .collect();
    refused(client(&a).push(revision, big).await, "vault_push_too_large");
    // One record over 16 KiB padded, or not padded at all.
    refused(
        client(&a)
            .push(
                revision,
                vec![raw_record(&a, 1, VAULT_MAX_PADDED + VAULT_PAD)],
            )
            .await,
        "vault_record_too_large",
    );
    refused(
        client(&a)
            .push(revision, vec![raw_record(&a, 1, 300)])
            .await,
        "vault_record_too_large",
    );
    // A record at exactly 16 KiB padded goes in.
    let largest = raw_record(&a, 2, VAULT_MAX_PADDED);
    assert!(matches!(
        push_one(&a, revision, &largest).await,
        VaultPushOutcome::Accepted { rev: 1, .. }
    ));

    // The live limit: a new live record is refused, not decided; a delete
    // still goes in (tombstones have their own, larger, limit).
    sqlx::query("UPDATE vault_clock SET live_records = 50000 WHERE user_id = $1")
        .bind(a.user_id)
        .execute(&pool().await)
        .await
        .unwrap();
    let over = record(&ring, &a, "mem_over", 0, false, "{}");
    assert_eq!(
        push_one(&a, revision, &over).await,
        VaultPushOutcome::Refused {
            reason: VaultRefusal::LiveLimit,
            epoch: None
        }
    );
    let tombstone = record(&ring, &a, "mem_gone", 0, true, "{}");
    assert!(matches!(
        push_one(&a, revision, &tombstone).await,
        VaultPushOutcome::Accepted { .. }
    ));
    sqlx::query("UPDATE vault_clock SET deleted_records = 250000 WHERE user_id = $1")
        .bind(a.user_id)
        .execute(&pool().await)
        .await
        .unwrap();
    let another = record(&ring, &a, "mem_gone_2", 0, true, "{}");
    assert_eq!(
        push_one(&a, revision, &another).await,
        VaultPushOutcome::Refused {
            reason: VaultRefusal::DeletedLimit,
            epoch: None
        }
    );

    // A delete holds at most 1 KiB padded (review round 1).
    let mut big_tombstone = raw_record(&a, 3, 1024 + VAULT_PAD);
    big_tombstone.deleted = true;
    refused(
        client(&a).push(revision, vec![big_tombstone]).await,
        "vault_record_too_large",
    );
    let mut small_tombstone = raw_record(&a, 4, 1024);
    small_tombstone.deleted = true;
    small_tombstone.kind = VaultKind::Prompt;
    sqlx::query("UPDATE vault_clock SET deleted_records = 0 WHERE user_id = $1")
        .bind(a.user_id)
        .execute(&pool().await)
        .await
        .unwrap();
    assert!(matches!(
        push_one(&a, revision, &small_tombstone).await,
        VaultPushOutcome::Accepted { .. }
    ));
    // At most 500,000 remembered accepted edits per account.
    sqlx::query("UPDATE vault_clock SET edit_decisions = 500000 WHERE user_id = $1")
        .bind(a.user_id)
        .execute(&pool().await)
        .await
        .unwrap();
    let busy = record(&ring, &a, "mem_busy", 0, true, "{}");
    assert_eq!(
        push_one(&a, revision, &busy).await,
        VaultPushOutcome::Refused {
            reason: VaultRefusal::EditLimit,
            epoch: None
        }
    );

    // 120 pushes per daemon per minute (this test made 11 so far).
    let mut limited = false;
    for _ in 0..120 {
        match client(&a).push(revision, Vec::new()).await {
            Ok(_) => {}
            Err(ClientError::Refused { status: 429, .. }) => {
                limited = true;
                break;
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    assert!(limited, "the push rate limit never applied");
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn keys_reach_only_confirmed_machines_and_a_revoke_deletes_wraps() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let b = daemon(&state, &subject, "laptop").await;
    let c = daemon(&state, &subject, "unconfirmed").await;
    let revision = switch_on(&state, &subject).await;
    let (store_a, ring_a) = genesis(&a).await;

    // Both other daemons lack the key.
    let needs = client(&a).wraps().await.unwrap().needs;
    let mut lacking: Vec<String> = needs.iter().map(|need| need.device_id.clone()).collect();
    lacking.sort();
    let mut expected = vec![b.id(), c.id()];
    expected.sort();
    assert_eq!(lacking, expected);

    // A's person confirmed B only: one wrap, for B.
    let a_trusts = Peers::of(&[&b]);
    assert_eq!(
        share_keys(&client(&a), &store_a, &a.me(), &a_trusts)
            .await
            .unwrap(),
        1
    );
    let needs = client(&a).wraps().await.unwrap().needs;
    assert_eq!(
        needs
            .iter()
            .map(|need| need.device_id.clone())
            .collect::<Vec<_>>(),
        vec![c.id()]
    );

    // B opens it only while its person confirmed A.
    let store_b = MemoryVaultKeyStore::default();
    let nobody = Peers(HashMap::new());
    assert!(
        receive_keys(&client(&b), &store_b, &b.me(), &nobody)
            .await
            .unwrap()
            .is_empty()
    );
    let b_trusts = Peers::of(&[&a]);
    assert_eq!(
        receive_keys(&client(&b), &store_b, &b.me(), &b_trusts)
            .await
            .unwrap(),
        vec![1]
    );
    let ring_b = VaultKeyRing::new(store_b.load().unwrap().keys);
    let note = record(&ring_a, &a, "mem_1", 0, false, "shared");
    push_one(&a, revision, &note).await;
    let pulled = client(&b).pull(0, None).await.unwrap();
    assert_eq!(
        ring_b.open_record(&b.user(), &pulled.records[0]).unwrap(),
        b"shared"
    );
    assert_eq!(
        ring_b.index_key().unwrap().rid(VaultKind::Memory, "mem_1"),
        note.rid
    );

    // C sees no wrap, and the relay drops a wrap no machine could open.
    let store_c = MemoryVaultKeyStore::default();
    assert!(
        receive_keys(&client(&c), &store_c, &c.me(), &Peers::of(&[&a]))
            .await
            .unwrap()
            .is_empty()
    );
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bogus = |recipient: &Device, recipient_key: [u8; 32], sender_key: [u8; 32]| VaultWrap {
        epoch: 1,
        recipient_device_id: recipient.id(),
        sender_device_id: None,
        recipient_key: engine.encode(recipient_key),
        sender_key: engine.encode(sender_key),
        packet: engine.encode([1u8; 81]),
    };
    let stored = client(&a)
        .put_wraps(vec![
            // Sealed to a key C does not have.
            bogus(&c, [9u8; 32], a.public()),
            // Naming a sender key A does not have.
            bogus(&c, c.public(), [9u8; 32]),
            // To itself.
            bogus(&a, a.public(), a.public()),
        ])
        .await
        .unwrap();
    assert_eq!(stored.stored, 0);

    // Revoking B deletes every wrap to or from it in the same transaction.
    let pool = pool().await;
    let count = |device: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM vault_key_wraps
                  WHERE recipient_device_id = $1 OR sender_device_id = $1",
            )
            .bind(device)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(count(b.device_id).await, 1);
    state
        .store
        .revoke_device(a.user_id, b.device_id)
        .await
        .unwrap();
    assert_eq!(count(b.device_id).await, 0);
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn the_switch_is_off_by_default_and_off_refuses_push_and_pull() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let app = device(&state, &subject, ConnectDeviceKind::Mobile, "phone").await;
    let (_store, ring) = genesis(&a).await;
    let switch = client(&a).switch().await.unwrap();
    assert!(!switch.vault_sync);

    let note = record(&ring, &a, "mem_1", 0, false, "{}");
    assert_eq!(
        client(&a).push(switch.revision, vec![note.clone()]).await,
        Err(ClientError::Off)
    );
    assert_eq!(client(&a).pull(0, None).await, Err(ClientError::Off));
    // A daemon cannot turn it; a phone can. A phone never pulls the vault.
    let response = a
        .send(VaultRequest {
            method: Method::Put,
            path: "/v1/vault/switch",
            body: Some(b"{\"vault_sync\":true}".to_vec()),
            headers: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 403);
    let on = set_switch(&app, true).await;
    assert!(matches!(
        client(&app).pull(0, None).await,
        Err(ClientError::Refused { status: 403, .. })
    ));
    // A push prepared under an older revision is refused.
    assert_eq!(
        client(&a).push(switch.revision, vec![note.clone()]).await,
        Err(ClientError::Off)
    );
    assert!(matches!(
        push_one(&a, on, &note).await,
        VaultPushOutcome::Accepted { rev: 1, .. }
    ));
    let off = set_switch(&app, false).await;
    let edit = record(&ring, &a, "mem_1", 1, false, "{}");
    assert_eq!(
        client(&a).push(off, vec![edit]).await,
        Err(ClientError::Off)
    );
    assert_eq!(client(&a).pull(0, None).await, Err(ClientError::Off));
}

/// Review round 1 (P1-2): when epoch 1's only holder is gone, a person's app
/// resets the vault; a daemon then claims a new genesis and seeds again.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_reset_forgets_the_vault_and_a_new_genesis_starts_over() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let b = daemon(&state, &subject, "laptop").await;
    let app = device(&state, &subject, ConnectDeviceKind::Desktop, "app").await;
    let revision = set_switch(&app, true).await;
    let (store_a, ring) = genesis(&a).await;
    share_keys(&client(&a), &store_a, &a.me(), &Peers::of(&[&b]))
        .await
        .unwrap();
    let note = record(&ring, &a, "mem_1", 0, false, "before");
    let VaultPushOutcome::Accepted { seq: old_seq, .. } = push_one(&a, revision, &note).await
    else {
        panic!("not accepted");
    };

    assert_eq!(
        reset(&a, "RESET").await.unwrap().status,
        403,
        "a daemon may not"
    );
    assert_eq!(
        reset(&app, "yes").await.unwrap().status,
        400,
        "the word is required"
    );
    let answer = reset(&app, "RESET").await.unwrap();
    assert_eq!(answer.status, 200);
    let after: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    let new_revision = after["revision"].as_i64().unwrap();
    assert!(new_revision > revision);
    assert_eq!(after["vault_sync"], true);

    // Keys, wraps and records are gone; a push prepared before is refused.
    let listed = client(&b).wraps().await.unwrap();
    assert!(listed.keys.is_empty() && listed.wraps.is_empty());
    assert_eq!(
        client(&a).push(revision, vec![note.clone()]).await,
        Err(ClientError::Off)
    );
    assert!(client(&a).pull(0, None).await.unwrap().records.is_empty());

    // B, which never held epoch 1, claims the new genesis and pushes on base 0.
    let (_store_b, ring_b) = genesis(&b).await;
    let again = record(&ring_b, &b, "mem_1", 0, false, "after");
    let VaultPushOutcome::Accepted { rev: 1, seq } = push_one(&b, new_revision, &again).await
    else {
        panic!("not accepted after the reset");
    };
    assert!(seq > old_seq, "sequences are never reused");
    // A's old keys are dropped once it sees the new epoch 1.
    let gained = receive_keys(&client(&a), &store_a, &a.me(), &Peers::of(&[&b]))
        .await
        .unwrap();
    assert!(gained.is_empty());
    assert!(store_a.load().unwrap().keys.is_empty());
}

async fn reset(device: &Device, confirm: &str) -> Result<VaultResponse, ClientError> {
    let body = serde_json::to_vec(&serde_json::json!({ "confirm": confirm })).unwrap();
    device
        .send(VaultRequest {
            method: Method::Post,
            path: "/v1/vault/reset",
            body: Some(body),
            headers: Vec::new(),
        })
        .await
}

// ----- final council round, area C ------------------------------------------

/// P0-1: the edit id and author are bound into a record's associated data
/// and served back in Postgres' spelling, so only that spelling is taken:
/// anything else would be stored and never open on another computer.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn ids_are_taken_only_in_their_canonical_spelling() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let revision = switch_on(&state, &subject).await;
    let (_store, ring) = genesis(&a).await;
    let rid = ring.index_key().unwrap().rid(VaultKind::Memory, "mem_1");
    let seal = |edit: String, author: String| {
        ring.seal_record(
            &a.user(),
            &author,
            VaultKind::Memory,
            &rid,
            0,
            &edit,
            false,
            b"{}",
        )
        .unwrap()
    };
    for (edit, author) in [
        (Uuid::now_v7().simple().to_string(), a.id()),
        (Uuid::now_v7().to_string().to_uppercase(), a.id()),
        (Uuid::now_v7().to_string(), a.device_id.simple().to_string()),
        (Uuid::now_v7().to_string(), a.id().to_uppercase()),
    ] {
        assert!(
            matches!(
                client(&a)
                    .push(revision, vec![seal(edit.clone(), author.clone())])
                    .await,
                Err(ClientError::Refused { status: 400, .. })
            ),
            "{edit} {author}"
        );
    }
    assert!(matches!(
        push_one(&a, revision, &seal(Uuid::now_v7().to_string(), a.id())).await,
        VaultPushOutcome::Accepted { rev: 1, .. }
    ));
}

/// Opus P1-1: a record stays readable after its author's device row is
/// deleted by the retention sweep (the author is AAD, not a relation).
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_record_opens_after_its_author_device_is_swept() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "old laptop").await;
    let b = daemon(&state, &subject, "new laptop").await;
    let revision = switch_on(&state, &subject).await;
    let (store_a, ring) = genesis(&a).await;
    share_keys(&client(&a), &store_a, &a.me(), &Peers::of(&[&b]))
        .await
        .unwrap();
    let store_b = MemoryVaultKeyStore::default();
    receive_keys(&client(&b), &store_b, &b.me(), &Peers::of(&[&a]))
        .await
        .unwrap();
    let ring_b = VaultKeyRing::new(store_b.load().unwrap().keys);
    let note = record(&ring, &a, "mem_1", 0, false, "written on the old laptop");
    push_one(&a, revision, &note).await;
    state
        .store
        .revoke_device(a.user_id, a.device_id)
        .await
        .unwrap();
    state
        .store
        .sweep_revoked_devices(Utc::now() + chrono::Duration::days(1))
        .await
        .unwrap();
    let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM devices WHERE id = $1")
        .bind(a.device_id)
        .fetch_one(&pool().await)
        .await
        .unwrap();
    assert_eq!(gone, 0, "the sweep deleted the device row");
    let pulled = client(&b).pull(0, None).await.unwrap();
    assert_eq!(pulled.records[0].author_device, a.id());
    assert_eq!(
        ring_b.open_record(&b.user(), &pulled.records[0]).unwrap(),
        b"written on the old laptop"
    );
}

/// P1-8: a revoke records that the account must move past the current
/// epoch: writes under it are refused until a daemon rotates, and the
/// rotation clears it. P1-10: needs are per sender.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (use ./scripts/test-connect.sh)"]
async fn a_revoke_forces_a_rotation_and_needs_are_per_sender() {
    let state = test_state().await;
    let subject = format!("vault-{}", Uuid::now_v7());
    let a = daemon(&state, &subject, "desk").await;
    let b = daemon(&state, &subject, "laptop").await;
    let c = daemon(&state, &subject, "tablet").await;
    let gone = daemon(&state, &subject, "lost").await;
    let revision = switch_on(&state, &subject).await;
    let (store_a, ring) = genesis(&a).await;

    // A wraps for B and C. B, holding the key, still lists C: no wrap from
    // B reached it, and C may not trust A.
    share_keys(&client(&a), &store_a, &a.me(), &Peers::of(&[&b, &c]))
        .await
        .unwrap();
    let store_b = MemoryVaultKeyStore::default();
    receive_keys(&client(&b), &store_b, &b.me(), &Peers::of(&[&a]))
        .await
        .unwrap();
    let needs = client(&b).wraps().await.unwrap().needs;
    assert!(
        needs.iter().any(|need| need.device_id == c.id()),
        "{needs:?}"
    );
    let needs = client(&a).wraps().await.unwrap().needs;
    assert!(
        !needs.iter().any(|need| need.device_id == c.id()),
        "{needs:?}"
    );

    // Nothing to rotate before a revoke.
    assert_eq!(client(&a).wraps().await.unwrap().rekey_from, None);
    state
        .store
        .revoke_device(gone.user_id, gone.device_id)
        .await
        .unwrap();
    assert_eq!(client(&a).wraps().await.unwrap().rekey_from, Some(1));
    let note = record(&ring, &a, "mem_1", 0, false, "under the old key");
    assert_eq!(
        push_one(&a, revision, &note).await,
        VaultPushOutcome::Refused {
            reason: VaultRefusal::OldEpoch,
            epoch: Some(1),
        }
    );
    assert_eq!(
        rotate(&client(&a), &store_a, 1).await.unwrap(),
        ClaimOutcome::Won(2)
    );
    assert_eq!(client(&a).wraps().await.unwrap().rekey_from, None);
    let ring = VaultKeyRing::new(store_a.load().unwrap().keys);
    let note = record(&ring, &a, "mem_1", 0, false, "under the new key");
    assert!(matches!(
        push_one(&a, revision, &note).await,
        VaultPushOutcome::Accepted { rev: 1, .. }
    ));
}
