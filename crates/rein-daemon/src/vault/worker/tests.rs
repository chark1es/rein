//! The vault task end to end: real sealing and key wraps, against an
//! in-process rein-connect that keeps the vault routes' rules (CAS per
//! record, genesis, wraps addressed per daemon).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rein_mcp::sync::SyncDevice;
use rein_mcp::sync_store::{SyncStore, Trust, TrustLevel};
use rein_memory::MemoryStore;
use rein_memory::store::{Actor, NewMemory};
use rein_protocol::vault_sync::{
    VAULT_SYNC_OFF, VaultAck, VaultGenesis, VaultKeyClaim, VaultKeyInfo, VaultPull,
    VaultPullResponse, VaultPush, VaultPushOutcome, VaultPushResponse, VaultStoredRecord,
    VaultSwitchResponse, VaultWrap, VaultWrapNeed, VaultWrapsPut, VaultWrapsPutResponse,
    VaultWrapsResponse,
};
use rein_protocol::{MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus};
use rein_vault::VaultKeyStore;
use rein_vault::client::{ClientError, Method, VaultRequest, VaultResponse};
use rein_vault::keystore::MemoryVaultKeyStore;

use super::*;
use crate::vault::{KeyStores, VaultAccount, VaultApi};

#[derive(Default)]
struct Relay {
    on: bool,
    keys: BTreeMap<u32, (String, String)>,
    wraps: Vec<VaultWrap>,
    records: BTreeMap<(String, String), VaultStoredRecord>,
    seq: u64,
    stale: u32,
    devices: Vec<SyncDevice>,
}

fn json<T: serde::Serialize>(value: &T) -> VaultResponse {
    VaultResponse {
        status: 200,
        body: serde_json::to_vec(value).unwrap(),
    }
}

impl Relay {
    fn handle(&mut self, device: &str, request: VaultRequest) -> VaultResponse {
        let body = request.body.unwrap_or_default();
        if request.path == "/v1/vault/switch" {
            return json(&VaultSwitchResponse {
                vault_sync: self.on,
                revision: 1,
            });
        }
        if !self.on && matches!(request.path, "/v1/vault/push" | "/v1/vault/pull") {
            return VaultResponse {
                status: 403,
                body: serde_json::to_vec(&rein_protocol::ConnectErrorBody::new(
                    VAULT_SYNC_OFF,
                    "off",
                    None,
                ))
                .unwrap(),
            };
        }
        match (request.method, request.path) {
            (Method::Post, "/v1/vault/genesis") => {
                let genesis: VaultGenesis = serde_json::from_slice(&body).unwrap();
                let (key_id, _) = self
                    .keys
                    .entry(1)
                    .or_insert_with(|| (genesis.key_id.clone(), device.to_owned()))
                    .clone();
                json(&VaultKeyClaim {
                    won: key_id == genesis.key_id,
                    epoch: 1,
                    key_id,
                    current_epoch: self.keys.keys().copied().max().unwrap_or(1),
                    created_by: None,
                })
            }
            (Method::Get, "/v1/vault/wraps") => {
                let keys: Vec<VaultKeyInfo> = self
                    .keys
                    .iter()
                    .map(|(epoch, (key_id, created_by))| VaultKeyInfo {
                        epoch: *epoch,
                        key_id: key_id.clone(),
                        created_by: Some(created_by.clone()),
                        created_at: chrono::Utc::now(),
                    })
                    .collect();
                let needs = self
                    .devices
                    .iter()
                    .filter(|other| other.device_id != device)
                    .filter_map(|other| {
                        let epochs: Vec<u32> = self
                            .keys
                            .iter()
                            .filter(|(epoch, (_, created_by))| {
                                *created_by != other.device_id
                                    && !self.wraps.iter().any(|wrap| {
                                        wrap.epoch == **epoch
                                            && wrap.recipient_device_id == other.device_id
                                    })
                            })
                            .map(|(epoch, _)| *epoch)
                            .collect();
                        (!epochs.is_empty()).then(|| VaultWrapNeed {
                            device_id: other.device_id.clone(),
                            epochs,
                        })
                    })
                    .collect();
                json(&VaultWrapsResponse {
                    keys,
                    wraps: self
                        .wraps
                        .iter()
                        .filter(|wrap| wrap.recipient_device_id == device)
                        .cloned()
                        .collect(),
                    needs,
                })
            }
            (Method::Put, "/v1/vault/wraps") => {
                let put: VaultWrapsPut = serde_json::from_slice(&body).unwrap();
                let stored = put.wraps.len() as u32;
                for mut wrap in put.wraps {
                    wrap.sender_device_id = Some(device.to_owned());
                    self.wraps.push(wrap);
                }
                json(&VaultWrapsPutResponse { stored })
            }
            (Method::Post, "/v1/vault/push") => {
                let push: VaultPush = serde_json::from_slice(&body).unwrap();
                let mut acks = Vec::new();
                for record in push.records {
                    let key = (record.kind.as_str().to_owned(), record.rid.clone());
                    let stored = self.records.get(&key).map_or(0, |held| held.rev);
                    let outcome = if stored == record.base_rev {
                        self.seq += 1;
                        self.records.insert(
                            key,
                            VaultStoredRecord {
                                kind: record.kind,
                                rid: record.rid.clone(),
                                rev: stored + 1,
                                seq: self.seq,
                                epoch: record.epoch,
                                edit_id: record.edit_id.clone(),
                                author_device: record.author_device.clone(),
                                deleted: record.deleted,
                                nonce: record.nonce.clone(),
                                ciphertext: record.ciphertext.clone(),
                                updated_at: chrono::Utc::now(),
                            },
                        );
                        VaultPushOutcome::Accepted {
                            rev: stored + 1,
                            seq: self.seq,
                        }
                    } else {
                        self.stale += 1;
                        VaultPushOutcome::Stale { stored_rev: stored }
                    };
                    acks.push(VaultAck {
                        kind: record.kind,
                        rid: record.rid,
                        edit_id: record.edit_id,
                        outcome,
                    });
                }
                json(&VaultPushResponse {
                    acks,
                    last_seq: self.seq,
                })
            }
            (Method::Post, "/v1/vault/pull") => {
                let pull: VaultPull = serde_json::from_slice(&body).unwrap();
                let limit = pull.limit.unwrap_or(500) as usize;
                let mut records: Vec<VaultStoredRecord> = self
                    .records
                    .values()
                    .filter(|record| record.seq > pull.after_seq)
                    .cloned()
                    .collect();
                records.sort_by_key(|record| record.seq);
                let has_more = records.len() > limit;
                records.truncate(limit);
                json(&VaultPullResponse {
                    next_seq: records.last().map_or(pull.after_seq, |record| record.seq),
                    records,
                    has_more,
                    switch_revision: 1,
                    epoch: self.keys.keys().copied().max(),
                })
            }
            _ => VaultResponse {
                status: 404,
                body: Vec::new(),
            },
        }
    }
}

struct Api {
    relay: Arc<Mutex<Relay>>,
    device: String,
    signed_in: bool,
}

#[async_trait::async_trait]
impl VaultApi for Api {
    fn session(&self) -> Option<String> {
        self.signed_in.then(|| format!("session:{}", self.device))
    }

    fn account(&self, _session: &str) -> Option<VaultAccount> {
        Some(VaultAccount {
            connect_url: "https://connect.test".into(),
            user_id: "u1".into(),
            device_id: self.device.clone(),
        })
    }

    async fn devices(&self, _session: &str) -> Result<Vec<SyncDevice>, String> {
        Ok(self.relay.lock().unwrap().devices.clone())
    }

    async fn send(
        &self,
        _session: &str,
        request: VaultRequest,
    ) -> Result<VaultResponse, ClientError> {
        Ok(self.relay.lock().unwrap().handle(&self.device, request))
    }
}

struct Daemon {
    vault: Arc<VaultService>,
    store: MemoryStore,
    trust: SyncStore,
    device: String,
}

fn secret(byte: u8) -> [u8; 32] {
    [byte; 32]
}

async fn daemon(relay: &Arc<Mutex<Relay>>, device: &str, byte: u8) -> Daemon {
    let store = MemoryStore::in_memory().await.unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let trust = SyncStore::open(pool.clone()).await.unwrap();
    sqlx::query("INSERT INTO mcp_sync_state (key, value) VALUES ('account', 'u1')")
        .execute(&pool)
        .await
        .unwrap();
    let keys: Arc<dyn VaultKeyStore> = Arc::new(MemoryVaultKeyStore::default());
    let key_stores: KeyStores = Arc::new(move |_account: &str| Arc::clone(&keys));
    relay.lock().unwrap().devices.push(SyncDevice {
        device_id: device.into(),
        name: device.to_uppercase(),
        noise_public: rein_mcp::seal::public_key(&secret(byte)),
    });
    let vault = VaultService::new(
        store.clone(),
        Arc::new(Api {
            relay: Arc::clone(relay),
            device: device.into(),
            signed_in: true,
        }),
        secret(byte),
        key_stores,
        Arc::new(|| true),
        Some(pool),
    );
    Daemon {
        vault,
        store,
        trust,
        device: device.into(),
    }
}

/// `from` trusts `to` with end-to-end data, for the key `to` shows.
async fn trusts(from: &Daemon, to: &Daemon, byte: u8) {
    from.trust
        .put_trust(&Trust {
            device_id: to.device.clone(),
            key: URL_SAFE_NO_PAD.encode(rein_mcp::seal::public_key(&secret(byte))),
            level: TrustLevel::Confirmed,
            told: None,
        })
        .await
        .unwrap();
}

fn note(title: &str, body: &str) -> NewMemory {
    NewMemory {
        kind: Some(MemoryKind::Preference),
        scope_kind: MemoryScopeKind::Global,
        scope_id: "global".into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: Vec::new(),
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

async fn notes(store: &MemoryStore) -> Vec<String> {
    let all = rein_memory::Access::Everything;
    let mut titles = Vec::new();
    for id in store.visible_ids(&all).await.unwrap() {
        if let Some(note) = store.get(&id, &all).await.unwrap() {
            titles.push(note.title);
        }
    }
    titles.sort();
    titles
}

/// Two computers that trust each other: the first makes the key and wraps
/// it for the second, which opens it and receives the note. rein-connect
/// only ever holds ciphertext.
#[tokio::test]
async fn two_trusted_computers_sync_end_to_end() {
    let relay = Arc::new(Mutex::new(Relay {
        on: true,
        ..Relay::default()
    }));
    let a = daemon(&relay, "dev_a", 1).await;
    let b = daemon(&relay, "dev_b", 2).await;
    trusts(&a, &b, 2).await;
    trusts(&b, &a, 1).await;
    a.store
        .insert(
            note("Editor", "Prefers Helix with the default keymap."),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    assert_eq!(a.vault.sync_once().await, Round::Done);
    assert_eq!(b.vault.sync_once().await, Round::Done);
    assert_eq!(notes(&b.store).await, vec!["Editor".to_owned()]);
    let held = relay.lock().unwrap();
    assert_eq!(held.records.len(), 1);
    for record in held.records.values() {
        let bytes = URL_SAFE_NO_PAD.decode(&record.ciphertext).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("Helix"));
        assert_eq!(
            bytes.len() % 256,
            16,
            "padded to 256-byte classes plus the tag"
        );
    }
}

/// A new computer without the key keeps working: its note waits; once the
/// two computers trust each other and the key is wrapped, it goes out.
#[tokio::test]
async fn a_computer_without_the_key_waits_until_trusted() {
    let relay = Arc::new(Mutex::new(Relay {
        on: true,
        ..Relay::default()
    }));
    let a = daemon(&relay, "dev_a", 1).await;
    let b = daemon(&relay, "dev_b", 2).await;
    a.store
        .insert(note("A", "from the first computer"), &Actor::User, "t")
        .await
        .unwrap();
    assert_eq!(a.vault.sync_once().await, Round::Done);
    b.store
        .insert(note("B", "from the new computer"), &Actor::User, "t")
        .await
        .unwrap();
    assert_eq!(b.vault.sync_once().await, Round::NoKey);
    let status = b.vault.status().await;
    assert_eq!(status.waiting, 1);
    assert_eq!(status.trust.len(), 1, "B is asked about A");
    assert_eq!(status.trust[0].device_id, "dev_a");
    assert_eq!(relay.lock().unwrap().records.len(), 1);
    trusts(&a, &b, 2).await;
    trusts(&b, &a, 1).await;
    assert_eq!(
        a.vault.sync_once().await,
        Round::Done,
        "A wraps the key for B"
    );
    assert_eq!(b.vault.sync_once().await, Round::Done);
    assert_eq!(a.vault.sync_once().await, Round::Done);
    assert_eq!(relay.lock().unwrap().records.len(), 2);
    for daemon in [&a, &b] {
        assert_eq!(
            notes(&daemon.store).await,
            vec!["A".to_owned(), "B".to_owned()]
        );
    }
}

/// The account's switch off: nothing is pulled or pushed, and the status
/// says so.
#[tokio::test]
async fn nothing_moves_while_the_switch_is_off() {
    let relay = Arc::new(Mutex::new(Relay::default()));
    let a = daemon(&relay, "dev_a", 1).await;
    a.store
        .insert(note("A", "stays here"), &Actor::User, "t")
        .await
        .unwrap();
    assert_eq!(a.vault.sync_once().await, Round::Off);
    assert!(relay.lock().unwrap().keys.is_empty());
    let mut backoff = FIRST_BACKOFF;
    a.vault.settle(Round::Off, &mut backoff);
    let status = a.vault.status().await;
    assert_eq!(status.state, VaultSyncState::Off);
    assert_eq!(status.waiting, 0);
}

#[test]
fn pushes_split_under_the_relay_limits() {
    let record = |size: usize| {
        (
            Outgoing {
                kind: VaultKind::Memory,
                logical_id: "m".into(),
                rid_logical: "m".into(),
                generation: 1,
                base_rev: 0,
                deleted: false,
                plaintext: Vec::new(),
            },
            VaultRecord {
                kind: VaultKind::Memory,
                rid: "r".into(),
                base_rev: 0,
                edit_id: "e".into(),
                epoch: 1,
                author_device: "d".into(),
                deleted: false,
                nonce: String::new(),
                ciphertext: "A".repeat(size),
            },
        )
    };
    let many: Vec<_> = (0..600).map(|_| record(100)).collect();
    let split = chunks(&many);
    assert_eq!(split.len(), 3);
    assert!(
        split
            .iter()
            .all(|chunk| chunk.len() <= VAULT_MAX_PUSH_RECORDS)
    );
    let big: Vec<_> = (0..300).map(|_| record(20 * 1024)).collect();
    assert!(chunks(&big).iter().all(|chunk| {
        chunk
            .iter()
            .map(|(_, r)| r.ciphertext.len() * 3 / 4)
            .sum::<usize>()
            <= PUSH_BYTES
    }));
}

#[test]
fn hold_reasons_name_the_kind_never_the_value() {
    assert_eq!(
        hold_reason("secret:live_value"),
        VaultHoldReason::Secret {
            secret: InstructionSecretKind::LiveValue
        }
    );
    assert_eq!(
        hold_reason("secret:api_key"),
        VaultHoldReason::Secret {
            secret: InstructionSecretKind::ApiKey
        }
    );
    assert_eq!(hold_reason("too_large"), VaultHoldReason::TooLarge);
}
