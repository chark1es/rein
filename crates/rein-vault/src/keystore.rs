//! Where a daemon keeps its vault keys (DESIGN §4.2).
//!
//! Next to the Noise identity: the OS keychain when the platform has a
//! working credential store, else a `0600` file encrypted under a sibling
//! `0600` key file ([`rein_transport::keys::write_secret_file`]), the same
//! fallback the transport identity and connect session use. Every epoch the
//! daemon holds is kept (old records still open), with at most one pending
//! candidate: a key made for a genesis or epoch claim whose answer has not
//! come back yet. Kept first, so a crash between the claim and the answer
//! never loses a key the account now depends on.

use std::path::PathBuf;
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rein_protocol::vault_sync::VAULT_KEY_ID_LEN;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{KEY_LEN, VaultKey};

/// The keychain service vault keys are stored under. The account is the
/// vault's `(relay, user)` label.
pub const KEYCHAIN_SERVICE: &str = "rein-vault";

/// Why the keystore failed.
#[derive(Debug, thiserror::Error)]
pub enum KeyStoreError {
    /// The keychain or file failed.
    #[error("vault key store failed: {0}")]
    Backend(String),
    /// What is stored is not a vault key set.
    #[error("stored vault keys are malformed")]
    Malformed,
}

/// Every key a daemon holds for one account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredKeys {
    /// Held epochs, oldest first.
    pub keys: Vec<VaultKey>,
    /// A candidate sent in a claim whose answer has not come back.
    pub pending: Option<VaultKey>,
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
    pending: Option<EncodedKey>,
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

impl StoredKeys {
    /// The serialized form. Sensitive: only a [`VaultKeyStore`] keeps it.
    pub fn encode(&self) -> Zeroizing<String> {
        let encoded = Encoded {
            v: 1,
            keys: self.keys.iter().map(encode_key).collect(),
            pending: self.pending.as_ref().map(encode_key),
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
            pending: encoded.pending.as_ref().map(decode_key).transpose()?,
        })
    }
}

/// Where vault keys persist.
pub trait VaultKeyStore: Send + Sync {
    /// Everything held; empty when nothing is.
    fn load(&self) -> Result<StoredKeys, KeyStoreError>;
    /// Replaces what is held.
    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError>;
    /// Forgets every key (signing out of the account).
    fn clear(&self) -> Result<(), KeyStoreError>;
}

/// An in-memory store, for tests.
#[derive(Default)]
pub struct MemoryVaultKeyStore(Mutex<StoredKeys>);

impl VaultKeyStore for MemoryVaultKeyStore {
    fn load(&self) -> Result<StoredKeys, KeyStoreError> {
        Ok(self.0.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError> {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = keys.clone();
        Ok(())
    }

    fn clear(&self) -> Result<(), KeyStoreError> {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = StoredKeys::default();
        Ok(())
    }
}

/// The `0600` encrypted-file fallback.
#[derive(Clone, Debug)]
pub struct FileVaultKeyStore {
    path: PathBuf,
}

impl FileVaultKeyStore {
    /// A store at `path` (its key file is `<path>.key`).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file's path.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

fn backend(error: rein_transport::keys::KeyStoreError) -> KeyStoreError {
    KeyStoreError::Backend(error.to_string())
}

impl VaultKeyStore for FileVaultKeyStore {
    fn load(&self) -> Result<StoredKeys, KeyStoreError> {
        match rein_transport::keys::read_secret_file(&self.path).map_err(backend)? {
            Some(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let text = std::str::from_utf8(&bytes).map_err(|_| KeyStoreError::Malformed)?;
                StoredKeys::decode(text)
            }
            None => Ok(StoredKeys::default()),
        }
    }

    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError> {
        rein_transport::keys::write_secret_file(&self.path, keys.encode().as_bytes())
            .map_err(backend)
    }

    fn clear(&self) -> Result<(), KeyStoreError> {
        rein_transport::keys::remove_secret_file(&self.path).map_err(backend)
    }
}

/// The OS keychain when it works, else [`FileVaultKeyStore`]. Chosen once,
/// at construction, so keys are never split across two backends.
#[derive(Clone, Debug)]
pub struct KeychainOrFileVaultStore {
    account: Option<String>,
    file: FileVaultKeyStore,
}

impl KeychainOrFileVaultStore {
    /// Opens the store for `account` (the vault's `(relay, user)` label),
    /// with `file_path` used only when no credential store is available.
    pub fn new(account: impl Into<String>, file_path: impl Into<PathBuf>) -> Self {
        let account = keyring::Entry::store_status()
            .is_ok()
            .then(|| account.into());
        Self {
            account,
            file: FileVaultKeyStore::new(file_path),
        }
    }

    /// Which backend was chosen, for diagnostics.
    pub fn backend(&self) -> &'static str {
        if self.account.is_some() {
            "os-keychain"
        } else {
            "encrypted-file"
        }
    }

    fn entry(account: &str) -> Result<keyring::Entry, KeyStoreError> {
        keyring::Entry::new(KEYCHAIN_SERVICE, account)
            .map_err(|error| KeyStoreError::Backend(error.to_string()))
    }
}

impl VaultKeyStore for KeychainOrFileVaultStore {
    fn load(&self) -> Result<StoredKeys, KeyStoreError> {
        let Some(account) = &self.account else {
            return self.file.load();
        };
        match Self::entry(account)?.get_password() {
            Ok(value) => StoredKeys::decode(&Zeroizing::new(value)),
            Err(keyring::Error::NoEntry) => Ok(StoredKeys::default()),
            // A broken keychain must not lose the keys a headless host kept
            // in the file before.
            Err(_) => self.file.load(),
        }
    }

    fn save(&self, keys: &StoredKeys) -> Result<(), KeyStoreError> {
        match &self.account {
            Some(account) => Self::entry(account)?
                .set_password(&keys.encode())
                .map_err(|error| KeyStoreError::Backend(error.to_string())),
            None => self.file.save(keys),
        }
    }

    fn clear(&self) -> Result<(), KeyStoreError> {
        if let Some(account) = &self.account {
            match Self::entry(account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(error) => return Err(KeyStoreError::Backend(error.to_string())),
            }
        }
        self.file.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> StoredKeys {
        StoredKeys {
            keys: vec![
                VaultKey::generate(1).unwrap(),
                VaultKey::generate(2).unwrap(),
            ],
            pending: Some(VaultKey::generate(3).unwrap()),
        }
    }

    #[test]
    fn keys_round_trip_through_their_encoding() {
        let keys = keys();
        assert_eq!(StoredKeys::decode(&keys.encode()).unwrap(), keys);
        assert!(StoredKeys::decode("{\"v\":2,\"keys\":[]}").is_err());
    }

    #[test]
    fn the_fallback_file_is_private_and_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileVaultKeyStore::new(dir.path().join("vault-keys"));
        assert_eq!(store.load().unwrap(), StoredKeys::default());
        let keys = keys();
        store.save(&keys).unwrap();
        assert_eq!(store.load().unwrap(), keys);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                store.path().to_path_buf(),
                dir.path().join("vault-keys.key"),
            ] {
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", path.display());
            }
        }
        // The file never holds a key id or secret in the clear.
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains(&keys.keys[0].key_id_b64()));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), StoredKeys::default());
    }
}
