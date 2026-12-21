//! The account vault key's lifecycle (DESIGN §4.2, ADR-248).
//!
//! - **Genesis:** a daemon makes a candidate for epoch 1, keeps it as
//!   pending, and claims it (`POST /v1/vault/genesis`). rein-connect stores
//!   the first key id per account; a loser discards its candidate before
//!   sealing anything and waits for a wrap.
//! - **Rotation:** after a revoke, the first daemon to win
//!   `POST /v1/vault/epoch {from, to}` holds the new epoch and wraps it to
//!   the trusted daemons. New writes use it; nothing is re-encrypted, and old
//!   epochs are kept so old records still open.
//! - **Distribution:** daemon A wraps a key for B only if A's person
//!   confirmed B (ADR-136 `TrustLevel::Confirmed`), with the key the person
//!   confirmed; B opens a wrap only from a sender its person confirmed, with
//!   that sender's confirmed key. rein-connect lists keys but is never
//!   believed: a phantom device it plants is confirmed by nobody (F3).
//!   A wrap is `rein-mcp`'s authenticated seal under its own info and
//!   associated data, so it never opens as an MCP packet.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rein_mcp::seal::{self, SealError};
use rein_protocol::vault_sync::{
    VAULT_KEY_ID_LEN, VaultEpochChange, VaultKind, VaultRecord, VaultStoredRecord, VaultWrap,
};
use zeroize::Zeroizing;

use crate::client::{ClientError, VaultClient, VaultTransport};
use crate::crypto::{CryptoError, IndexKey, KEY_LEN, RecordAad, VaultKey};
use crate::keystore::{KeyStoreError, StoredKeys, VaultKeyStore};

/// HKDF info of a key wrap.
pub const WRAP_INFO: &[u8] = b"rein vault key wrap v1";
/// Label at the start of a wrap's associated data.
const WRAP_AAD_LABEL: &[u8] = b"rein-vault-wrap-v1";

/// The machines this daemon's person confirmed, with the X25519 key the
/// person compared for each. The daemon supplies it from its ADR-136 trust
/// store; nothing rein-connect says ever adds to it.
pub trait TrustedPeers: Send + Sync {
    /// The confirmed key of `device_id`, or `None` when the person has not
    /// confirmed that machine (or confirmed another key for it).
    fn confirmed_key(&self, device_id: &str) -> Option<[u8; KEY_LEN]>;
}

/// This daemon, as a wrap names it.
#[derive(Clone, Copy)]
pub struct LocalMachine<'a> {
    /// The account (rein-connect user id).
    pub user_id: &'a str,
    /// This daemon's connect device id.
    pub device_id: &'a str,
    /// This daemon's X25519 static secret (its Noise key).
    pub secret: &'a [u8; KEY_LEN],
}

/// Why a key operation failed.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The machine on the other side is not one the person confirmed.
    #[error("that computer is not trusted with end-to-end data")]
    NotConfirmed,
    /// The wrap did not open (another key, sender or context, or changed).
    #[error("the vault key wrap could not be opened")]
    Open,
    /// A key was unusable or randomness was missing.
    #[error("the vault key could not be sealed: {0}")]
    Seal(String),
    /// The epoch's key is not held here.
    #[error("vault key epoch {0} is not held on this computer")]
    Missing(u32),
    /// Record sealing failed.
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    /// The keystore failed.
    #[error(transparent)]
    Store(#[from] KeyStoreError),
    /// rein-connect failed.
    #[error(transparent)]
    Client(#[from] ClientError),
}

fn wrap_aad(
    user_id: &str,
    epoch: u32,
    key_id: &[u8],
    sender_device: &str,
    recipient_device: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(WRAP_AAD_LABEL);
    for field in [
        user_id.as_bytes(),
        &epoch.to_be_bytes(),
        key_id,
        sender_device.as_bytes(),
        recipient_device.as_bytes(),
    ] {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// Seals `key` from this daemon to `recipient_device`, only if the person
/// confirmed it, to the key they confirmed.
pub fn wrap_key(
    key: &VaultKey,
    me: &LocalMachine<'_>,
    recipient_device: &str,
    peers: &dyn TrustedPeers,
) -> Result<VaultWrap, KeyError> {
    let recipient_key = peers
        .confirmed_key(recipient_device)
        .ok_or(KeyError::NotConfirmed)?;
    let aad = wrap_aad(
        me.user_id,
        key.epoch(),
        key.key_id(),
        me.device_id,
        recipient_device,
    );
    let packet = seal::seal_with(me.secret, &recipient_key, WRAP_INFO, &aad, key.secret())
        .map_err(|error| KeyError::Seal(error.to_string()))?;
    Ok(VaultWrap {
        epoch: key.epoch(),
        recipient_device_id: recipient_device.to_string(),
        sender_device_id: None,
        recipient_key: URL_SAFE_NO_PAD.encode(recipient_key),
        sender_key: URL_SAFE_NO_PAD.encode(seal::public_key(me.secret)),
        packet: URL_SAFE_NO_PAD.encode(packet),
    })
}

/// Opens a wrap addressed to this daemon, only from a sender the person
/// confirmed, with that sender's confirmed key, for the epoch's `key_id` as
/// rein-connect lists it (bound in the seal, so a wrong id fails to open).
pub fn open_wrap(
    wrap: &VaultWrap,
    key_id: &[u8; VAULT_KEY_ID_LEN],
    me: &LocalMachine<'_>,
    peers: &dyn TrustedPeers,
) -> Result<VaultKey, KeyError> {
    let sender = wrap.sender_device_id.as_deref().ok_or(KeyError::Open)?;
    let sender_key = peers.confirmed_key(sender).ok_or(KeyError::NotConfirmed)?;
    if wrap.recipient_device_id != me.device_id {
        return Err(KeyError::Open);
    }
    let packet = URL_SAFE_NO_PAD
        .decode(wrap.packet.trim())
        .map_err(|_| KeyError::Open)?;
    let aad = wrap_aad(me.user_id, wrap.epoch, key_id, sender, me.device_id);
    let secret = Zeroizing::new(
        seal::open_with(me.secret, &sender_key, WRAP_INFO, &aad, &packet).map_err(|error| {
            match error {
                SealError::Open => KeyError::Open,
                other => KeyError::Seal(other.to_string()),
            }
        })?,
    );
    let secret: [u8; KEY_LEN] = secret.as_slice().try_into().map_err(|_| KeyError::Open)?;
    Ok(VaultKey::from_parts(wrap.epoch, *key_id, secret))
}

/// Every epoch this daemon holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VaultKeyRing {
    keys: BTreeMap<u32, VaultKey>,
}

impl VaultKeyRing {
    /// The ring holding `keys`.
    pub fn new(keys: impl IntoIterator<Item = VaultKey>) -> Self {
        Self {
            keys: keys.into_iter().map(|key| (key.epoch(), key)).collect(),
        }
    }

    /// The newest epoch held.
    pub fn current(&self) -> Option<&VaultKey> {
        self.keys.values().next_back()
    }

    /// The key of `epoch`.
    pub fn get(&self, epoch: u32) -> Option<&VaultKey> {
        self.keys.get(&epoch)
    }

    /// Adds or replaces one epoch.
    pub fn insert(&mut self, key: VaultKey) {
        self.keys.insert(key.epoch(), key);
    }

    /// Every key, oldest first.
    pub fn keys(&self) -> impl Iterator<Item = &VaultKey> {
        self.keys.values()
    }

    /// The index key: always epoch 1's, so record ids never change.
    pub fn index_key(&self) -> Result<IndexKey, KeyError> {
        self.get(1)
            .map(VaultKey::index_key)
            .ok_or(KeyError::Missing(1))
    }

    /// Seals a record under the newest epoch for `rid` at `base_rev`.
    #[allow(clippy::too_many_arguments)]
    pub fn seal_record(
        &self,
        user_id: &str,
        author_device: &str,
        kind: VaultKind,
        rid: &str,
        base_rev: u64,
        edit_id: &str,
        deleted: bool,
        plaintext: &[u8],
    ) -> Result<VaultRecord, KeyError> {
        let key = self.current().ok_or(KeyError::Missing(1))?;
        let aad = RecordAad {
            user_id,
            kind,
            rid,
            base_rev,
            edit_id,
            epoch: key.epoch(),
            author_device,
            deleted,
        };
        let sealed = key.seal(&aad, plaintext)?;
        Ok(VaultRecord {
            kind,
            rid: rid.to_string(),
            base_rev,
            edit_id: edit_id.to_string(),
            epoch: key.epoch(),
            author_device: author_device.to_string(),
            deleted,
            nonce: URL_SAFE_NO_PAD.encode(sealed.nonce),
            ciphertext: URL_SAFE_NO_PAD.encode(sealed.ciphertext),
        })
    }

    /// Opens a pulled record under the epoch it names.
    pub fn open_record(
        &self,
        user_id: &str,
        record: &VaultStoredRecord,
    ) -> Result<Vec<u8>, KeyError> {
        let key = self
            .get(record.epoch)
            .ok_or(KeyError::Missing(record.epoch))?;
        let aad = RecordAad {
            user_id,
            kind: record.kind,
            rid: &record.rid,
            base_rev: record.base_rev(),
            edit_id: &record.edit_id,
            epoch: record.epoch,
            author_device: &record.author_device,
            deleted: record.deleted,
        };
        let nonce = URL_SAFE_NO_PAD
            .decode(&record.nonce)
            .map_err(|_| CryptoError::Open)?;
        let ciphertext = URL_SAFE_NO_PAD
            .decode(&record.ciphertext)
            .map_err(|_| CryptoError::Open)?;
        Ok(key.open(&aad, &nonce, &ciphertext)?)
    }
}

/// What a genesis or epoch claim came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// This daemon's key is the epoch; it is kept and may seal.
    Won(u32),
    /// Another daemon's key is the account's current epoch: the candidate
    /// was discarded, and the daemon waits for a wrap of this epoch.
    Lost(u32),
}

fn ring_of(stored: &StoredKeys) -> VaultKeyRing {
    VaultKeyRing::new(stored.keys.iter().cloned())
}

/// Claims `candidate` with `send` after keeping it as the pending candidate
/// of its epoch, then keeps or discards it by the answer. A won answer alone
/// keeps it (review round 1): the relay says `won` exactly when that epoch
/// holds this key id, however many epochs came since. A pending candidate
/// left by a crash is claimed again with the same key id first. Candidates
/// of other epochs are never touched, so a rotation cannot overwrite an
/// unresolved genesis.
async fn claim<F, Fut>(
    store: &dyn VaultKeyStore,
    candidate: VaultKey,
    send: F,
) -> Result<ClaimOutcome, KeyError>
where
    F: FnOnce(VaultKey) -> Fut,
    Fut:
        std::future::Future<Output = Result<rein_protocol::vault_sync::VaultKeyClaim, ClientError>>,
{
    let epoch = candidate.epoch();
    store.update(&mut |stored| stored.set_pending(candidate.clone()))?;
    let answer = send(candidate.clone()).await?;
    store.update(&mut |stored| {
        let pending = stored.take_pending(epoch);
        if answer.won {
            stored.hold(pending.unwrap_or_else(|| candidate.clone()));
        }
    })?;
    Ok(if answer.won {
        ClaimOutcome::Won(epoch)
    } else {
        // Discarded before anything was sealed with it.
        ClaimOutcome::Lost(answer.epoch)
    })
}

/// Makes the account's first key, or learns another daemon made it.
pub async fn claim_genesis<T: VaultTransport>(
    client: &VaultClient<T>,
    store: &dyn VaultKeyStore,
) -> Result<ClaimOutcome, KeyError> {
    let stored = store.load()?;
    if stored.held(1).is_some() {
        return Ok(ClaimOutcome::Won(1));
    }
    let candidate = match stored.pending(1) {
        Some(pending) => pending.clone(),
        None => VaultKey::generate(1)?,
    };
    claim(store, candidate, |key| async move {
        client.genesis(key.key_id_b64()).await
    })
    .await
}

/// Moves the account to the next epoch after `from`, or learns another
/// daemon did first.
pub async fn rotate<T: VaultTransport>(
    client: &VaultClient<T>,
    store: &dyn VaultKeyStore,
    from: u32,
) -> Result<ClaimOutcome, KeyError> {
    let to = from.checked_add(1).ok_or(KeyError::Missing(from))?;
    let candidate = match store.load()?.pending(to) {
        Some(pending) => pending.clone(),
        None => VaultKey::generate(to)?,
    };
    claim(store, candidate, |key| async move {
        client
            .epoch(&VaultEpochChange {
                from,
                to,
                key_id: key.key_id_b64(),
            })
            .await
    })
    .await
}

/// Wraps every held epoch a daemon lacks for each daemon the person
/// confirmed; daemons nobody confirmed here are skipped, and so is one whose
/// confirmed key cannot be sealed to (it never blocks the others). Returns
/// how many wraps rein-connect stored.
pub async fn share_keys<T: VaultTransport>(
    client: &VaultClient<T>,
    store: &dyn VaultKeyStore,
    me: &LocalMachine<'_>,
    peers: &dyn TrustedPeers,
) -> Result<u32, KeyError> {
    let ring = ring_of(&store.load()?);
    let listed = client.wraps().await?;
    let mut wraps = Vec::new();
    for need in &listed.needs {
        if peers.confirmed_key(&need.device_id).is_none() {
            continue;
        }
        for epoch in &need.epochs {
            let Some(key) = ring.get(*epoch) else {
                continue;
            };
            match wrap_key(key, me, &need.device_id, peers) {
                Ok(wrap) => wraps.push(wrap),
                Err(error) => {
                    tracing::warn!(%error, epoch, "cannot wrap the vault key for a computer");
                    break;
                }
            }
        }
    }
    if wraps.is_empty() {
        return Ok(0);
    }
    Ok(client.put_wraps(wraps).await?.stored)
}

/// Follows the relay's epoch list first ([`StoredKeys::reconcile`]: retires
/// keys a vault reset or a lost claim replaced, holds a pending candidate
/// whose claim was stored but whose answer was lost), then opens every wrap
/// of an epoch not held yet from a confirmed sender and keeps the keys.
/// Wraps from senders nobody confirmed here stay unopened. Returns the
/// epochs gained from wraps.
pub async fn receive_keys<T: VaultTransport>(
    client: &VaultClient<T>,
    store: &dyn VaultKeyStore,
    me: &LocalMachine<'_>,
    peers: &dyn TrustedPeers,
) -> Result<Vec<u32>, KeyError> {
    let listed = client.wraps().await?;
    let mut opened = Vec::new();
    let mut failure = None;
    let stored = store.update(&mut |stored| {
        if stored.reconcile(&listed.keys) {
            tracing::info!("followed the account's vault keys (a reset, or a claim's lost answer)");
        }
        for wrap in &listed.wraps {
            if stored.held(wrap.epoch).is_some() {
                continue;
            }
            let Some(key_id) = listed
                .keys
                .iter()
                .find(|key| key.epoch == wrap.epoch)
                .and_then(|key| URL_SAFE_NO_PAD.decode(&key.key_id).ok())
                .and_then(|bytes| <[u8; VAULT_KEY_ID_LEN]>::try_from(bytes).ok())
            else {
                continue;
            };
            match open_wrap(wrap, &key_id, me, peers) {
                Ok(key) => {
                    opened.push(key.epoch());
                    stored.hold(key);
                }
                Err(KeyError::NotConfirmed | KeyError::Open) => {
                    tracing::debug!(epoch = wrap.epoch, "skipping a vault key wrap");
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    debug_assert!(opened.iter().all(|epoch| stored.held(*epoch).is_some()));
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Peers(HashMap<String, [u8; KEY_LEN]>);

    impl TrustedPeers for Peers {
        fn confirmed_key(&self, device_id: &str) -> Option<[u8; KEY_LEN]> {
            self.0.get(device_id).copied()
        }
    }

    fn secret() -> [u8; KEY_LEN] {
        let mut bytes = [0u8; KEY_LEN];
        getrandom::fill(&mut bytes).unwrap();
        bytes
    }

    fn machine<'a>(device_id: &'a str, secret: &'a [u8; KEY_LEN]) -> LocalMachine<'a> {
        LocalMachine {
            user_id: "user-1",
            device_id,
            secret,
        }
    }

    #[test]
    fn a_wrap_between_confirmed_machines_opens() {
        let (a, b) = (secret(), secret());
        let key = VaultKey::generate(1).unwrap();
        let a_trusts = Peers(HashMap::from([("dev-b".to_string(), seal::public_key(&b))]));
        let b_trusts = Peers(HashMap::from([("dev-a".to_string(), seal::public_key(&a))]));
        let mut wrap = wrap_key(&key, &machine("dev-a", &a), "dev-b", &a_trusts).unwrap();
        wrap.sender_device_id = Some("dev-a".into());
        let opened = open_wrap(&wrap, key.key_id(), &machine("dev-b", &b), &b_trusts).unwrap();
        assert_eq!(opened, key);
        // Another key id for the epoch (a relay swapping keys) fails.
        let other = VaultKey::generate(1).unwrap();
        assert!(matches!(
            open_wrap(&wrap, other.key_id(), &machine("dev-b", &b), &b_trusts),
            Err(KeyError::Open)
        ));
    }

    /// F3: no wrap is made for a machine the person did not confirm, and a
    /// wrap from one is never opened, whatever key rein-connect lists.
    #[test]
    fn unconfirmed_machines_neither_get_nor_give_a_key() {
        let (a, b, phantom) = (secret(), secret(), secret());
        let key = VaultKey::generate(1).unwrap();
        let nobody = Peers(HashMap::new());
        assert!(matches!(
            wrap_key(&key, &machine("dev-a", &a), "dev-x", &nobody),
            Err(KeyError::NotConfirmed)
        ));
        // A phantom device the relay planted seals a key of its own to B.
        let phantom_trusts = Peers(HashMap::from([("dev-b".to_string(), seal::public_key(&b))]));
        let mut planted =
            wrap_key(&key, &machine("dev-x", &phantom), "dev-b", &phantom_trusts).unwrap();
        planted.sender_device_id = Some("dev-x".into());
        let b_trusts = Peers(HashMap::from([("dev-a".to_string(), seal::public_key(&a))]));
        assert!(matches!(
            open_wrap(&planted, key.key_id(), &machine("dev-b", &b), &b_trusts),
            Err(KeyError::NotConfirmed)
        ));
        // Relabelled as from A, it does not open under A's confirmed key.
        planted.sender_device_id = Some("dev-a".into());
        assert!(matches!(
            open_wrap(&planted, key.key_id(), &machine("dev-b", &b), &b_trusts),
            Err(KeyError::Open)
        ));
    }

    #[test]
    fn a_vault_wrap_never_opens_as_an_mcp_packet() {
        let (a, b) = (secret(), secret());
        let key = VaultKey::generate(1).unwrap();
        let a_trusts = Peers(HashMap::from([("dev-b".to_string(), seal::public_key(&b))]));
        let wrap = wrap_key(&key, &machine("dev-a", &a), "dev-b", &a_trusts).unwrap();
        let packet = URL_SAFE_NO_PAD.decode(&wrap.packet).unwrap();
        let aad = wrap_aad("user-1", 1, key.key_id(), "dev-a", "dev-b");
        assert!(
            seal::open_with(
                &b,
                &seal::public_key(&a),
                b"rein mcp secrets seal v1",
                &aad,
                &packet
            )
            .is_err()
        );
    }

    #[test]
    fn rids_stay_stable_and_old_records_open_after_rotation() {
        let one = VaultKey::generate(1).unwrap();
        let mut ring = VaultKeyRing::new([one.clone()]);
        let rid = ring.index_key().unwrap().rid(VaultKind::Memory, "mem_1");
        let old = ring
            .seal_record(
                "user-1",
                "dev-a",
                VaultKind::Memory,
                &rid,
                0,
                "e1",
                false,
                b"{}",
            )
            .unwrap();
        ring.insert(VaultKey::generate(2).unwrap());
        assert_eq!(ring.current().unwrap().epoch(), 2);
        assert_eq!(
            ring.index_key().unwrap().rid(VaultKind::Memory, "mem_1"),
            rid
        );
        let new = ring
            .seal_record(
                "user-1",
                "dev-a",
                VaultKind::Memory,
                &rid,
                1,
                "e2",
                false,
                b"{\"a\":1}",
            )
            .unwrap();
        assert_eq!(new.epoch, 2);
        let stored = |record: &VaultRecord, rev: u64| VaultStoredRecord {
            kind: record.kind,
            rid: record.rid.clone(),
            rev,
            seq: rev,
            epoch: record.epoch,
            edit_id: record.edit_id.clone(),
            author_device: record.author_device.clone(),
            deleted: record.deleted,
            nonce: record.nonce.clone(),
            ciphertext: record.ciphertext.clone(),
            updated_at: chrono_now(),
        };
        assert_eq!(ring.open_record("user-1", &stored(&old, 1)).unwrap(), b"{}");
        assert_eq!(
            ring.open_record("user-1", &stored(&new, 2)).unwrap(),
            b"{\"a\":1}"
        );
        // Served at another revision than the one it was pushed for.
        assert!(ring.open_record("user-1", &stored(&old, 2)).is_err());
    }

    /// A relay's claim rules (`rein-connect` `answer_claim`), in memory,
    /// that can lose the answer after deciding.
    #[derive(Default)]
    struct FakeRelay {
        epochs: std::sync::Mutex<BTreeMap<u32, String>>,
        lose_next: std::sync::atomic::AtomicBool,
    }

    impl FakeRelay {
        fn answer(&self, epoch: u32, key_id: &str) -> rein_protocol::vault_sync::VaultKeyClaim {
            let epochs = self.epochs.lock().unwrap();
            let (current, current_id) = epochs.iter().next_back().unwrap();
            let won = epochs.get(&epoch).is_some_and(|id| id == key_id);
            rein_protocol::vault_sync::VaultKeyClaim {
                won,
                epoch: if won { epoch } else { *current },
                key_id: if won {
                    key_id.into()
                } else {
                    current_id.clone()
                },
                current_epoch: *current,
                created_by: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::client::VaultTransport for FakeRelay {
        async fn send(
            &self,
            request: crate::client::VaultRequest,
        ) -> Result<crate::client::VaultResponse, ClientError> {
            let body: serde_json::Value = serde_json::from_slice(&request.body.unwrap()).unwrap();
            let key_id = body["key_id"].as_str().unwrap().to_string();
            let epoch = match request.path {
                "/v1/vault/genesis" => {
                    self.epochs
                        .lock()
                        .unwrap()
                        .entry(1)
                        .or_insert(key_id.clone());
                    1
                }
                "/v1/vault/epoch" => {
                    let (from, to) = (
                        body["from"].as_u64().unwrap() as u32,
                        body["to"].as_u64().unwrap() as u32,
                    );
                    let mut epochs = self.epochs.lock().unwrap();
                    if epochs.keys().next_back() == Some(&from) {
                        epochs.insert(to, key_id.clone());
                    }
                    to
                }
                other => panic!("{other}"),
            };
            if self
                .lose_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(ClientError::Unreachable("answer lost".into()));
            }
            Ok(crate::client::VaultResponse {
                status: 200,
                body: serde_json::to_vec(&self.answer(epoch, &key_id)).unwrap(),
            })
        }
    }

    /// Review round 1 (P1-1): a genesis whose answer was lost, retried after
    /// another daemon rotated to epoch 2, still wins and keeps epoch 1.
    #[tokio::test]
    async fn a_genesis_retry_after_a_rotation_keeps_the_epoch_one_key() {
        use crate::keystore::MemoryVaultKeyStore;
        let client = VaultClient::new(FakeRelay::default());
        let store = MemoryVaultKeyStore::default();
        client
            .transport()
            .lose_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(claim_genesis(&client, &store).await.is_err());
        let pending = store.load().unwrap().pending(1).cloned().unwrap();
        // Another daemon rotates to epoch 2 meanwhile.
        let other = VaultKey::generate(2).unwrap();
        client
            .transport()
            .epochs
            .lock()
            .unwrap()
            .insert(2, other.key_id_b64());
        assert_eq!(
            claim_genesis(&client, &store).await.unwrap(),
            ClaimOutcome::Won(1)
        );
        let held = store.load().unwrap();
        assert_eq!(held.held(1), Some(&pending));
        assert!(held.pending.is_empty());
    }

    /// Review round 1 (P1-1): a rotation never overwrites an unresolved
    /// genesis candidate.
    #[tokio::test]
    async fn a_rotation_keeps_an_unresolved_genesis_candidate() {
        use crate::keystore::MemoryVaultKeyStore;
        let client = VaultClient::new(FakeRelay::default());
        let store = MemoryVaultKeyStore::default();
        client
            .transport()
            .lose_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(claim_genesis(&client, &store).await.is_err());
        let genesis = store.load().unwrap().pending(1).cloned().unwrap();
        assert_eq!(
            rotate(&client, &store, 1).await.unwrap(),
            ClaimOutcome::Won(2)
        );
        let held = store.load().unwrap();
        assert_eq!(held.pending(1), Some(&genesis));
        assert!(held.held(2).is_some());
        // The retry then resolves it as the winner.
        assert_eq!(
            claim_genesis(&client, &store).await.unwrap(),
            ClaimOutcome::Won(1)
        );
        assert_eq!(store.load().unwrap().held(1), Some(&genesis));
        // A rotation from a stale epoch loses and keeps nothing.
        assert_eq!(
            rotate(&client, &store, 1).await.unwrap(),
            ClaimOutcome::Lost(2)
        );
        let held = store.load().unwrap();
        assert_eq!(held.keys.len(), 2);
        assert!(held.pending.is_empty());
    }

    fn chrono_now() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }
}
