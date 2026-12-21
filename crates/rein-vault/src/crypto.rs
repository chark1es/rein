//! The account vault key and record sealing (DESIGN §4.2, §4.3).
//!
//! - **AVK:** 32 random bytes per epoch, with a 16-byte random `key_id`.
//! - **Subkeys:** HKDF-SHA256 with `key_id` as salt: `K_rec` (info
//!   `"rein vault record v1"`) seals records with XChaCha20-Poly1305; `K_idx`
//!   (info `"rein vault index v1"`) makes record ids with HMAC-SHA256. Record
//!   ids always use **epoch 1**'s `K_idx`, so a record keeps its id across
//!   rotations.
//! - **Padding:** the plaintext gets `0x80` and zeros up to a multiple of
//!   256 bytes (ISO/IEC 7816-4), so rein-connect learns a size class.
//! - **Associated data** binds a record to the account, its kind and id, the
//!   revision it becomes and the one it is based on, the edit, the epoch, the
//!   author and whether it is a delete. A record moved to another slot,
//!   revision, author or delete flag fails to open.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rein_protocol::vault_sync::{
    VAULT_KEY_ID_LEN, VAULT_MAX_PADDED, VAULT_NONCE_LEN, VAULT_PAD, VAULT_RID_LEN, VaultKind,
};
use sha2::Sha256;
use zeroize::Zeroizing;

/// HKDF info of the record key.
pub const RECORD_INFO: &[u8] = b"rein vault record v1";
/// HKDF info of the index key.
pub const INDEX_INFO: &[u8] = b"rein vault index v1";
/// Label at the start of a record's associated data.
const RECORD_AAD_LABEL: &[u8] = b"rein-vault-rec-v1";
/// Length of the AVK.
pub const KEY_LEN: usize = 32;

/// Why a record or key could not be made or opened. Opening failures are
/// deliberately one variant: it says nothing about which check failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    /// The system had no randomness.
    #[error("no randomness for the vault")]
    NoRandomness,
    /// The plaintext is larger than a record may hold.
    #[error("the record is larger than 16 KiB")]
    TooLarge,
    /// The record is sealed under another epoch than the key given.
    #[error("the record's epoch does not match the key")]
    WrongEpoch,
    /// The record is malformed, for another slot, or was changed.
    #[error("the vault record could not be opened")]
    Open,
}

/// One epoch of the account vault key.
#[derive(Clone)]
pub struct VaultKey {
    epoch: u32,
    key_id: [u8; VAULT_KEY_ID_LEN],
    secret: Zeroizing<[u8; KEY_LEN]>,
}

impl std::fmt::Debug for VaultKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VaultKey")
            .field("epoch", &self.epoch)
            .field("key_id", &self.key_id_b64())
            .finish_non_exhaustive()
    }
}

impl PartialEq for VaultKey {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch && self.key_id == other.key_id && *self.secret == *other.secret
    }
}

impl VaultKey {
    /// A fresh key for `epoch` from the system's randomness.
    pub fn generate(epoch: u32) -> Result<Self, CryptoError> {
        let mut key_id = [0u8; VAULT_KEY_ID_LEN];
        let mut secret = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(&mut key_id).map_err(|_| CryptoError::NoRandomness)?;
        getrandom::fill(secret.as_mut()).map_err(|_| CryptoError::NoRandomness)?;
        Ok(Self {
            epoch,
            key_id,
            secret,
        })
    }

    /// Rebuilds a key from its parts.
    pub fn from_parts(epoch: u32, key_id: [u8; VAULT_KEY_ID_LEN], secret: [u8; KEY_LEN]) -> Self {
        Self {
            epoch,
            key_id,
            secret: Zeroizing::new(secret),
        }
    }

    /// The epoch.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// The random key id.
    pub fn key_id(&self) -> &[u8; VAULT_KEY_ID_LEN] {
        &self.key_id
    }

    /// The key id as rein-connect stores it (base64url).
    pub fn key_id_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.key_id)
    }

    /// The secret bytes, for a wrap or the keystore only.
    pub(crate) fn secret(&self) -> &[u8; KEY_LEN] {
        &self.secret
    }

    fn subkey(&self, info: &[u8]) -> Zeroizing<[u8; KEY_LEN]> {
        let hkdf = Hkdf::<Sha256>::new(Some(&self.key_id), self.secret.as_ref());
        let mut out = Zeroizing::new([0u8; KEY_LEN]);
        hkdf.expand(info, out.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        out
    }

    /// The index key of this epoch. Record ids use epoch 1's only
    /// ([`crate::VaultKeyRing::index_key`]).
    pub fn index_key(&self) -> IndexKey {
        IndexKey(self.subkey(INDEX_INFO))
    }

    /// Seals `plaintext` (padded here) for the slot `aad` names.
    pub fn seal(&self, aad: &RecordAad<'_>, plaintext: &[u8]) -> Result<SealedRecord, CryptoError> {
        if aad.epoch != self.epoch {
            return Err(CryptoError::WrongEpoch);
        }
        let padded = Zeroizing::new(pad_256(plaintext)?);
        let mut nonce = [0u8; VAULT_NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| CryptoError::NoRandomness)?;
        let key = self.subkey(RECORD_INFO);
        let cipher = XChaCha20Poly1305::new(key.as_ref().into());
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &padded,
                    aad: &aad.encode(),
                },
            )
            .map_err(|_| CryptoError::TooLarge)?;
        Ok(SealedRecord { nonce, ciphertext })
    }

    /// Opens a record sealed for exactly the slot `aad` names and removes
    /// its padding.
    pub fn open(
        &self,
        aad: &RecordAad<'_>,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        if aad.epoch != self.epoch {
            return Err(CryptoError::WrongEpoch);
        }
        if nonce.len() != VAULT_NONCE_LEN {
            return Err(CryptoError::Open);
        }
        let key = self.subkey(RECORD_INFO);
        let cipher = XChaCha20Poly1305::new(key.as_ref().into());
        let padded = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad: &aad.encode(),
                    },
                )
                .map_err(|_| CryptoError::Open)?,
        );
        unpad_256(&padded)
    }
}

/// The key that makes record ids.
pub struct IndexKey(Zeroizing<[u8; KEY_LEN]>);

impl IndexKey {
    /// The record id of `logical_id` (a memory id, a project id,
    /// `prompt:global` or `prompt:project:<pid>`): base64url of
    /// `HMAC-SHA256(K_idx, kind ‖ 0x00 ‖ logical_id)`, first 22 characters.
    pub fn rid(&self, kind: VaultKind, logical_id: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.0.as_ref())
            .expect("HMAC takes a key of any length");
        mac.update(kind.as_str().as_bytes());
        mac.update(&[0]);
        mac.update(logical_id.as_bytes());
        let mut rid = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        rid.truncate(VAULT_RID_LEN);
        rid
    }
}

/// A sealed record's nonce and ciphertext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedRecord {
    /// The 24-byte XChaCha20 nonce.
    pub nonce: [u8; VAULT_NONCE_LEN],
    /// The padded plaintext, sealed, with its tag.
    pub ciphertext: Vec<u8>,
}

/// Everything a record is bound to (DESIGN §4.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordAad<'a> {
    /// The account (rein-connect user id).
    pub user_id: &'a str,
    /// The kind.
    pub kind: VaultKind,
    /// The record id.
    pub rid: &'a str,
    /// The revision the edit is based on; it becomes `base_rev + 1`.
    pub base_rev: u64,
    /// The edit id.
    pub edit_id: &'a str,
    /// The epoch it is sealed under.
    pub epoch: u32,
    /// The pushing daemon's connect device id.
    pub author_device: &'a str,
    /// Whether it is a delete.
    pub deleted: bool,
}

impl RecordAad<'_> {
    /// `"rein-vault-rec-v1" ‖ user ‖ kind ‖ rid ‖ (base_rev+1) ‖ base_rev ‖
    /// edit_id ‖ epoch ‖ author_device ‖ deleted`, every field
    /// length-prefixed so no two slots encode the same.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(192);
        out.extend_from_slice(RECORD_AAD_LABEL);
        for field in [
            self.user_id.as_bytes(),
            self.kind.as_str().as_bytes(),
            self.rid.as_bytes(),
            &self.base_rev.saturating_add(1).to_be_bytes(),
            &self.base_rev.to_be_bytes(),
            self.edit_id.as_bytes(),
            &self.epoch.to_be_bytes(),
            self.author_device.as_bytes(),
            &[u8::from(self.deleted)],
        ] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }
}

/// `plaintext`, then `0x80`, then zeros up to a multiple of 256 bytes.
/// Refuses a plaintext whose padded size passes 16 KiB.
pub fn pad_256(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let padded_len = (plaintext.len() + 1).div_ceil(VAULT_PAD) * VAULT_PAD;
    if padded_len > VAULT_MAX_PADDED {
        return Err(CryptoError::TooLarge);
    }
    let mut out = Vec::with_capacity(padded_len);
    out.extend_from_slice(plaintext);
    out.push(0x80);
    out.resize(padded_len, 0);
    Ok(out)
}

/// Removes [`pad_256`]'s padding.
pub fn unpad_256(padded: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if padded.is_empty() || padded.len() % VAULT_PAD != 0 {
        return Err(CryptoError::Open);
    }
    let end = padded
        .iter()
        .rposition(|byte| *byte != 0)
        .ok_or(CryptoError::Open)?;
    if padded[end] != 0x80 {
        return Err(CryptoError::Open);
    }
    Ok(padded[..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aad<'a>(rid: &'a str) -> RecordAad<'a> {
        RecordAad {
            user_id: "user-1",
            kind: VaultKind::Memory,
            rid,
            base_rev: 3,
            edit_id: "0190f1c2-0000-7000-8000-000000000001",
            epoch: 1,
            author_device: "0190f1c2-0000-7000-8000-00000000000a",
            deleted: false,
        }
    }

    fn note() -> Vec<u8> {
        br#"{"v":1,"id":"mem_1","title":"Use pnpm","body":"This repo uses pnpm."}"#.to_vec()
    }

    #[test]
    fn a_record_opens_for_its_slot() {
        let key = VaultKey::generate(1).unwrap();
        let rid = key.index_key().rid(VaultKind::Memory, "mem_1");
        let sealed = key.seal(&aad(&rid), &note()).unwrap();
        assert_eq!(
            key.open(&aad(&rid), &sealed.nonce, &sealed.ciphertext)
                .unwrap(),
            note()
        );
        let needle = "pnpm";
        assert!(!String::from_utf8_lossy(&sealed.ciphertext).contains(needle));
    }

    /// DESIGN F2: a relay that moves or rewrites a record's metadata gets a
    /// record no daemon opens.
    #[test]
    fn changed_associated_data_fails_to_open() {
        let key = VaultKey::generate(1).unwrap();
        let rid = key.index_key().rid(VaultKind::Memory, "mem_1");
        let sealed = key.seal(&aad(&rid), &note()).unwrap();
        let open = |aad: RecordAad<'_>| key.open(&aad, &sealed.nonce, &sealed.ciphertext);

        let other_rid = key.index_key().rid(VaultKind::Memory, "mem_2");
        assert_eq!(open(aad(&other_rid)), Err(CryptoError::Open));
        assert_eq!(
            open(RecordAad {
                base_rev: 4,
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        assert_eq!(
            open(RecordAad {
                edit_id: "0190f1c2-0000-7000-8000-000000000002",
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        assert_eq!(
            open(RecordAad {
                author_device: "0190f1c2-0000-7000-8000-00000000000b",
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        assert_eq!(
            open(RecordAad {
                deleted: true,
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        assert_eq!(
            open(RecordAad {
                kind: VaultKind::Prompt,
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        assert_eq!(
            open(RecordAad {
                user_id: "user-2",
                ..aad(&rid)
            }),
            Err(CryptoError::Open)
        );
        let mut flipped = sealed.ciphertext.clone();
        flipped[0] ^= 1;
        assert_eq!(
            key.open(&aad(&rid), &sealed.nonce, &flipped),
            Err(CryptoError::Open)
        );
        // Another epoch's key, even with the epoch rewritten to match.
        let other = VaultKey::generate(1).unwrap();
        assert_eq!(
            other.open(&aad(&rid), &sealed.nonce, &sealed.ciphertext),
            Err(CryptoError::Open)
        );
    }

    #[test]
    fn padding_hides_the_exact_size() {
        let key = VaultKey::generate(1).unwrap();
        let rid = key.index_key().rid(VaultKind::Memory, "mem_1");
        let short = key.seal(&aad(&rid), b"{}").unwrap();
        let longer = key.seal(&aad(&rid), &[b'x'; 200]).unwrap();
        assert_eq!(short.ciphertext.len(), longer.ciphertext.len());
        assert_eq!(short.ciphertext.len(), VAULT_PAD + 16);
        let past = key.seal(&aad(&rid), &[b'x'; VAULT_PAD]).unwrap();
        assert_eq!(past.ciphertext.len(), 2 * VAULT_PAD + 16);
        // The largest record fits 16 KiB padded; one byte more does not.
        assert!(
            key.seal(&aad(&rid), &vec![b'x'; VAULT_MAX_PADDED - 1])
                .is_ok()
        );
        assert_eq!(
            key.seal(&aad(&rid), &vec![b'x'; VAULT_MAX_PADDED]),
            Err(CryptoError::TooLarge)
        );
    }

    #[test]
    fn padding_round_trips_any_bytes() {
        for len in [0, 1, 254, 255, 256, 257, 1000] {
            let data: Vec<u8> = (0..len).map(|n| (n % 3) as u8).collect();
            let padded = pad_256(&data).unwrap();
            assert_eq!(padded.len() % VAULT_PAD, 0);
            assert_eq!(unpad_256(&padded).unwrap(), data);
        }
        assert_eq!(unpad_256(&[0u8; VAULT_PAD]), Err(CryptoError::Open));
    }

    #[test]
    fn record_ids_are_stable_per_key_and_differ_by_kind() {
        let key = VaultKey::generate(1).unwrap();
        let index = key.index_key();
        let rid = index.rid(VaultKind::Memory, "mem_1");
        assert_eq!(rid.len(), VAULT_RID_LEN);
        assert_eq!(rid, key.index_key().rid(VaultKind::Memory, "mem_1"));
        assert_ne!(rid, index.rid(VaultKind::Prompt, "mem_1"));
        assert_ne!(
            rid,
            VaultKey::generate(1)
                .unwrap()
                .index_key()
                .rid(VaultKind::Memory, "mem_1")
        );
    }

    #[test]
    fn a_key_refuses_another_epochs_slot() {
        let key = VaultKey::generate(2).unwrap();
        assert_eq!(key.seal(&aad("r"), b"{}"), Err(CryptoError::WrongEpoch));
    }
}
