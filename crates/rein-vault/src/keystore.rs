//! Where a daemon keeps its vault keys (DESIGN §4.2).
//!
//! The key set lives in one `0600` file next to the Noise identity, sealed
//! with XChaCha20-Poly1305 under a 32-byte **file key**. Where the platform
//! has a working credential store, only that file key sits in the OS
//! keychain (64 hex characters, so the Windows credential limit of 2,560
//! bytes never caps how many epochs are kept; review round 1). Elsewhere the
//! file key is a sibling `0600` file, the fallback the transport identity
//! and connect session use ([`rein_transport::keys::write_secret_file`]).
//!
//! Every epoch held is kept (old records still open) until the relay shows
//! it was replaced ([`StoredKeys::reconcile`]); even then it is only
//! *retired*, never deleted, so a wrong listing cannot destroy the only copy
//! of a key, and a key listed again comes back. A key made for a genesis or
//! epoch claim is kept as *pending*, one per epoch, before the claim is
//! sent, so a crash between claim and answer never loses a key the account
//! now depends on, and a later claim of another epoch never overwrites it.
//! A pending candidate the relay lists as its epoch's key won: it is held
//! (final council C P0-2: a claim committed whose answer was lost).
//!
//! Every change is a locked read-modify-write ([`VaultKeyStore::update`]).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rein_protocol::vault_sync::{VAULT_KEY_ID_LEN, VaultKeyInfo};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{KEY_LEN, VaultKey};

/// The keychain service the file key is stored under. The account is the
/// vault's `(relay, user)` label.
pub const KEYCHAIN_SERVICE: &str = "rein-vault";
/// Prefix and associated data of the sealed key file.
const FILE_LABEL: &str = "rein-vault-keys-v1";

/// Why the keystore failed.
#[derive(Debug, thiserror::Error)]
pub enum KeyStoreError {
    /// The keychain or file failed.
    #[error("vault key store failed: {0}")]
    Backend(String),
    /// What is stored is not a vault key set, or it no longer opens.
    #[error("stored vault keys are malformed")]
    Malformed,
}

fn backend(error: impl std::fmt::Display) -> KeyStoreError {
    KeyStoreError::Backend(error.to_string())
}

/// Every key a daemon holds for one account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredKeys {
    /// Held epochs, oldest first.
    pub keys: Vec<VaultKey>,
    /// Candidates sent in claims whose answer has not come back, at most one
    /// per epoch.
    pub pending: Vec<VaultKey>,
    /// Keys the relay showed were replaced (a vault reset, a lost claim),
    /// newest last, at most [`RETIRED_KEPT`]. Never used to seal or open;
    /// kept so a wrong listing destroys nothing (final council C P2-2).
    pub retired: Vec<VaultKey>,
}

/// How many retired keys a daemon keeps.
pub const RETIRED_KEPT: usize = 32;

impl StoredKeys {
    /// The held key of `epoch`.
    pub fn held(&self, epoch: u32) -> Option<&VaultKey> {
        self.keys.iter().find(|key| key.epoch() == epoch)
    }

    /// The pending candidate of `epoch`.
    pub fn pending(&self, epoch: u32) -> Option<&VaultKey> {
        self.pending.iter().find(|key| key.epoch() == epoch)
    }

    /// Keeps `key` as the pending candidate of its epoch.
    pub fn set_pending(&mut self, key: VaultKey) {
        self.pending.retain(|held| held.epoch() != key.epoch());
        self.pending.push(key);
    }

    /// Removes and returns the pending candidate of `epoch`.
    pub fn take_pending(&mut self, epoch: u32) -> Option<VaultKey> {
        let at = self.pending.iter().position(|key| key.epoch() == epoch)?;
        Some(self.pending.remove(at))
    }

    /// Holds `key` as its epoch's key.
    pub fn hold(&mut self, key: VaultKey) {
        self.keys.retain(|held| held.epoch() != key.epoch());
        self.keys.push(key);
        self.keys.sort_by_key(VaultKey::epoch);
    }

    /// Follows the relay's epoch list. Returns whether anything changed.
    ///
    /// - A held key whose epoch is listed with another key id is retired.
    /// - The vault was reset when epoch 1 is listed with another key id, or
    ///   when nothing is listed at all while keys are held (a reset deletes
    ///   every epoch, and nothing else does; final council C P1-9): every
    ///   held key is retired and every pending candidate dropped, so this
    ///   computer claims the new genesis or waits for its wrap.
    /// - A pending candidate listed as its epoch's key won its claim (the
    ///   answer was lost, then a crash or a retry): it is held.
    /// - A retired key listed again as its epoch's key is held again.
    ///
    /// The reset is decided from the keys held before anything is promoted,
    /// so a new genesis this computer claimed never keeps an old epoch 2.
    pub fn reconcile(&mut self, listed: &[VaultKeyInfo]) -> bool {
        let listed_id = |epoch: u32| {
            listed
                .iter()
                .find(|info| info.epoch == epoch)
                .map(|info| info.key_id.clone())
        };
        let listed_as = |key: &VaultKey| listed_id(key.epoch()) == Some(key.key_id_b64());
        let reset = matches!(
            (listed_id(1), self.held(1)),
            (Some(id), Some(key)) if id != key.key_id_b64()
        ) || (listed.is_empty() && !self.keys.is_empty());
        let keep = |key: &VaultKey| match listed_id(key.epoch()) {
            Some(id) => id == key.key_id_b64(),
            None => !reset,
        };
        let mut changed = false;
        let (kept, gone): (Vec<VaultKey>, Vec<VaultKey>) = std::mem::take(&mut self.keys)
            .into_iter()
            .partition(|key| keep(key));
        self.keys = kept;
        if !gone.is_empty() {
            changed = true;
            for key in gone {
                self.retire(key);
            }
        }
        let before = self.pending.len();
        self.pending.retain(|key| keep(key));
        changed |= before != self.pending.len();
        // Won claims and keys listed again.
        let won: Vec<VaultKey> = self
            .pending
            .iter()
            .filter(|key| listed_as(key))
            .cloned()
            .collect();
        for key in won {
            self.take_pending(key.epoch());
            if self.held(key.epoch()).is_none() {
                self.hold(key);
            }
            changed = true;
        }
        let back: Vec<VaultKey> = self
            .retired
            .iter()
            .filter(|key| listed_as(key))
            .cloned()
            .collect();
        for key in back {
            self.retired
                .retain(|old| !(old.epoch() == key.epoch() && old.key_id() == key.key_id()));
            if self.held(key.epoch()).is_none() {
                self.hold(key);
                changed = true;
            }
        }
        changed
    }

    /// Keeps `key` among the retired keys (once), dropping the oldest past
    /// [`RETIRED_KEPT`].
    fn retire(&mut self, key: VaultKey) {
        if self
            .retired
            .iter()
            .any(|old| old.epoch() == key.epoch() && old.key_id() == key.key_id())
        {
            return;
        }
        self.retired.push(key);
        let extra = self.retired.len().saturating_sub(RETIRED_KEPT);
        self.retired.drain(..extra);
    }

    /// The serialized form. Sensitive: only a [`VaultKeyStore`] keeps it.
    pub fn encode(&self) -> Zeroizing<String> {
        let encoded = Encoded {
            v: 1,
            keys: self.keys.iter().map(encode_key).collect(),
            pending: self.pending.iter().map(encode_key).collect(),
            retired: self.retired.iter().map(encode_key).collect(),
        };
        Zeroizing::new(serde_json::to_string(&encoded).expect("vault keys serialize"))
    }

    /// Parses [`Self::encode`].
    pub fn decode(value: &str) -> Result<Self, KeyStoreError> {
        let encoded: Encoded = serde_json::from_str(value).map_err(|_| KeyStoreError::Malformed)?;
        if encoded.v != 1 {
            return Err(KeyStoreError::Malformed);
        }
        Ok(Self {
            keys: encoded
                .keys
                .iter()
                .map(decode_key)
                .collect::<Result<_, _>>()?,
            pending: encoded
                .pending
                .iter()
                .map(decode_key)
                .collect::<Result<_, _>>()?,
            retired: encoded
                .retired
                .iter()
                .map(decode_key)
                .collect::<Result<_, _>>()?,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct EncodedKey {
    epoch: u32,
    key_id: String,
    secret: String,
}

#[derive(Serialize, Deserialize)]
struct Encoded {
    v: u32,
    keys: Vec<EncodedKey>,
    #[serde(default)]
    pending: Vec<EncodedKey>,
    #[serde(default)]
    retired: Vec<EncodedKey>,
}

fn encode_key(key: &VaultKey) -> EncodedKey {
    EncodedKey {
        epoch: key.epoch(),
        key_id: URL_SAFE_NO_PAD.encode(key.key_id()),
        secret: URL_SAFE_NO_PAD.encode(key.secret()),
    }
}

fn decode_key(key: &EncodedKey) -> Result<VaultKey, KeyStoreError> {
    let key_id: [u8; VAULT_KEY_ID_LEN] = URL_SAFE_NO_PAD
        .decode(&key.key_id)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(KeyStoreError::Malformed)?;
    let secret = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(&key.secret)
            .map_err(|_| KeyStoreError::Malformed)?,
    );
    let secret: [u8; KEY_LEN] = secret
        .as_slice()
        .try_into()
        .map_err(|_| KeyStoreError::Malformed)?;
    Ok(VaultKey::from_parts(key.epoch, key_id, secret))
}

/// Where vault keys persist.
///
/// Callers change keys only through [`Self::update`], which holds the
/// store's lock across the read and the write, so two lifecycle calls never
/// lose each other's change. (The daemon also runs one vault sync task.)
pub trait VaultKeyStore: Send + Sync {
    /// Everything held; empty when nothing is.
    fn load(&self) -> Result<StoredKeys, KeyStoreError>;
    /// Replaces what is held.
    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError>;
    /// Forgets every key (signing out of the account).
    fn clear(&self) -> Result<(), KeyStoreError>;
    /// The lock [`Self::update`] holds.
    fn write_lock(&self) -> MutexGuard<'_, ()>;

    /// Reads, changes and writes the key set under the store's lock, and
    /// returns what was written.
    fn update(&self, change: &mut dyn FnMut(&mut StoredKeys)) -> Result<StoredKeys, KeyStoreError> {
        let _guard = self.write_lock();
        let mut keys = self.load()?;
        change(&mut keys);
        self.save(&keys)?;
        Ok(keys)
    }
}

fn guard(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// An in-memory store, for tests.
#[derive(Default)]
pub struct MemoryVaultKeyStore {
    keys: Mutex<StoredKeys>,
    lock: Mutex<()>,
}

impl VaultKeyStore for MemoryVaultKeyStore {
    fn load(&self) -> Result<StoredKeys, KeyStoreError> {
        Ok(self.keys.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError> {
        *self.keys.lock().unwrap_or_else(|p| p.into_inner()) = keys.clone();
        Ok(())
    }

    fn clear(&self) -> Result<(), KeyStoreError> {
        self.save(&StoredKeys::default())
    }

    fn write_lock(&self) -> MutexGuard<'_, ()> {
        guard(&self.lock)
    }
}

/// The key set sealed under a file key, in a `0600` file written whole
/// (temporary file, then rename).
#[derive(Clone, Debug)]
pub struct SealedKeyFile {
    path: PathBuf,
}

impl SealedKeyFile {
    /// The file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file exists.
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// The key set, empty when the file does not exist.
    pub fn load(&self, file_key: &[u8; KEY_LEN]) -> Result<StoredKeys, KeyStoreError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => Zeroizing::new(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoredKeys::default());
            }
            Err(error) => return Err(backend(error)),
        };
        let mut parts = text.trim().split(':');
        if parts.next() != Some(FILE_LABEL) {
            return Err(KeyStoreError::Malformed);
        }
        let nonce = parts
            .next()
            .and_then(hex_decode)
            .filter(|nonce| nonce.len() == 24)
            .ok_or(KeyStoreError::Malformed)?;
        let ciphertext = parts
            .next()
            .and_then(hex_decode)
            .ok_or(KeyStoreError::Malformed)?;
        let plaintext = Zeroizing::new(
            XChaCha20Poly1305::new(file_key.into())
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: FILE_LABEL.as_bytes(),
                    },
                )
                .map_err(|_| KeyStoreError::Malformed)?,
        );
        StoredKeys::decode(std::str::from_utf8(&plaintext).map_err(|_| KeyStoreError::Malformed)?)
    }

    /// Writes the key set.
    pub fn save(&self, file_key: &[u8; KEY_LEN], keys: &StoredKeys) -> Result<(), KeyStoreError> {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(backend)?;
        let plaintext = keys.encode();
        let ciphertext = XChaCha20Poly1305::new(file_key.into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: FILE_LABEL.as_bytes(),
                },
            )
            .map_err(backend)?;
        let body = format!(
            "{FILE_LABEL}:{}:{}",
            hex_encode(&nonce),
            hex_encode(&ciphertext)
        );
        write_private(&self.path, body.as_bytes())
    }

    /// Removes the file.
    pub fn remove(&self) -> Result<(), KeyStoreError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(backend(error)),
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// Writes `bytes` to `path` whole: a `0600` temporary file beside it,
/// synced, then renamed over it.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), KeyStoreError> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(backend)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(backend)?;
    file.write_all(bytes).map_err(backend)?;
    file.sync_all().map_err(backend)?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(backend)
}

/// Where the file key comes from.
#[derive(Clone, Debug)]
enum FileKey {
    /// The OS keychain, under [`KEYCHAIN_SERVICE`] and this account.
    Keychain(String),
    /// A sibling `0600` file (`<path>.key`, encrypted by
    /// [`rein_transport::keys::write_secret_file`]).
    Sibling(PathBuf),
}

/// The sealed key file, with its file key in the OS keychain when the
/// platform has a working credential store, else in a sibling `0600` file.
/// The backend is chosen once, at construction.
#[derive(Debug)]
pub struct KeychainOrFileVaultStore {
    file: SealedKeyFile,
    key: FileKey,
    lock: Mutex<()>,
}

impl KeychainOrFileVaultStore {
    /// Opens the store for `account` (the vault's `(relay, user)` label) at
    /// `file_path`.
    pub fn new(account: impl Into<String>, file_path: impl Into<PathBuf>) -> Self {
        let file = SealedKeyFile::new(file_path);
        let key = if keyring::Entry::store_status().is_ok() {
            FileKey::Keychain(account.into())
        } else {
            FileKey::Sibling(sibling(file.path()))
        };
        Self {
            file,
            key,
            lock: Mutex::new(()),
        }
    }

    /// The store at `file_path` with its file key in a sibling file, never
    /// the keychain.
    pub fn file_only(file_path: impl Into<PathBuf>) -> Self {
        let file = SealedKeyFile::new(file_path);
        let key = FileKey::Sibling(sibling(file.path()));
        Self {
            file,
            key,
            lock: Mutex::new(()),
        }
    }

    /// Which backend holds the file key, for diagnostics.
    pub fn backend(&self) -> &'static str {
        match self.key {
            FileKey::Keychain(_) => "os-keychain",
            FileKey::Sibling(_) => "encrypted-file",
        }
    }

    /// The sealed key file.
    pub fn file(&self) -> &SealedKeyFile {
        &self.file
    }

    /// Moves the file key into the keychain when an earlier start had none and
    /// kept it beside the file: over SSH, say, before anybody logged in at the
    /// desktop. Without it the held keys would read as malformed.
    fn adopt_sibling(&self) -> Result<(), KeyStoreError> {
        let FileKey::Keychain(account) = &self.key else {
            return Ok(());
        };
        let beside = sibling(self.file.path());
        if !self.file.exists() || !beside.exists() {
            return Ok(());
        }
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(backend)?;
        match entry.get_password() {
            Err(keyring::Error::NoEntry) => {}
            Ok(_) => return Ok(()),
            Err(error) => return Err(backend(error)),
        }
        let Some(bytes) = rein_transport::keys::read_secret_file(&beside).map_err(backend)? else {
            return Ok(());
        };
        let text = Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned());
        // The copy beside the file stays: a later start may be without a
        // keychain again.
        entry.set_password(text.trim()).map_err(backend)
    }

    /// The file key, made and kept when `create` and none exists. A read
    /// error is an error, never "no key": a later save would replace every
    /// held epoch (review round 1).
    fn file_key(&self, create: bool) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, KeyStoreError> {
        let stored: Option<Zeroizing<String>> = match &self.key {
            FileKey::Keychain(account) => {
                let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(backend)?;
                match entry.get_password() {
                    Ok(value) => Some(Zeroizing::new(value)),
                    Err(keyring::Error::NoEntry) => None,
                    Err(error) => return Err(backend(error)),
                }
            }
            FileKey::Sibling(path) => rein_transport::keys::read_secret_file(path)
                .map_err(backend)?
                .map(|bytes| Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned())),
        };
        if let Some(text) = stored {
            let bytes = Zeroizing::new(hex_decode(text.trim()).ok_or(KeyStoreError::Malformed)?);
            let key: [u8; KEY_LEN] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| KeyStoreError::Malformed)?;
            return Ok(Some(Zeroizing::new(key)));
        }
        if !create {
            return Ok(None);
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(key.as_mut()).map_err(backend)?;
        let text = Zeroizing::new(hex_encode(key.as_ref()));
        match &self.key {
            FileKey::Keychain(account) => keyring::Entry::new(KEYCHAIN_SERVICE, account)
                .and_then(|entry| entry.set_password(&text))
                .map_err(backend)?,
            FileKey::Sibling(path) => {
                rein_transport::keys::write_secret_file(path, text.as_bytes()).map_err(backend)?
            }
        }
        Ok(Some(key))
    }
}

fn sibling(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(".filekey");
    PathBuf::from(value)
}

impl VaultKeyStore for KeychainOrFileVaultStore {
    fn load(&self) -> Result<StoredKeys, KeyStoreError> {
        self.adopt_sibling()?;
        match self.file_key(false)? {
            Some(key) => self.file.load(&key),
            // A file sealed under a key nobody holds any more: an error, so
            // nothing overwrites it with an empty set.
            None if self.file.exists() => Err(KeyStoreError::Malformed),
            None => Ok(StoredKeys::default()),
        }
    }

    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError> {
        self.adopt_sibling()?;
        let key = self
            .file_key(true)?
            .ok_or_else(|| KeyStoreError::Backend("no file key".into()))?;
        self.file.save(&key, keys)
    }

    fn clear(&self) -> Result<(), KeyStoreError> {
        self.file.remove()?;
        match &self.key {
            FileKey::Keychain(account) => {
                match keyring::Entry::new(KEYCHAIN_SERVICE, account)
                    .map_err(backend)?
                    .delete_credential()
                {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(error) => Err(backend(error)),
                }
            }
            FileKey::Sibling(path) => {
                rein_transport::keys::remove_secret_file(path).map_err(backend)
            }
        }
    }

    fn write_lock(&self) -> MutexGuard<'_, ()> {
        guard(&self.lock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(epochs: u32) -> StoredKeys {
        StoredKeys {
            keys: (1..=epochs)
                .map(|epoch| VaultKey::generate(epoch).unwrap())
                .collect(),
            pending: vec![VaultKey::generate(epochs + 1).unwrap()],
            retired: vec![VaultKey::generate(1).unwrap()],
        }
    }

    #[test]
    fn keys_round_trip_through_their_encoding() {
        let keys = keys(2);
        assert_eq!(StoredKeys::decode(&keys.encode()).unwrap(), keys);
        assert!(StoredKeys::decode("{\"v\":2,\"keys\":[]}").is_err());
    }

    /// Review round 1 (P1-3): the keychain holds only the 32-byte file key,
    /// so 64 epochs (or any number) stay far under Windows' 2,560-byte
    /// credential limit, and the sealed file holds them all.
    #[test]
    fn many_epochs_never_reach_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let file = SealedKeyFile::new(dir.path().join("vault-keys"));
        let mut file_key = [0u8; KEY_LEN];
        getrandom::fill(&mut file_key).unwrap();
        let held = keys(64);
        file.save(&file_key, &held).unwrap();
        assert_eq!(file.load(&file_key).unwrap(), held);
        let in_keychain = hex_encode(&file_key);
        assert!(in_keychain.encode_utf16().count() * 2 < 2560);
        assert_eq!(in_keychain.len(), 64);
        // Another file key does not open it.
        assert!(file.load(&[7u8; KEY_LEN]).is_err());
    }

    #[test]
    fn the_fallback_files_are_private_and_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeychainOrFileVaultStore::file_only(dir.path().join("vault-keys"));
        assert_eq!(store.load().unwrap(), StoredKeys::default());
        let held = keys(3);
        store.save(&held).unwrap();
        assert_eq!(store.load().unwrap(), held);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["vault-keys", "vault-keys.filekey", "vault-keys.filekey.key"] {
                let path = dir.path().join(name);
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", path.display());
            }
        }
        let raw = std::fs::read_to_string(store.file().path()).unwrap();
        assert!(!raw.contains(&held.keys[0].key_id_b64()));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), StoredKeys::default());
    }

    /// Review round 1 (P2-3): a key file whose file key is gone is an
    /// error, never an empty set a save would write over.
    #[test]
    fn a_lost_file_key_is_an_error_not_an_empty_set() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeychainOrFileVaultStore::file_only(dir.path().join("vault-keys"));
        store.save(&keys(1)).unwrap();
        rein_transport::keys::remove_secret_file(&dir.path().join("vault-keys.filekey")).unwrap();
        assert!(store.load().is_err());
        assert!(store.update(&mut |_| {}).is_err());
    }

    fn info(key: &VaultKey) -> VaultKeyInfo {
        VaultKeyInfo {
            epoch: key.epoch(),
            key_id: key.key_id_b64(),
            created_by: None,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn reconcile_retires_only_replaced_epochs() {
        let mut held = keys(2);
        held.retired.clear();
        let (one, two) = (held.keys[0].clone(), held.keys[1].clone());
        // A matching list changes nothing.
        assert!(!held.reconcile(&[info(&one), info(&two)]));
        // The pending epoch-3 candidate lost to another key: it goes.
        let other3 = VaultKey::generate(3).unwrap();
        assert!(held.reconcile(&[info(&one), info(&two), info(&other3)]));
        assert!(held.pending.is_empty());
        assert_eq!(held.keys.len(), 2);
        // The vault was reset: a new epoch 1, so every old key is retired,
        // never deleted (final council C P2-2).
        let new1 = VaultKey::generate(1).unwrap();
        assert!(held.reconcile(&[info(&new1)]));
        assert!(held.keys.is_empty());
        assert_eq!(held.retired, vec![one.clone(), two.clone()]);
        // A listing that names the old keys again brings them back.
        assert!(held.reconcile(&[info(&one), info(&two)]));
        assert_eq!(held.keys, vec![one, two]);
        assert!(held.retired.is_empty());
        // Retired keys survive the encoding.
        held.retire(new1);
        assert_eq!(StoredKeys::decode(&held.encode()).unwrap(), held);
    }

    /// Final council C P1-9: a reset deletes every epoch, so an empty list
    /// while keys are held is a reset: the keys are retired and this
    /// computer claims the new genesis instead of pushing on a dead key.
    #[test]
    fn an_empty_list_while_keys_are_held_is_a_reset() {
        let mut held = keys(2);
        held.retired.clear();
        assert!(held.reconcile(&[]));
        assert!(held.keys.is_empty() && held.pending.is_empty());
        assert_eq!(held.retired.len(), 2);
        // With nothing held, an empty list is a new account: no change.
        let mut fresh = StoredKeys::default();
        fresh.set_pending(VaultKey::generate(1).unwrap());
        assert!(!fresh.reconcile(&[]));
        assert!(fresh.pending(1).is_some());
    }

    /// Final council C P0-2: a claim the relay stored whose answer was lost
    /// leaves the candidate pending; once the relay lists it as its epoch's
    /// key, it is held, for a genesis and for a rotation alike.
    #[test]
    fn a_pending_candidate_the_relay_lists_is_held() {
        let mut held = StoredKeys::default();
        let one = VaultKey::generate(1).unwrap();
        held.set_pending(one.clone());
        assert!(held.reconcile(&[info(&one)]));
        assert_eq!(held.held(1), Some(&one));
        assert!(held.pending.is_empty());
        let two = VaultKey::generate(2).unwrap();
        held.set_pending(two.clone());
        // Not listed yet: still pending.
        assert!(!held.reconcile(&[info(&one)]));
        assert_eq!(held.pending(2), Some(&two));
        assert!(held.reconcile(&[info(&one), info(&two)]));
        assert_eq!(held.held(2), Some(&two));
        assert!(held.pending.is_empty());
    }

    #[test]
    fn pending_candidates_are_kept_per_epoch() {
        let mut held = StoredKeys::default();
        let one = VaultKey::generate(1).unwrap();
        held.set_pending(one.clone());
        held.set_pending(VaultKey::generate(2).unwrap());
        assert_eq!(held.pending(1), Some(&one));
        assert_eq!(held.take_pending(1), Some(one));
        assert!(held.pending(2).is_some());
    }
}
