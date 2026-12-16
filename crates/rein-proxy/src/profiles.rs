//! Profile metadata, per-harness toggles and secret references.
//!
//! Secrets live in the [`SecretStore`]. `proxy-profiles.json` holds ids,
//! labels, base URLs, the default flag and harness toggles, in the layout
//! older daemons read and write; `proxy-access-keys.json` beside it holds
//! each profile's access-key ids and labels and the key each harness chose.
//!
//! A profile holds an ordered list of client access keys. Each harness toggle
//! may name the key it uses; a toggle that names none (or a key that was
//! removed) uses the profile's first key. Files written before access keys
//! existed held one `api-key` secret per profile: [`ProfileStore::open`]
//! turns it into a key labelled "Default" whose id, `k0`, keeps the old
//! secret name, so nothing is re-encrypted and an older daemon still finds it.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rein_protocol::{
    HarnessKind, ProxyAccessKey, ProxyAccessKeyDraft, ProxyCapabilities, ProxyHarnessOverride,
    ProxyProfile, ProxyProfileDraft, ProxyProfileId, ProxyProfilePatch,
};
use serde::{Deserialize, Serialize};

use crate::error::{ProxyError, ProxyErrorKind};
use crate::secret::SecretStore;

const METADATA_FILE: &str = "proxy-profiles.json";
/// Access keys and the key each harness chose. Older daemons never read or
/// write it, so a downgrade cannot drop a key.
const KEYS_FILE: &str = "proxy-access-keys.json";
const MANAGEMENT_SECRET: &str = "management-key";
const API_SECRET: &str = "api-key";
/// A profile file that may carry access keys in itself: what rein wrote
/// before the key file existed. Read, never written.
const METADATA_VERSION: u32 = 1;
/// The first key a profile ever gets. Its secret keeps the name the single
/// pre-access-key secret had.
const FIRST_KEY_ID: &str = "k0";
/// Label of a key created from a lone `api_key` (or migrated from one).
const DEFAULT_KEY_LABEL: &str = "Default";
/// Longest access-key label, in characters.
pub const MAX_KEY_LABEL_CHARS: usize = 64;

/// One stored harness toggle.
///
/// Files written before rein stopped choosing models carry a
/// `default_model` here; unknown fields are ignored, so they still load and
/// the next write drops it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredHarness {
    #[serde(default)]
    enabled: bool,
    /// The access key this harness uses; `None` is the profile's first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    access_key: Option<String>,
}

/// One stored access key. The secret is in the secret store.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredKey {
    id: String,
    label: String,
}

/// One stored profile. No secrets.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredProfile {
    id: String,
    name: String,
    base_url: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    harnesses: BTreeMap<String, StoredHarness>,
    #[serde(default)]
    access_keys: Vec<StoredKey>,
    /// Numbers the next access key; ids are never reused.
    #[serde(default)]
    next_key: u64,
    /// Removed keys whose secrets may outlive them (a keychain that refused
    /// the delete). Each start retries the delete; while `k0` is listed, its
    /// `api-key` secret is not read as an older daemon setting a key. Kept in
    /// the key file.
    #[serde(skip)]
    pending_deletes: Vec<PendingDelete>,
}

/// A removed key whose secret is still to be deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingDelete {
    /// The removed key's id.
    key: String,
    /// SHA-256 (hex) of the secret it had when it was removed, never the
    /// secret itself. Only a secret with this digest is deleted, so a new
    /// key an older daemon stored under the same name is left alone. `None`
    /// when the secret could not be read then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

/// The hex SHA-256 of a secret, for [`PendingDelete::sha256`].
fn digest(secret: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(secret.as_bytes()))
}

impl StoredProfile {
    /// The id for a new key. A profile's first key is always `k0`, whose
    /// secret has the name a daemon from before access keys reads, so a
    /// downgrade keeps it; later keys count up and are never reused.
    fn new_key_id(&mut self) -> String {
        if self.access_keys.is_empty() {
            // A `k0` this profile had before is gone (its harness choices were
            // reset with it); the new secret replaces whatever is left of it.
            self.pending_deletes
                .retain(|pending| pending.key != FIRST_KEY_ID);
            self.next_key = self.next_key.max(1);
            return FIRST_KEY_ID.to_owned();
        }
        let id = format!("k{}", self.next_key.max(1));
        self.next_key = self.next_key.max(1) + 1;
        id
    }

    /// The toggle's key if it still exists, else the first key.
    fn effective_key(&self, requested: Option<&str>) -> Option<String> {
        requested
            .and_then(|id| self.access_keys.iter().find(|key| key.id == id))
            .or_else(|| self.access_keys.first())
            .map(|key| key.id.clone())
    }
}

/// What the store keeps in memory, read from `proxy-profiles.json`. The
/// key fields are read for files that kept keys in themselves; the store
/// writes them to `proxy-access-keys.json` instead.
#[derive(Clone, Debug, Default, Deserialize)]
struct StoredState {
    /// 1 when the file carries access keys in itself, else 0.
    #[serde(default)]
    version: u32,
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    profiles: Vec<StoredProfile>,
    /// See `KeyFile::detached`.
    #[serde(skip)]
    detached: BTreeMap<String, KeyEntry>,
}

/// One access key with its secret resolved, used internally.
#[derive(Clone)]
pub struct ResolvedKey {
    /// Key id, unique within the profile.
    pub id: String,
    /// Label.
    pub label: String,
    /// The secret, when it was read and the store has it. Only the keys a
    /// caller needs are read (see [`ProfileStore::get`] and
    /// [`ProfileStore::active_for`]).
    pub secret: Option<String>,
    /// Whether the store has a secret for this key, read or not.
    pub has_secret: bool,
    /// The secret was asked for and the store could not answer (a locked
    /// keychain), as opposed to having none.
    pub unreadable: bool,
}

impl std::fmt::Debug for ResolvedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedKey")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("has_secret", &self.has_secret)
            .finish()
    }
}

/// A profile with its secrets resolved, used internally.
#[derive(Clone)]
pub struct ResolvedProfile {
    /// Profile id.
    pub id: ProxyProfileId,
    /// Label.
    pub name: String,
    /// Root URL, no trailing slash.
    pub base_url: String,
    /// Default flag.
    pub default: bool,
    /// Management key, when read and stored.
    pub management_key: Option<String>,
    /// Whether a management key is stored, read or not.
    pub has_management_key: bool,
    /// Client access keys, in order.
    pub access_keys: Vec<ResolvedKey>,
    /// Per-harness toggles.
    pub harnesses: Vec<ProxyHarnessOverride>,
}

impl std::fmt::Debug for ResolvedProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("default", &self.default)
            .field("has_management_key", &self.has_management_key)
            .field("access_keys", &self.access_keys)
            .field("harnesses", &self.harnesses)
            .finish()
    }
}

impl ResolvedProfile {
    /// The key `id` names, or the first key when `id` is `None` or names no
    /// key on this profile.
    #[must_use]
    pub fn access_key(&self, id: Option<&str>) -> Option<&ResolvedKey> {
        id.and_then(|id| self.access_keys.iter().find(|key| key.id == id))
            .or_else(|| self.access_keys.first())
    }

    /// The key the `kind` toggle uses.
    #[must_use]
    pub fn key_for(&self, kind: HarnessKind) -> Option<&ResolvedKey> {
        let chosen = self
            .harnesses
            .iter()
            .find(|entry| entry.harness == kind)
            .and_then(|entry| entry.access_key.as_deref());
        self.access_key(chosen)
    }

    /// The first key's secret.
    #[must_use]
    pub fn api_key(&self) -> Option<&str> {
        self.access_keys.first()?.secret.as_deref()
    }

    /// Whether any access key has a stored secret.
    #[must_use]
    pub fn has_api_key(&self) -> bool {
        self.access_keys.iter().any(|key| key.has_secret)
    }

    /// The client-facing projection, without secrets.
    #[must_use]
    pub fn public(&self, capabilities: Option<ProxyCapabilities>) -> ProxyProfile {
        ProxyProfile {
            id: self.id.clone(),
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            default: self.default,
            has_management_key: self.has_management_key,
            has_api_key: self.has_api_key(),
            access_keys: self
                .access_keys
                .iter()
                .map(|key| ProxyAccessKey {
                    id: key.id.clone(),
                    label: key.label.clone(),
                    has_secret: Some(key.has_secret),
                })
                .collect(),
            harnesses: self.harnesses.clone(),
            capabilities,
        }
    }
}

/// The harness a session should use a proxy for.
#[derive(Clone)]
pub struct ActiveOverride {
    /// Profile that owns the toggle. Only this harness's key secret is read
    /// (a session start costs one secret read); the management key and the
    /// other keys' secrets are left unread, and their `has_*` flags say only
    /// what is already known.
    pub profile: ResolvedProfile,
    /// The harness toggle.
    pub harness: ProxyHarnessOverride,
}

impl ActiveOverride {
    /// The access key this harness uses.
    #[must_use]
    pub fn key(&self) -> Option<&ResolvedKey> {
        self.profile.access_key(self.harness.access_key.as_deref())
    }
}

/// Which profile and access key route one harness, read without secrets.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProxyRoute {
    /// Profile whose toggle is on.
    pub profile_id: ProxyProfileId,
    /// The key the toggle uses, by id; `None` when the profile has no key.
    pub access_key: Option<String>,
}

/// Persists profile metadata and resolves secrets on demand.
#[derive(Debug)]
pub struct ProfileStore {
    path: PathBuf,
    keys_path: PathBuf,
    state: RwLock<StoredState>,
    secrets: CachedSecrets,
    pub(crate) files: Option<crate::HarnessFiles>,
}

/// The secret store, remembering which secrets exist.
///
/// Listing profiles needs only whether each key has a secret, and a session
/// needs only its own key, so the plaintext is read on demand; presence is
/// remembered from every read and forgotten on every write or delete made
/// through here (the only writer while the daemon holds its data directory).
/// A read that fails is not remembered, so a locked keychain is asked again.
struct CachedSecrets {
    inner: Arc<dyn SecretStore>,
    present: std::sync::Mutex<HashMap<String, bool>>,
}

impl std::fmt::Debug for CachedSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedSecrets")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl CachedSecrets {
    fn new(inner: Arc<dyn SecretStore>) -> Self {
        Self {
            inner,
            present: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        self.present
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, name: &str) -> Result<Option<String>, ProxyError> {
        let value = self.inner.get(name)?;
        self.cache().insert(name.to_owned(), value.is_some());
        Ok(value)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), ProxyError> {
        self.cache().remove(name);
        let result = self.inner.set(name, value);
        self.cache().remove(name);
        result
    }

    fn delete(&self, name: &str) -> Result<(), ProxyError> {
        self.cache().remove(name);
        let result = self.inner.delete(name);
        self.cache().remove(name);
        result
    }

    /// Whether a secret is stored, without keeping its value. A store that
    /// cannot answer reads as "not stored" and is asked again next time.
    fn has(&self, name: &str) -> bool {
        if let Some(present) = self.known(name) {
            return present;
        }
        self.get(name).ok().flatten().is_some()
    }

    /// What is remembered about a secret, without asking the store.
    fn known(&self, name: &str) -> Option<bool> {
        self.cache().get(name).copied()
    }
}

/// Which secrets a resolve reads.
#[derive(Clone, Copy)]
enum Load<'a> {
    /// Every key and the management key: probes and catalogue reads.
    Everything,
    /// Only whether they exist: the client-facing list.
    Presence,
    /// One key (the first when `None` or unknown), nothing else: a session.
    Key(Option<&'a str>),
}

/// The profile file as rein wrote it before access keys: an older daemon
/// reads and rewrites exactly this, so nothing about keys is kept in it.
#[derive(Serialize)]
struct MainFile<'a> {
    next_id: u64,
    profiles: Vec<MainProfile<'a>>,
}

#[derive(Serialize)]
struct MainProfile<'a> {
    id: &'a str,
    name: &'a str,
    base_url: &'a str,
    default: bool,
    harnesses: BTreeMap<&'a str, MainHarness>,
}

#[derive(Serialize)]
struct MainHarness {
    enabled: bool,
}

/// `proxy-access-keys.json`: each profile's access keys and the key each
/// harness chose, kept apart from the profile file so an older daemon that
/// rewrites that file cannot drop them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct KeyFile {
    #[serde(default)]
    profiles: BTreeMap<String, KeyEntry>,
    /// Entries kept while `proxy-profiles.json` was missing (deleted, or
    /// not yet restored from a backup): nothing proves their profiles were
    /// removed, so their secrets stay. A profile with the same id in a later
    /// profile file takes its entry back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    detached: BTreeMap<String, KeyEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct KeyEntry {
    /// Numbers the next access key; ids are never reused.
    #[serde(default)]
    next_key: u64,
    #[serde(default)]
    keys: Vec<StoredKey>,
    /// Harness slug → the id of the key it chose.
    #[serde(default)]
    harnesses: BTreeMap<String, String>,
    /// See `StoredProfile::pending_deletes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_deletes: Vec<PendingDelete>,
    /// Read from key files written before `pending_deletes`: a removed `k0`
    /// whose secret delete failed, with no digest.
    #[serde(default, skip_serializing)]
    first_key_retired: bool,
}

/// Which file a write lands first.
#[derive(Clone, Copy)]
enum WriteOrder {
    /// Keys before the profile file: a profile is never saved naming keys
    /// the key file does not have yet.
    KeysFirst,
    /// The profile file first: a removed profile disappears before its keys
    /// do, and a key-file entry left behind is cleaned up on the next open.
    ProfilesFirst,
}

impl ProfileStore {
    /// Opens the metadata files, creating an empty store when absent.
    ///
    /// Profiles live in `proxy-profiles.json`, in the layout older daemons
    /// read and write; access keys and the key each harness chose live in
    /// `proxy-access-keys.json` beside it. The two are reconciled here, so a
    /// profile file an older daemon rewrote loses no key (see
    /// [`Self::reconcile`]). Anything reconciled is written back; a failed
    /// write is retried by the next change.
    pub fn open(dir: impl AsRef<Path>, secrets: Arc<dyn SecretStore>) -> Result<Self, ProxyError> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir).map_err(|_| {
            ProxyError::new(
                ProxyErrorKind::Secret,
                "could not create the proxy profile directory",
            )
        })?;
        let path = dir.join(METADATA_FILE);
        let keys_path = dir.join(KEYS_FILE);
        let read: Option<StoredState> = read_json(&path, METADATA_FILE)?;
        let profiles_read = read.is_some();
        let state = read.unwrap_or_default();
        let keys: Option<KeyFile> = read_json(&keys_path, KEYS_FILE)?;
        let store = Self {
            path,
            keys_path,
            state: RwLock::new(state),
            secrets: CachedSecrets::new(secrets),
            files: None,
        };
        store.reconcile(keys, profiles_read);
        Ok(store)
    }

    /// Brings the profile file and the key file into one state.
    ///
    /// - A profile with a key-file entry takes its keys and choices from it.
    /// - A profile without one is either from a profile file that kept keys
    ///   in itself (rein before the key file), whose keys move over, or one
    ///   written by a daemon from before access keys (or added by one after
    ///   a downgrade): its `api-key` secret becomes key `k0`, "Default".
    /// - A key-file entry whose profile is gone was removed by an older
    ///   daemon: the entry goes, and so do the secrets of its keys other
    ///   than `k0` (the older daemon already deleted `api-key`).
    /// - `k0` follows the `api-key` secret, which an older daemon may have
    ///   replaced, cleared or set: it is dropped only when the store says the
    ///   secret is gone (a read error keeps it), and comes back, first, when
    ///   the secret is there but the key is not.
    ///
    /// Profile ids come from `next_id`, which every daemon version only ever
    /// increments, so an entry left by a removed profile cannot be taken for
    /// a new profile with the same id.
    ///
    /// Only a profile file that was read says a profile is gone. When it is
    /// missing (`profiles_read` is false), no secret is deleted: the entries
    /// are kept aside as detached, and `next_id` moves past them so a new
    /// profile cannot take one of their ids.
    fn reconcile(&self, keys: Option<KeyFile>, profiles_read: bool) {
        let mut state = self.write();
        let had_key_file = keys.is_some();
        let key_file = keys.unwrap_or_default();
        let mut entries = key_file.profiles;
        let mut detached = key_file.detached;
        let in_file = state.version >= METADATA_VERSION;
        let mut changed = !had_key_file && !state.profiles.is_empty();
        for profile in &mut state.profiles {
            let entry = match entries.remove(&profile.id) {
                Some(entry) => Some(entry),
                None => detached.remove(&profile.id).inspect(|_| changed = true),
            };
            match entry {
                Some(entry) => {
                    profile.access_keys = entry.keys;
                    profile.next_key = entry.next_key;
                    profile.pending_deletes = entry.pending_deletes;
                    changed |= entry.first_key_retired;
                    if entry.first_key_retired
                        && !profile
                            .pending_deletes
                            .iter()
                            .any(|pending| pending.key == FIRST_KEY_ID)
                    {
                        profile.pending_deletes.push(PendingDelete {
                            key: FIRST_KEY_ID.into(),
                            sha256: None,
                        });
                    }
                    for (slug, toggle) in &mut profile.harnesses {
                        toggle.access_key = entry.harnesses.get(slug).cloned();
                    }
                }
                None if in_file => changed = true,
                None => {
                    changed = true;
                    profile.access_keys.clear();
                    for toggle in profile.harnesses.values_mut() {
                        toggle.access_key = None;
                    }
                    let legacy = self
                        .secrets
                        .get(&secret_key(&profile.id, API_SECRET))
                        .map(|value| value.is_some())
                        .unwrap_or(true);
                    if legacy {
                        profile.access_keys.push(StoredKey {
                            id: FIRST_KEY_ID.into(),
                            label: DEFAULT_KEY_LABEL.into(),
                        });
                    }
                }
            }
            changed |= self.retry_pending_deletes(profile);
            changed |= self.follow_first_key(profile);
            profile.next_key = profile.next_key.max(1);
            let ids: Vec<String> = profile
                .access_keys
                .iter()
                .map(|key| key.id.clone())
                .collect();
            for toggle in profile.harnesses.values_mut() {
                if toggle
                    .access_key
                    .as_ref()
                    .is_some_and(|key| !ids.contains(key))
                {
                    toggle.access_key = None;
                    changed = true;
                }
            }
        }
        for (profile, entry) in entries {
            changed = true;
            if !profiles_read {
                detached.insert(profile, entry);
                continue;
            }
            for key in entry.keys.iter().filter(|key| key.id != FIRST_KEY_ID) {
                if let Err(error) = self.secrets.delete(&key_secret(&profile, &key.id)) {
                    tracing::warn!(%error, %profile, key = %key.id, "could not delete a removed profile's access key");
                }
            }
        }
        // A new profile must not take a detached entry's id (or its secrets).
        let past_detached = detached
            .keys()
            .filter_map(|id| id.strip_prefix("proxy_")?.parse::<u64>().ok())
            .map(|n| n + 1)
            .max()
            .unwrap_or(0);
        state.next_id = state.next_id.max(past_detached);
        state.detached = detached;
        state.version = METADATA_VERSION;
        if changed && let Err(error) = self.persist(&state, WriteOrder::KeysFirst) {
            tracing::warn!(%error, "could not write the reconciled proxy profiles; will retry on the next change");
        }
    }

    /// Retries the secret deletes earlier removals could not finish. Returns
    /// whether the pending list changed.
    ///
    /// A secret is deleted only while it is the one the key had: one with
    /// another digest was stored since (an older daemon setting `api-key`
    /// after a downgrade) and is kept. A store that cannot be read keeps the
    /// entry for the next start.
    fn retry_pending_deletes(&self, profile: &mut StoredProfile) -> bool {
        let before = profile.pending_deletes.len();
        let listed: Vec<String> = profile
            .access_keys
            .iter()
            .map(|key| key.id.clone())
            .collect();
        let id = profile.id.clone();
        profile.pending_deletes.retain(|pending| {
            if listed.contains(&pending.key) {
                return false;
            }
            let name = key_secret(&id, &pending.key);
            match self.secrets.get(&name) {
                Ok(None) => false,
                Ok(Some(secret)) if pending.sha256.as_ref().is_some_and(|d| *d != digest(&secret)) => {
                    false
                }
                Ok(Some(_)) => match self.secrets.delete(&name) {
                    Ok(()) => false,
                    Err(error) => {
                        tracing::warn!(%error, profile = %id, key = %pending.key, "could not delete a removed access key's secret; will retry");
                        true
                    }
                },
                Err(_) => true,
            }
        });
        profile.pending_deletes.len() != before
    }

    /// Keeps key `k0` in step with the `api-key` secret it names. Returns
    /// whether the key list changed.
    ///
    /// A `k0` this daemon removed whose secret could not be deleted stays
    /// gone while that delete is pending (see
    /// [`Self::retry_pending_deletes`]).
    fn follow_first_key(&self, profile: &mut StoredProfile) -> bool {
        let name = secret_key(&profile.id, API_SECRET);
        let stored = self.secrets.get(&name);
        let listed = profile.access_keys.iter().any(|key| key.id == FIRST_KEY_ID);
        let pending = profile
            .pending_deletes
            .iter()
            .any(|pending| pending.key == FIRST_KEY_ID);
        match stored {
            Ok(None) if listed => {
                profile.access_keys.retain(|key| key.id != FIRST_KEY_ID);
                true
            }
            Ok(Some(_)) if !listed && !pending => {
                let label = unique_label(&profile.access_keys, DEFAULT_KEY_LABEL);
                profile.access_keys.insert(
                    0,
                    StoredKey {
                        id: FIRST_KEY_ID.into(),
                        label,
                    },
                );
                true
            }
            _ => false,
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, StoredState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, StoredState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Applies a change: writes and clears secrets, then saves `next`, and
    /// only then makes it the state.
    ///
    /// All or nothing in practice. Each touched secret is read first (a
    /// store that cannot say what it holds stops the change before anything
    /// is written); a failed write puts back the secrets already changed;
    /// and a failed save writes the old state again, so the key file never
    /// keeps a change the profile file refused (the next start would apply
    /// it), before putting the secrets back.
    fn commit(
        &self,
        state: &mut StoredState,
        next: StoredState,
        writes: &[(String, String)],
        clears: &[String],
    ) -> Result<(), ProxyError> {
        let mut previous = Vec::with_capacity(writes.len() + clears.len());
        for name in writes.iter().map(|(name, _)| name).chain(clears) {
            previous.push((name.clone(), self.secrets.get(name)?));
        }
        let restore = |changed: usize| {
            for (name, value) in previous[..changed].iter().rev() {
                let undone = match value {
                    Some(value) => self.secrets.set(name, value),
                    None => self.secrets.delete(name),
                };
                if let Err(error) = undone {
                    tracing::warn!(%error, "could not put back a proxy secret after a failed change");
                }
            }
        };
        let mut changed = 0;
        for (name, value) in writes {
            if let Err(error) = self.secrets.set(name, value) {
                restore(changed);
                return Err(error);
            }
            changed += 1;
        }
        for name in clears {
            if let Err(error) = self.secrets.delete(name) {
                restore(changed);
                return Err(error);
            }
            changed += 1;
        }
        if let Err(error) = self.save_routes(state, &next, writes, WriteOrder::KeysFirst, None) {
            restore(changed);
            return Err(error);
        }
        *state = next;
        Ok(())
    }

    // The same winning profile and effective key as active_for, including
    // default changes, key removal and a fallback after profile removal.
    fn plan_files(
        &self,
        state: &StoredState,
        kind: HarnessKind,
        changes: &mut crate::harness_files::Changes,
        fallback: bool,
    ) -> Result<(), ProxyError> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        files.plan(
            changes,
            self.path.parent().expect("profile directory"),
            kind,
            file_route(state, kind),
            fallback,
            |id, key| {
                self.secrets
                    .get(&key_secret(id, key))
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        ProxyError::new(
                            ProxyErrorKind::Secret,
                            format!("Cannot read the access key for {}.", kind.slug()),
                        )
                        .with_hint("Unlock the keychain or replace the access key and try again.")
                    })
            },
        )
    }

    pub(crate) fn sync_files(&self, kind: HarnessKind) -> Result<(), ProxyError> {
        let state = self.write();
        let mut changes = crate::harness_files::Changes::default();
        self.plan_files(&state, kind, &mut changes, false)?;
        changes.apply(|| Ok(())).map(drop)
    }

    // ListProxyModels needs only View. It must never apply a route or
    // rewrite credentials, even if someone signed in outside rein.
    pub(crate) fn refresh_opencode_models(
        &self,
        catalog: &rein_protocol::ProxyModelCatalog,
    ) -> Result<(), ProxyError> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        let state = self.write();
        let Some((id, _, key)) = file_route(&state, HarnessKind::Opencode) else {
            return Ok(());
        };
        if catalog.profile_id.as_str() != id || catalog.access_key.as_ref() != Some(&key) {
            return Ok(());
        }
        files.refresh_models(self.path.parent().expect("profile directory"), catalog)
    }

    fn save_routes(
        &self,
        old: &StoredState,
        next: &StoredState,
        writes: &[(String, String)],
        order: WriteOrder,
        force: Option<HarnessKind>,
    ) -> Result<Vec<(HarnessKind, &'static str)>, ProxyError> {
        let mut changes = crate::harness_files::Changes::default();
        if self.files.is_some() {
            for kind in crate::harness_files::KINDS {
                let target = file_route(next, kind);
                let rotated = target.as_ref().is_some_and(|(id, _, key)| {
                    writes.iter().any(|(name, _)| *name == key_secret(id, key))
                });
                let previous = file_route(old, kind);
                if rotated || force == Some(kind) || target != previous {
                    // A removed or disabled winner may hand off to another
                    // profile. Its off switch must still work after a login.
                    let fallback = target.is_some()
                        && previous.is_some_and(|(id, _, _)| {
                            !next
                                .profiles
                                .iter()
                                .any(|p| p.id == id && harness(&p.harnesses, kind.slug()).enabled)
                        });
                    self.plan_files(next, kind, &mut changes, fallback)?;
                }
            }
        }
        changes.apply(|| {
            if let Err(error) = self.persist(next, order) {
                if self.persist(old, order).is_err() {
                    tracing::warn!("could not restore proxy metadata after a failed save");
                }
                return Err(error);
            }
            Ok(())
        })
    }

    /// Writes both metadata files, in `order`.
    fn persist(&self, state: &StoredState, order: WriteOrder) -> Result<(), ProxyError> {
        let main = MainFile {
            next_id: state.next_id,
            profiles: state
                .profiles
                .iter()
                .map(|profile| MainProfile {
                    id: &profile.id,
                    name: &profile.name,
                    base_url: &profile.base_url,
                    default: profile.default,
                    harnesses: profile
                        .harnesses
                        .iter()
                        .map(|(slug, toggle)| {
                            (
                                slug.as_str(),
                                MainHarness {
                                    enabled: toggle.enabled,
                                },
                            )
                        })
                        .collect(),
                })
                .collect(),
        };
        let keys = KeyFile {
            profiles: state
                .profiles
                .iter()
                .map(|profile| {
                    (
                        profile.id.clone(),
                        KeyEntry {
                            next_key: profile.next_key,
                            pending_deletes: profile.pending_deletes.clone(),
                            first_key_retired: false,
                            keys: profile.access_keys.clone(),
                            harnesses: profile
                                .harnesses
                                .iter()
                                .filter_map(|(slug, toggle)| {
                                    Some((slug.clone(), toggle.access_key.clone()?))
                                })
                                .collect(),
                        },
                    )
                })
                .collect(),
            detached: state.detached.clone(),
        };
        match order {
            WriteOrder::KeysFirst => {
                write_json(&self.keys_path, &keys)?;
                write_json(&self.path, &main)
            }
            WriteOrder::ProfilesFirst => {
                write_json(&self.path, &main)?;
                write_json(&self.keys_path, &keys)
            }
        }
    }

    /// All profiles in creation order.
    pub fn all(&self) -> Vec<ResolvedProfile> {
        self.read()
            .profiles
            .iter()
            .map(|profile| self.resolve(profile, Load::Everything))
            .collect()
    }

    /// One profile by id.
    pub fn get(&self, id: &ProxyProfileId) -> Option<ResolvedProfile> {
        self.read()
            .profiles
            .iter()
            .find(|profile| profile.id == id.as_str())
            .map(|profile| self.resolve(profile, Load::Everything))
    }

    /// One profile as clients see it, reading no secret it already knows
    /// exists or not.
    pub fn public(
        &self,
        id: &ProxyProfileId,
        capabilities: Option<ProxyCapabilities>,
    ) -> Option<ProxyProfile> {
        self.read()
            .profiles
            .iter()
            .find(|profile| profile.id == id.as_str())
            .map(|profile| self.resolve(profile, Load::Presence).public(capabilities))
    }

    /// Whether the profile exists. Reads no secret.
    pub fn contains(&self, id: &ProxyProfileId) -> bool {
        self.read()
            .profiles
            .iter()
            .any(|profile| profile.id == id.as_str())
    }

    /// The id of the key `requested` names on profile `id`, or of its first
    /// key when `requested` is `None` or unknown. `None` when the profile
    /// does not exist; `Some(None)` when it has no key. Reads no secret.
    pub fn effective_key(
        &self,
        id: &ProxyProfileId,
        requested: Option<&str>,
    ) -> Option<Option<String>> {
        self.read()
            .profiles
            .iter()
            .find(|profile| profile.id == id.as_str())
            .map(|profile| profile.effective_key(requested))
    }

    /// Fails when profile `id` does not exist, or when `access_key` names a
    /// key it does not have. Reads no secret.
    pub fn check_key(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
    ) -> Result<(), ProxyError> {
        let state = self.read();
        let profile = state
            .profiles
            .iter()
            .find(|profile| profile.id == id.as_str())
            .ok_or_else(|| not_found(id))?;
        match access_key {
            Some(key) if !profile.access_keys.iter().any(|stored| stored.id == key) => {
                Err(unknown_key(key))
            }
            _ => Ok(()),
        }
    }

    /// The default profile.
    pub fn default_profile(&self) -> Option<ResolvedProfile> {
        self.read()
            .profiles
            .iter()
            .find(|profile| profile.default)
            .map(|profile| self.resolve(profile, Load::Everything))
    }

    /// The profile whose toggle routes `kind`, as [`Self::active_for`] picks
    /// it, and the key that toggle uses. Reads no secret.
    pub fn route_for(&self, kind: HarnessKind) -> Option<ProxyRoute> {
        let state = self.read();
        let chosen = routed(&state, kind)?;
        let toggle = harness(&chosen.harnesses, kind.slug());
        Some(ProxyRoute {
            profile_id: ProxyProfileId::new(chosen.id.clone()),
            access_key: chosen.effective_key(toggle.access_key.as_deref()),
        })
    }

    /// For the profile routing `kind`: its name, the label of the key the
    /// toggle uses, and whether it has more than one key. Reads no secret.
    pub fn route_labels(&self, kind: HarnessKind) -> Option<(String, Option<String>, bool)> {
        let state = self.read();
        let chosen = routed(&state, kind)?;
        let toggle = harness(&chosen.harnesses, kind.slug());
        let key = chosen.effective_key(toggle.access_key.as_deref());
        let label = key.and_then(|id| {
            chosen
                .access_keys
                .iter()
                .find(|stored| stored.id == id)
                .map(|stored| stored.label.clone())
        });
        Some((chosen.name.clone(), label, chosen.access_keys.len() > 1))
    }

    /// The profile and toggle that should serve `kind`.
    ///
    /// The default profile wins when its toggle is on; otherwise the first
    /// profile (in creation order) with the toggle on is used, so different
    /// harnesses can route through different profiles.
    pub fn active_for(&self, kind: HarnessKind) -> Option<ActiveOverride> {
        let state = self.read();
        let chosen = routed(&state, kind)?;
        let chosen_key = harness(&chosen.harnesses, kind.slug()).access_key;
        let profile = self.resolve(chosen, Load::Key(chosen_key.as_deref()));
        let toggle = profile
            .harnesses
            .iter()
            .find(|entry| entry.harness == kind)
            .cloned()?;
        Some(ActiveOverride {
            profile,
            harness: toggle,
        })
    }

    /// Adds a profile.
    pub fn add(&self, draft: ProxyProfileDraft) -> Result<ResolvedProfile, ProxyError> {
        let name = validate_name(&draft.name)?;
        let base_url = validate_base_url(&draft.base_url)?;
        let management_key = normalise_secret(draft.management_key)?;
        let api_key = normalise_secret(draft.api_key)?;
        let listed: Vec<(String, String)> = draft
            .access_keys
            .into_iter()
            .map(validate_key_draft)
            .collect::<Result<_, _>>()?;
        // A client that may be talking to an older daemon sends its first key
        // as `api_key` too; any other value beside the list is ambiguous.
        let drafts = match (api_key, listed.is_empty()) {
            (Some(key), true) => vec![(DEFAULT_KEY_LABEL.to_owned(), key)],
            (Some(key), false) if listed[0].1 != key => {
                return Err(ProxyError::new(
                    ProxyErrorKind::InvalidRequest,
                    "the API key differs from the first access key; send one or the other",
                ));
            }
            _ => listed,
        };

        let mut state = self.write();
        let first = state.profiles.is_empty();
        let id = format!("proxy_{}", state.next_id);
        let mut profile = StoredProfile {
            id: id.clone(),
            name,
            base_url,
            default: draft.default || first,
            harnesses: BTreeMap::new(),
            access_keys: Vec::new(),
            next_key: 0,
            pending_deletes: Vec::new(),
        };
        let mut writes = Vec::new();
        for (label, secret) in drafts {
            let key_id = profile.new_key_id();
            profile.access_keys.push(StoredKey {
                id: key_id.clone(),
                label,
            });
            writes.push((key_id, secret));
        }
        ensure_unique_labels(&profile.access_keys)?;

        let mut secret_writes: Vec<(String, String)> = writes
            .into_iter()
            .map(|(key_id, secret)| (key_secret(&id, &key_id), secret))
            .collect();
        if let Some(value) = management_key {
            secret_writes.push((secret_key(&id, MANAGEMENT_SECRET), value));
        }

        let mut next = state.clone();
        next.next_id += 1;
        if profile.default {
            for existing in &mut next.profiles {
                existing.default = false;
            }
        }
        next.profiles.push(profile);
        self.commit(&mut state, next, &secret_writes, &[])?;
        drop(state);
        Ok(self.get(&ProxyProfileId::new(id)).expect("just inserted"))
    }

    /// Updates one profile. Missing fields are unchanged.
    ///
    /// The whole patch is validated before anything is written, so a
    /// rejected patch changes nothing.
    pub fn update(
        &self,
        id: &ProxyProfileId,
        patch: ProxyProfilePatch,
    ) -> Result<ResolvedProfile, ProxyError> {
        let mut state = self.write();
        let index = state
            .profiles
            .iter()
            .position(|profile| profile.id == id.as_str())
            .ok_or_else(|| not_found(id))?;

        let mut next = state.clone();
        let profile = &mut next.profiles[index];
        if let Some(name) = &patch.name {
            profile.name = validate_name(name)?;
        }
        if let Some(base_url) = &patch.base_url {
            profile.base_url = validate_base_url(base_url)?;
        }
        let management = normalise_secret(patch.management_key.clone())?;
        let keys = plan_keys(profile, &patch)?;
        // Recorded before anything is written, so a delete that fails (or a
        // stop before it runs) is retried at the next start; the digest says
        // which secret it was, never what.
        for key_id in &keys.deletes {
            let sha256 = self
                .secrets
                .get(&key_secret(id.as_str(), key_id))
                .ok()
                .flatten()
                .map(|secret| digest(&secret));
            profile
                .pending_deletes
                .retain(|pending| pending.key != *key_id);
            profile.pending_deletes.push(PendingDelete {
                key: key_id.clone(),
                sha256,
            });
        }

        if patch.default == Some(true) {
            for profile in &mut next.profiles {
                profile.default = false;
            }
            next.profiles[index].default = true;
        } else if patch.default == Some(false) {
            next.profiles[index].default = false;
        }
        if !next.profiles.iter().any(|profile| profile.default)
            && let Some(first) = next.profiles.first_mut()
        {
            first.default = true;
        }

        // New secrets before the metadata that points at them, all undone if
        // anything fails; removed keys' secrets only once nothing points at
        // them.
        let mut secret_writes: Vec<(String, String)> = keys
            .writes
            .iter()
            .map(|(key_id, secret)| (key_secret(id.as_str(), key_id), secret.clone()))
            .collect();
        let mut secret_clears = Vec::new();
        if let Some(value) = management {
            secret_writes.push((secret_key(id.as_str(), MANAGEMENT_SECRET), value));
        } else if patch.clear_management_key {
            secret_clears.push(secret_key(id.as_str(), MANAGEMENT_SECRET));
        }
        self.commit(&mut state, next, &secret_writes, &secret_clears)?;
        let mut done = Vec::new();
        for key_id in &keys.deletes {
            match self.secrets.delete(&key_secret(id.as_str(), key_id)) {
                Ok(()) => done.push(key_id.clone()),
                Err(error) => {
                    tracing::warn!(%error, profile = %id, key = %key_id, "could not delete a removed access key's secret; the next start retries");
                }
            }
        }
        if !done.is_empty() {
            if let Some(profile) = state
                .profiles
                .iter_mut()
                .find(|profile| profile.id == id.as_str())
            {
                profile
                    .pending_deletes
                    .retain(|pending| !done.contains(&pending.key));
            }
            if let Err(error) = self.persist(&state, WriteOrder::KeysFirst) {
                tracing::warn!(%error, "could not clear finished secret deletes; the next start does");
            }
        }
        drop(state);
        self.get(id).ok_or_else(|| not_found(id))
    }

    /// Removes a profile and its secrets.
    pub fn remove(&self, id: &ProxyProfileId) -> Result<(), ProxyError> {
        let mut state = self.write();
        let index = state
            .profiles
            .iter()
            .position(|profile| profile.id == id.as_str())
            .ok_or_else(|| not_found(id))?;
        let mut next = state.clone();
        let removed = next.profiles.remove(index);
        if removed.default
            && let Some(first) = next.profiles.first_mut()
        {
            first.default = true;
        }
        self.save_routes(&state, &next, &[], WriteOrder::ProfilesFirst, None)?;
        *state = next;
        drop(state);
        let _ = self
            .secrets
            .delete(&secret_key(id.as_str(), MANAGEMENT_SECRET));
        for key in &removed.access_keys {
            let _ = self.secrets.delete(&key_secret(id.as_str(), &key.id));
        }
        Ok(())
    }

    /// Enables or disables one harness on one profile, and, when
    /// `access_key` is given, chooses the key it uses.
    pub fn set_harness_override(
        &self,
        id: &ProxyProfileId,
        harness_kind: HarnessKind,
        enabled: bool,
        access_key: Option<String>,
    ) -> Result<ResolvedProfile, ProxyError> {
        let mut state = self.write();
        let mut next = state.clone();
        let profile = next
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id.as_str())
            .ok_or_else(|| not_found(id))?;
        if let Some(key) = &access_key
            && !profile.access_keys.iter().any(|stored| stored.id == *key)
        {
            return Err(unknown_key(key));
        }
        let mut entry = harness(&profile.harnesses, harness_kind.slug());
        entry.enabled = enabled;
        if access_key.is_some() {
            entry.access_key = access_key;
        }
        profile
            .harnesses
            .insert(harness_kind.slug().to_owned(), entry);
        let notices = self.save_routes(
            &state,
            &next,
            &[],
            WriteOrder::KeysFirst,
            enabled.then_some(harness_kind),
        )?;
        *state = next;
        drop(state);
        let mut result = self.get(id).ok_or_else(|| not_found(id))?;
        for (kind, note) in notices {
            if let Some(entry) = result
                .harnesses
                .iter_mut()
                .find(|entry| entry.harness == kind)
            {
                entry.note = Some(note.into());
            }
        }
        Ok(result)
    }

    /// Builds the client-facing profile list, attaching cached capabilities.
    pub fn public_profiles(
        &self,
        capabilities: &HashMap<String, ProxyCapabilities>,
    ) -> Vec<ProxyProfile> {
        let mut profiles: Vec<ProxyProfile> = self
            .read()
            .profiles
            .iter()
            .map(|profile| {
                self.resolve(profile, Load::Presence)
                    .public(capabilities.get(profile.id.as_str()).cloned())
            })
            .collect();
        profiles.sort_by(|left, right| {
            right
                .default
                .cmp(&left.default)
                .then_with(|| left.id.cmp(&right.id))
        });
        profiles
    }

    fn resolve(&self, profile: &StoredProfile, load: Load<'_>) -> ResolvedProfile {
        let id = ProxyProfileId::new(profile.id.clone());
        let harnesses = harness_kinds()
            .into_iter()
            .map(|kind| {
                let stored = harness(&profile.harnesses, kind.slug());
                let preview = crate::overrides::preview(kind, id.as_str(), &profile.base_url);
                ProxyHarnessOverride {
                    harness: kind,
                    enabled: stored.enabled,
                    // A key that was removed reads as "the first key".
                    access_key: stored
                        .access_key
                        .filter(|key| profile.access_keys.iter().any(|stored| stored.id == *key)),
                    verified: recipe_verified(kind),
                    note: recipe_note(kind),
                    config_path: crate::overrides::config_path(kind).to_owned(),
                    preview,
                }
            })
            .collect();
        let wanted = match load {
            Load::Key(requested) => profile.effective_key(requested),
            _ => None,
        };
        let read = |name: &str| self.secrets.get(name).ok().flatten();
        let access_keys = profile
            .access_keys
            .iter()
            .map(|key| {
                let name = key_secret(id.as_str(), &key.id);
                let asked = match load {
                    Load::Everything => true,
                    Load::Key(_) => wanted.as_deref() == Some(key.id.as_str()),
                    Load::Presence => false,
                };
                let (secret, unreadable) = if asked {
                    match self.secrets.get(&name) {
                        Ok(secret) => (secret, false),
                        Err(_) => (None, true),
                    }
                } else {
                    (None, false)
                };
                // A session reads nothing but its own key; for the others it
                // goes by what is already known.
                let has_secret = secret.is_some()
                    || match load {
                        Load::Key(_) => self.secrets.known(&name).unwrap_or(false),
                        _ => self.secrets.has(&name),
                    };
                ResolvedKey {
                    id: key.id.clone(),
                    label: key.label.clone(),
                    has_secret,
                    secret,
                    unreadable,
                }
            })
            .collect();
        let management_name = secret_key(id.as_str(), MANAGEMENT_SECRET);
        let management_key = match load {
            Load::Everything => read(&management_name),
            _ => None,
        };
        ResolvedProfile {
            id: id.clone(),
            name: profile.name.clone(),
            base_url: profile.base_url.clone(),
            default: profile.default,
            has_management_key: management_key.is_some()
                || match load {
                    Load::Key(_) => self.secrets.known(&management_name).unwrap_or(false),
                    _ => self.secrets.has(&management_name),
                },
            management_key,
            access_keys,
            harnesses,
        }
    }
}

/// The profile whose toggle routes `kind`: the default one when its toggle
/// is on, else the first in creation order.
fn routed(state: &StoredState, kind: HarnessKind) -> Option<&StoredProfile> {
    let key = kind.slug();
    state
        .profiles
        .iter()
        .find(|profile| profile.default && harness(&profile.harnesses, key).enabled)
        .or_else(|| {
            state
                .profiles
                .iter()
                .find(|profile| harness(&profile.harnesses, key).enabled)
        })
}

// Keyless routes stay process-local. Redirecting an existing login without
// supplying a replacement credential could send that login to the proxy.
fn file_route(state: &StoredState, kind: HarnessKind) -> Option<(&str, &str, String)> {
    let profile = routed(state, kind)?;
    let key = profile.effective_key(
        harness(&profile.harnesses, kind.slug())
            .access_key
            .as_deref(),
    )?;
    Some((&profile.id, &profile.base_url, key))
}

/// What a patch does to a profile's access keys.
#[derive(Default)]
struct KeyPlan {
    /// Secrets to write, by key id.
    writes: Vec<(String, String)>,
    /// Keys whose secrets to delete once the metadata no longer names them.
    deletes: Vec<String>,
}

/// Applies a patch's key changes to `profile` (a copy), returning the
/// secret writes and deletes they need. Fails without side effects.
fn plan_keys(
    profile: &mut StoredProfile,
    patch: &ProxyProfilePatch,
) -> Result<KeyPlan, ProxyError> {
    let mut plan = KeyPlan::default();
    for id in &patch.remove_access_keys {
        if !profile.access_keys.iter().any(|key| key.id == *id) {
            return Err(unknown_key(id));
        }
        if !plan.deletes.contains(id) {
            plan.deletes.push(id.clone());
        }
    }
    profile
        .access_keys
        .retain(|key| !plan.deletes.contains(&key.id));

    for update in &patch.update_access_keys {
        if plan.deletes.contains(&update.id) {
            return Err(changed_and_removed());
        }
        let key = profile
            .access_keys
            .iter_mut()
            .find(|key| key.id == update.id)
            .ok_or_else(|| unknown_key(&update.id))?;
        if let Some(label) = &update.label {
            key.label = validate_key_label(label)?;
        }
        if let Some(secret) = &update.key {
            let secret = normalise_secret(Some(secret.clone()))?.ok_or_else(empty_key)?;
            plan.writes.push((key.id.clone(), secret));
        }
    }

    // `api_key` and `clear_api_key` act on the first key, for clients that
    // only know one.
    match normalise_secret(patch.api_key.clone())? {
        Some(secret) => match profile.access_keys.first() {
            Some(first) => plan.writes.push((first.id.clone(), secret)),
            None => {
                let id = profile.new_key_id();
                profile.access_keys.push(StoredKey {
                    id: id.clone(),
                    label: DEFAULT_KEY_LABEL.into(),
                });
                plan.writes.push((id, secret));
            }
        },
        None if patch.clear_api_key && !profile.access_keys.is_empty() => {
            let first = profile.access_keys.remove(0);
            if patch
                .update_access_keys
                .iter()
                .any(|update| update.id == first.id)
            {
                return Err(changed_and_removed());
            }
            plan.deletes.push(first.id);
        }
        None => {}
    }

    for draft in &patch.add_access_keys {
        let (label, secret) = validate_key_draft(draft.clone())?;
        let id = profile.new_key_id();
        profile.access_keys.push(StoredKey {
            id: id.clone(),
            label,
        });
        plan.writes.push((id, secret));
    }
    ensure_unique_labels(&profile.access_keys)?;

    // A new first key took `k0` again: its secret is written, not deleted.
    if profile.access_keys.iter().any(|key| key.id == FIRST_KEY_ID) {
        plan.deletes.retain(|id| id != FIRST_KEY_ID);
    }

    // A toggle that used a removed key goes back to the first key.
    for toggle in profile.harnesses.values_mut() {
        if toggle
            .access_key
            .as_ref()
            .is_some_and(|key| plan.deletes.contains(key))
        {
            toggle.access_key = None;
        }
    }
    Ok(plan)
}

fn changed_and_removed() -> ProxyError {
    ProxyError::new(
        ProxyErrorKind::InvalidRequest,
        "an access key cannot be changed and removed in one update",
    )
}

fn validate_key_draft(draft: ProxyAccessKeyDraft) -> Result<(String, String), ProxyError> {
    let label = validate_key_label(&draft.label)?;
    let secret = normalise_secret(Some(draft.key))?.ok_or_else(empty_key)?;
    Ok((label, secret))
}

fn validate_key_label(label: &str) -> Result<String, ProxyError> {
    let label = label.trim();
    if label.is_empty() {
        return Err(ProxyError::new(
            ProxyErrorKind::InvalidRequest,
            "an access key needs a label",
        ));
    }
    if label.chars().count() > MAX_KEY_LABEL_CHARS {
        return Err(ProxyError::new(
            ProxyErrorKind::InvalidRequest,
            format!("an access key label can be at most {MAX_KEY_LABEL_CHARS} characters"),
        ));
    }
    Ok(label.to_owned())
}

fn ensure_unique_labels(keys: &[StoredKey]) -> Result<(), ProxyError> {
    for (index, key) in keys.iter().enumerate() {
        let folded = key.label.to_lowercase();
        if keys[..index]
            .iter()
            .any(|earlier| earlier.label.to_lowercase() == folded)
        {
            return Err(ProxyError::new(
                ProxyErrorKind::InvalidRequest,
                format!(
                    "this profile already has an access key labelled “{}”",
                    key.label
                ),
            )
            .with_hint("Give each access key its own label"));
        }
    }
    Ok(())
}

fn empty_key() -> ProxyError {
    ProxyError::new(
        ProxyErrorKind::InvalidRequest,
        "an access key needs a value",
    )
    .with_hint("Paste a key from the proxy's `access.api-keys` or `client-keys`")
}

fn unknown_key(id: &str) -> ProxyError {
    ProxyError::new(
        ProxyErrorKind::InvalidRequest,
        format!("this profile has no access key `{id}`"),
    )
    .with_hint("Refresh the profile list, then choose an existing key")
}

/// `base`, or `base 2`, `base 3`… when a key already has that label.
fn unique_label(keys: &[StoredKey], base: &str) -> String {
    let taken = |label: &str| {
        keys.iter()
            .any(|key| key.label.to_lowercase() == label.to_lowercase())
    };
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|label| !taken(label))
        .expect("an unused label")
}

/// Reads one metadata file; `None` when it does not exist.
fn read_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    name: &str,
) -> Result<Option<T>, ProxyError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
            ProxyError::new(
                ProxyErrorKind::InvalidRequest,
                format!("{name} is invalid JSON: {error}"),
            )
            .with_hint(format!(
                "Remove or repair {name} in the daemon data directory"
            ))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ProxyError::new(
            ProxyErrorKind::Secret,
            format!("could not read {name}"),
        )),
    }
}

/// Writes one metadata file atomically: a private temp file, then rename.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), ProxyError> {
    let failed = || {
        ProxyError::new(
            ProxyErrorKind::Secret,
            format!(
                "could not write {}",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(METADATA_FILE)
            ),
        )
    };
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| failed())?;
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|_| failed())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| failed())?;
    std::fs::rename(&temporary, path).map_err(|_| failed())
}

/// The secret name of one access key. The first key keeps the name the
/// profile's single key had before access keys.
fn key_secret(profile: &str, key: &str) -> String {
    if key == FIRST_KEY_ID {
        secret_key(profile, API_SECRET)
    } else {
        format!("proxy/{profile}/{API_SECRET}/{key}")
    }
}

fn harness(map: &BTreeMap<String, StoredHarness>, key: &str) -> StoredHarness {
    map.get(key).cloned().unwrap_or_default()
}

fn secret_key(id: &str, kind: &str) -> String {
    format!("proxy/{id}/{kind}")
}

fn not_found(id: &ProxyProfileId) -> ProxyError {
    ProxyError::new(
        ProxyErrorKind::NotFound,
        format!("proxy profile `{id}` does not exist"),
    )
    .with_hint("Refresh the profile list, then choose an existing profile")
}

fn validate_name(name: &str) -> Result<String, ProxyError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ProxyError::new(
            ProxyErrorKind::InvalidRequest,
            "a proxy profile needs a name",
        ));
    }
    Ok(name.to_owned())
}

/// Validates and normalises a proxy root URL.
pub fn validate_base_url(input: &str) -> Result<String, ProxyError> {
    let trimmed = input.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed).map_err(|_| {
        ProxyError::new(
            ProxyErrorKind::InvalidRequest,
            "the proxy base URL is not a valid absolute URL",
        )
        .with_hint("Use a URL such as http://127.0.0.1:8317")
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ProxyError::new(
            ProxyErrorKind::InvalidRequest,
            "the proxy base URL must be http(s) with a host",
        )
        .with_hint("Use a URL such as http://127.0.0.1:8317"));
    }
    Ok(trimmed.to_owned())
}

fn normalise_secret(value: Option<String>) -> Result<Option<String>, ProxyError> {
    Ok(value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

/// Every harness the integration knows.
pub fn harness_kinds() -> [HarnessKind; 4] {
    [
        HarnessKind::ClaudeCode,
        HarnessKind::Codex,
        HarnessKind::Opencode,
        HarnessKind::Antigravity,
    ]
}

/// Whether the recipe for `kind` is verified by a test or a live run.
pub fn recipe_verified(kind: HarnessKind) -> bool {
    !matches!(kind, HarnessKind::Antigravity)
}

/// A short caveat per harness.
pub fn recipe_note(kind: HarnessKind) -> Option<String> {
    match kind {
        HarnessKind::ClaudeCode => {
            Some("Base URL omits /v1; ANTHROPIC_AUTH_TOKEN carries the key".into())
        }
        HarnessKind::Codex => {
            Some("Base URL includes /v1; a model_providers entry names the key env".into())
        }
        HarnessKind::Opencode => {
            Some("Generated OPENCODE_CONFIG_CONTENT declares the provider and model list".into())
        }
        HarnessKind::Antigravity => Some(
            "Uses GEMINI_API_KEY + GOOGLE_GEMINI_BASE_URL; the path agy appends is unverified"
                .into(),
        ),
        HarnessKind::Acp => Some(
            "A local ACP command manages its own provider settings; rein does not rewrite them"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::MemorySecretStore;

    fn store() -> (tempfile::TempDir, ProfileStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let store = ProfileStore::open(dir.path(), secrets).expect("store");
        (dir, store)
    }

    fn draft(name: &str) -> ProxyProfileDraft {
        ProxyProfileDraft {
            name: name.into(),
            base_url: "http://127.0.0.1:8317/".into(),
            management_key: Some("mgmt".into()),
            api_key: Some("api".into()),
            access_keys: Vec::new(),
            default: false,
        }
    }

    fn key_draft(label: &str, key: &str) -> ProxyAccessKeyDraft {
        ProxyAccessKeyDraft {
            label: label.into(),
            key: key.into(),
        }
    }

    fn multi(name: &str) -> ProxyProfileDraft {
        ProxyProfileDraft {
            api_key: None,
            access_keys: vec![
                key_draft("main", "secret-main"),
                key_draft("cheap", "secret-cheap"),
            ],
            ..draft(name)
        }
    }

    #[test]
    fn the_first_profile_is_default_and_urls_are_normalised() {
        let (_dir, store) = store();
        let profile = store.add(draft("local")).expect("add");
        assert!(profile.default);
        assert_eq!(profile.base_url, "http://127.0.0.1:8317");
        assert_eq!(profile.management_key.as_deref(), Some("mgmt"));
        assert_eq!(profile.api_key(), Some("api"));
        assert_eq!(profile.access_keys.len(), 1);
        assert_eq!(profile.access_keys[0].label, "Default");
    }

    #[test]
    fn a_second_default_moves_the_flag() {
        let (_dir, store) = store();
        let first = store.add(draft("first")).expect("first");
        let mut second = draft("second");
        second.default = true;
        let second = store.add(second).expect("second");
        assert!(!store.get(&first.id).expect("first").default);
        assert!(store.get(&second.id).expect("second").default);
    }

    #[test]
    fn removing_the_default_promotes_the_next_profile() {
        let (_dir, store) = store();
        let first = store.add(draft("first")).expect("first");
        let second = store.add(draft("second")).expect("second");
        store.remove(&first.id).expect("remove");
        assert!(store.get(&second.id).expect("second").default);
    }

    #[test]
    fn toggles_are_per_profile_and_per_harness() {
        let (_dir, store) = store();
        let first = store.add(draft("first")).expect("first");
        let second = store.add(draft("second")).expect("second");
        store
            .set_harness_override(&first.id, HarnessKind::ClaudeCode, true, None)
            .expect("claude");
        store
            .set_harness_override(&second.id, HarnessKind::Codex, true, None)
            .expect("codex");

        let claude = store.active_for(HarnessKind::ClaudeCode).expect("claude");
        assert_eq!(claude.profile.id, first.id);
        let codex = store.active_for(HarnessKind::Codex).expect("codex");
        assert_eq!(codex.profile.id, second.id);
        assert!(store.active_for(HarnessKind::Opencode).is_none());
    }

    #[test]
    fn the_default_profile_wins_over_creation_order() {
        let (_dir, store) = store();
        let first = store.add(draft("first")).expect("first");
        let mut second = draft("second");
        second.default = true;
        let second = store.add(second).expect("second");
        store
            .set_harness_override(&first.id, HarnessKind::ClaudeCode, true, None)
            .expect("first toggle");
        store
            .set_harness_override(&second.id, HarnessKind::ClaudeCode, true, None)
            .expect("second toggle");
        assert_eq!(
            store
                .active_for(HarnessKind::ClaudeCode)
                .expect("active")
                .profile
                .id,
            second.id
        );
    }

    #[test]
    fn patches_replace_or_clear_secrets() {
        let (_dir, store) = store();
        let profile = store.add(draft("local")).expect("add");
        let patched = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    name: Some("renamed".into()),
                    clear_management_key: true,
                    api_key: Some("new".into()),
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("update");
        assert_eq!(patched.name, "renamed");
        assert!(patched.management_key.is_none());
        assert_eq!(patched.api_key(), Some("new"));
    }

    #[test]
    fn a_file_written_with_a_toggle_default_model_still_loads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = serde_json::json!({
            "next_id": 1,
            "profiles": [{
                "id": "proxy_0",
                "name": "legacy",
                "base_url": "http://127.0.0.1:8317",
                "default": true,
                "harnesses": {"codex": {"enabled": true, "default_model": "gpt-6.1-sol"}}
            }]
        });
        std::fs::write(
            dir.path().join(METADATA_FILE),
            serde_json::to_vec(&legacy).expect("json"),
        )
        .expect("write");
        let store = ProfileStore::open(dir.path(), Arc::new(crate::MemorySecretStore::new()))
            .expect("open");
        let active = store.active_for(HarnessKind::Codex).expect("toggle kept");
        assert!(active.harness.enabled);
        // The next write forgets the old default.
        store
            .set_harness_override(&active.profile.id, HarnessKind::Codex, true, None)
            .expect("toggle");
        let raw = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert!(!raw.contains("default_model"));
    }

    #[test]
    fn metadata_never_contains_a_secret() {
        let (dir, store) = store();
        store.add(draft("local")).expect("add");
        let raw = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert!(!raw.contains("mgmt"));
        assert!(!raw.contains("\"api\""));
        assert!(raw.contains("127.0.0.1:8317"));
    }

    #[test]
    fn invalid_urls_are_rejected() {
        let (_dir, store) = store();
        let mut bad = draft("bad");
        bad.base_url = "ftp://example.com".into();
        assert!(store.add(bad).is_err());
        let mut bad = draft("bad");
        bad.base_url = "not a url".into();
        assert!(store.add(bad).is_err());
    }

    #[test]
    fn a_profile_from_before_access_keys_keeps_its_key() {
        // A pre-change metadata file and its single `api-key` secret.
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = serde_json::json!({
            "next_id": 2,
            "profiles": [
                {
                    "id": "proxy_0",
                    "name": "home",
                    "base_url": "http://127.0.0.1:8317",
                    "default": true,
                    "harnesses": {"claude-code": {"enabled": true}}
                },
                {
                    "id": "proxy_1",
                    "name": "keyless",
                    "base_url": "http://127.0.0.1:8318",
                    "default": false,
                    "harnesses": {}
                }
            ]
        });
        std::fs::write(
            dir.path().join(METADATA_FILE),
            serde_json::to_vec(&legacy).expect("json"),
        )
        .expect("write");
        let secrets = Arc::new(MemorySecretStore::new());
        let legacy_secret = ["legacy", "-client-", "key"].concat();
        secrets
            .set("proxy/proxy_0/api-key", &legacy_secret)
            .expect("seed");
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");

        let home = store.get(&ProxyProfileId::new("proxy_0")).expect("home");
        assert_eq!(home.access_keys.len(), 1);
        assert_eq!(home.access_keys[0].id, "k0");
        assert_eq!(home.access_keys[0].label, "Default");
        assert_eq!(home.api_key(), Some(legacy_secret.as_str()));
        let keyless = store.get(&ProxyProfileId::new("proxy_1")).expect("keyless");
        assert!(keyless.access_keys.is_empty());

        // The session uses it, and the migration was written back without
        // the secret.
        let active = store.active_for(HarnessKind::ClaudeCode).expect("routed");
        assert_eq!(
            active.key().and_then(|key| key.secret.as_deref()),
            Some(legacy_secret.as_str())
        );
        let raw = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert!(
            !raw.contains("access_keys"),
            "keys stay out of the profile file"
        );
        assert!(!raw.contains(&legacy_secret));
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(keys.contains("\"Default\""));
        assert!(!keys.contains(&legacy_secret));

        // A second key gets a fresh id and its own secret name; the first
        // keeps the old one.
        let patched = store
            .update(
                &home.id,
                ProxyProfilePatch {
                    add_access_keys: vec![key_draft("cheap", "secret-cheap")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("add");
        assert_eq!(
            patched
                .access_keys
                .iter()
                .map(|key| key.id.as_str())
                .collect::<Vec<_>>(),
            ["k0", "k1"]
        );
        assert_eq!(
            secrets
                .get("proxy/proxy_0/api-key")
                .expect("get")
                .as_deref(),
            Some(legacy_secret.as_str())
        );

        // Reopening does not migrate twice.
        drop(store);
        let store = ProfileStore::open(dir.path(), secrets).expect("reopen");
        assert_eq!(
            store
                .get(&ProxyProfileId::new("proxy_0"))
                .expect("home")
                .access_keys
                .len(),
            2
        );
    }

    #[test]
    fn each_harness_uses_the_key_its_toggle_chose() {
        let (_dir, store) = store();
        let profile = store.add(multi("home")).expect("add");
        store
            .set_harness_override(
                &profile.id,
                HarnessKind::ClaudeCode,
                true,
                Some("k1".into()),
            )
            .expect("claude");
        store
            .set_harness_override(&profile.id, HarnessKind::Codex, true, None)
            .expect("codex");

        let claude = store.active_for(HarnessKind::ClaudeCode).expect("claude");
        assert_eq!(claude.key().map(|key| key.label.as_str()), Some("cheap"));
        assert_eq!(
            claude.key().and_then(|key| key.secret.as_deref()),
            Some("secret-cheap")
        );
        let codex = store.active_for(HarnessKind::Codex).expect("codex");
        assert_eq!(codex.key().map(|key| key.label.as_str()), Some("main"));
        assert_eq!(
            store.route_for(HarnessKind::ClaudeCode),
            Some(ProxyRoute {
                profile_id: profile.id.clone(),
                access_key: Some("k1".into()),
            })
        );

        // Flipping the toggle without a key keeps the choice.
        store
            .set_harness_override(&profile.id, HarnessKind::ClaudeCode, false, None)
            .expect("off");
        let reread = store.get(&profile.id).expect("profile");
        let toggle = reread
            .harnesses
            .iter()
            .find(|entry| entry.harness == HarnessKind::ClaudeCode)
            .expect("toggle");
        assert_eq!(toggle.access_key.as_deref(), Some("k1"));

        // An unknown key is refused and nothing changes.
        let error = store
            .set_harness_override(&profile.id, HarnessKind::Codex, false, Some("k9".into()))
            .expect_err("unknown key");
        assert_eq!(error.kind, ProxyErrorKind::InvalidRequest);
        assert!(store.active_for(HarnessKind::Codex).is_some());
    }

    #[test]
    fn removing_a_key_resets_the_toggles_that_used_it() {
        let (_dir, store) = store();
        let profile = store.add(multi("home")).expect("add");
        store
            .set_harness_override(&profile.id, HarnessKind::Opencode, true, Some("k1".into()))
            .expect("toggle");
        let patched = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    remove_access_keys: vec!["k1".into()],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("remove");
        assert_eq!(patched.access_keys.len(), 1);
        let toggle = patched
            .harnesses
            .iter()
            .find(|entry| entry.harness == HarnessKind::Opencode)
            .expect("toggle");
        assert!(toggle.enabled);
        assert_eq!(toggle.access_key, None);
        assert_eq!(
            store
                .active_for(HarnessKind::Opencode)
                .and_then(|active| active.key().map(|key| key.label.clone())),
            Some("main".into())
        );
        // A new key never takes the removed key's id.
        let patched = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    add_access_keys: vec![key_draft("again", "secret-again")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("add");
        assert_eq!(patched.access_keys[1].id, "k2");
    }

    #[test]
    fn a_rejected_patch_changes_nothing() {
        let (dir, store) = store();
        let profile = store.add(multi("home")).expect("add");
        let before = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        for patch in [
            // A duplicate label, case-insensitively.
            ProxyProfilePatch {
                name: Some("renamed".into()),
                add_access_keys: vec![key_draft("MAIN", "secret-other")],
                ..ProxyProfilePatch::empty()
            },
            // An unknown key.
            ProxyProfilePatch {
                api_key: Some("replaced".into()),
                remove_access_keys: vec!["k7".into()],
                ..ProxyProfilePatch::empty()
            },
            // A key with no value.
            ProxyProfilePatch {
                add_access_keys: vec![key_draft("blank", "  ")],
                ..ProxyProfilePatch::empty()
            },
            // An over-long label.
            ProxyProfilePatch {
                update_access_keys: vec![rein_protocol::ProxyAccessKeyUpdate {
                    id: "k0".into(),
                    label: Some("x".repeat(MAX_KEY_LABEL_CHARS + 1)),
                    key: None,
                }],
                ..ProxyProfilePatch::empty()
            },
            // Changing the first key while clearing it the older way.
            ProxyProfilePatch {
                clear_api_key: true,
                update_access_keys: vec![rein_protocol::ProxyAccessKeyUpdate {
                    id: "k0".into(),
                    label: Some("renamed".into()),
                    key: Some("secret-new".into()),
                }],
                ..ProxyProfilePatch::empty()
            },
            // Changing a key that is being removed.
            ProxyProfilePatch {
                update_access_keys: vec![rein_protocol::ProxyAccessKeyUpdate {
                    id: "k1".into(),
                    label: None,
                    key: Some("secret-new".into()),
                }],
                remove_access_keys: vec!["k1".into()],
                ..ProxyProfilePatch::empty()
            },
        ] {
            assert!(store.update(&profile.id, patch).is_err());
        }
        let after = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert_eq!(before, after);
        let reread = store.get(&profile.id).expect("profile");
        assert_eq!(reread.name, "home");
        assert_eq!(reread.api_key(), Some("secret-main"));
        assert_eq!(
            reread.access_keys[1].secret.as_deref(),
            Some("secret-cheap")
        );
    }

    #[test]
    fn keys_are_renamed_and_replaced_by_id() {
        let (_dir, store) = store();
        let profile = store.add(multi("home")).expect("add");
        let patched = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    update_access_keys: vec![rein_protocol::ProxyAccessKeyUpdate {
                        id: "k1".into(),
                        label: Some(" budget ".into()),
                        key: Some("secret-budget".into()),
                    }],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("update");
        assert_eq!(patched.access_keys[1].label, "budget");
        assert_eq!(
            patched.access_keys[1].secret.as_deref(),
            Some("secret-budget")
        );
        // The legacy fields act on the first key only.
        let cleared = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    clear_api_key: true,
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("clear");
        assert_eq!(cleared.access_keys.len(), 1);
        assert_eq!(cleared.access_keys[0].label, "budget");
    }

    #[test]
    fn a_draft_with_both_key_forms_is_rejected() {
        let (_dir, store) = store();
        let mut both = multi("home");
        both.api_key = Some("api".into());
        assert!(store.add(both).is_err());
        // The first key repeated as `api_key`, for an older daemon, is fine.
        let mut repeated = multi("home");
        repeated.api_key = Some("secret-main".into());
        let added = store.add(repeated).expect("add");
        assert_eq!(added.access_keys.len(), 2);
        assert_eq!(added.access_keys[0].label, "main");
        store.remove(&added.id).expect("remove");
        let mut duplicate = multi("home");
        duplicate.access_keys.push(key_draft("Cheap", "secret-3"));
        assert!(store.add(duplicate).is_err());
        assert!(store.all().is_empty());
    }

    #[test]
    fn each_key_says_whether_its_secret_is_stored() {
        let secrets = Arc::new(MemorySecretStore::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
        let profile = store.add(multi("home")).expect("add");
        secrets
            .delete(&key_secret(profile.id.as_str(), "k1"))
            .expect("lose the secret");
        let public = store.get(&profile.id).expect("profile").public(None);
        assert_eq!(
            public
                .access_keys
                .iter()
                .map(|key| key.has_secret)
                .collect::<Vec<_>>(),
            [Some(true), Some(false)]
        );
        assert!(public.has_api_key, "one key still has a secret");
    }

    #[test]
    fn debug_output_never_carries_a_key() {
        let (_dir, store) = store();
        let profile = store.add(multi("home")).expect("add");
        let printed = format!("{profile:?}");
        assert!(!printed.contains("secret-main"));
        assert!(!printed.contains("secret-cheap"));
        assert!(!printed.contains("mgmt"));
        assert!(printed.contains("cheap"));
    }

    /// What `proxy-profiles.json` looks like after a daemon from before
    /// access keys rewrote it: its own types, which drop every unknown field.
    fn old_daemon_rewrite(dir: &Path, change: impl FnOnce(&mut serde_json::Value)) {
        #[derive(Serialize, Deserialize)]
        struct OldHarness {
            #[serde(default)]
            enabled: bool,
        }
        #[derive(Serialize, Deserialize)]
        struct OldProfile {
            id: String,
            name: String,
            base_url: String,
            #[serde(default)]
            default: bool,
            #[serde(default)]
            harnesses: BTreeMap<String, OldHarness>,
        }
        #[derive(Serialize, Deserialize)]
        struct OldState {
            #[serde(default)]
            next_id: u64,
            #[serde(default)]
            profiles: Vec<OldProfile>,
        }
        let path = dir.join(METADATA_FILE);
        let old: OldState =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("old shape");
        let mut value = serde_json::to_value(old).expect("json");
        change(&mut value);
        // Round-trip through the old types again, as the old daemon writes.
        let old: OldState = serde_json::from_value(value).expect("old shape");
        std::fs::write(&path, serde_json::to_vec_pretty(&old).expect("json")).expect("write");
    }

    fn keys_of(profile: &ResolvedProfile) -> Vec<(String, String, Option<String>)> {
        profile
            .access_keys
            .iter()
            .map(|key| (key.id.clone(), key.label.clone(), key.secret.clone()))
            .collect()
    }

    fn choice(profile: &ResolvedProfile, kind: HarnessKind) -> Option<String> {
        profile
            .harnesses
            .iter()
            .find(|entry| entry.harness == kind)
            .and_then(|entry| entry.access_key.clone())
    }

    #[test]
    fn keys_and_choices_survive_an_older_daemon_rewriting_the_profile_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let (id, before) = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let profile = store.add(multi("home")).expect("add");
            store
                .update(
                    &profile.id,
                    ProxyProfilePatch {
                        add_access_keys: vec![key_draft("spare", "secret-spare")],
                        ..ProxyProfilePatch::empty()
                    },
                )
                .expect("third key");
            store
                .set_harness_override(
                    &profile.id,
                    HarnessKind::ClaudeCode,
                    true,
                    Some("k1".into()),
                )
                .expect("claude");
            store
                .set_harness_override(&profile.id, HarnessKind::Opencode, false, Some("k2".into()))
                .expect("opencode");
            (profile.id.clone(), store.get(&profile.id).expect("profile"))
        };

        // An older daemon renames the profile and flips a toggle, writing the
        // file in its own shape.
        old_daemon_rewrite(dir.path(), |value| {
            value["profiles"][0]["name"] = "renamed".into();
            value["profiles"][0]["harnesses"]["codex"] = serde_json::json!({"enabled": true});
        });
        let raw = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert!(!raw.contains("access_key"));

        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        let after = store.get(&id).expect("profile");
        assert_eq!(after.name, "renamed", "the older daemon's edit is kept");
        assert_eq!(keys_of(&after), keys_of(&before));
        assert_eq!(
            keys_of(&after)
                .iter()
                .map(|(_, label, _)| label.as_str())
                .collect::<Vec<_>>(),
            ["main", "cheap", "spare"]
        );
        assert_eq!(
            choice(&after, HarnessKind::ClaudeCode).as_deref(),
            Some("k1")
        );
        assert_eq!(choice(&after, HarnessKind::Opencode).as_deref(), Some("k2"));
        assert!(store.active_for(HarnessKind::Codex).is_some());
        // New keys keep counting past the old ones.
        let patched = store
            .update(
                &id,
                ProxyProfilePatch {
                    add_access_keys: vec![key_draft("later", "secret-later")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("add");
        assert_eq!(patched.access_keys[3].id, "k3");
    }

    #[test]
    fn an_older_daemon_adding_removing_or_editing_the_key_is_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let (kept, gone) = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let kept = store.add(multi("kept")).expect("kept").id;
            let gone = store.add(multi("gone")).expect("gone").id;
            (kept, gone)
        };
        // The older daemon removes `gone` (deleting its management and
        // `api-key` secrets), clears `kept`'s `api-key`, and adds a profile
        // of its own with one key.
        secrets
            .delete(&secret_key(gone.as_str(), API_SECRET))
            .expect("delete");
        secrets
            .delete(&secret_key(gone.as_str(), MANAGEMENT_SECRET))
            .expect("delete");
        secrets
            .delete(&secret_key(kept.as_str(), API_SECRET))
            .expect("clear");
        secrets
            .set("proxy/proxy_2/api-key", "secret-added")
            .expect("seed");
        old_daemon_rewrite(dir.path(), |value| {
            let profiles = value["profiles"].as_array_mut().expect("profiles");
            profiles.retain(|profile| profile["id"] != gone.as_str());
            profiles.push(serde_json::json!({
                "id": "proxy_2", "name": "added", "base_url": "http://127.0.0.1:8319",
                "default": false, "harnesses": {}
            }));
            value["next_id"] = 3.into();
        });

        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        // `k0` followed its cleared secret; `k1` stayed.
        let reread = store.get(&kept).expect("kept");
        assert_eq!(
            keys_of(&reread),
            [("k1".into(), "cheap".into(), Some("secret-cheap".into()))]
        );
        // The added profile is migrated like any from before access keys.
        let added = store.get(&ProxyProfileId::new("proxy_2")).expect("added");
        assert_eq!(
            keys_of(&added),
            [("k0".into(), "Default".into(), Some("secret-added".into()))]
        );
        // The removed profile's entry and its other secrets are gone.
        assert!(store.get(&gone).is_none());
        assert_eq!(
            secrets.get(&key_secret(gone.as_str(), "k1")).expect("get"),
            None
        );
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(!keys.contains(gone.as_str()));

        // The older daemon sets the key again: `k0` comes back, first, under
        // a label that does not clash.
        drop(store);
        secrets
            .set(&secret_key(kept.as_str(), API_SECRET), "secret-again")
            .expect("set");
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        let reread = store.get(&kept).expect("kept");
        assert_eq!(reread.access_keys[0].id, "k0");
        assert_eq!(reread.api_key(), Some("secret-again"));
    }

    /// A store whose reads fail, as a locked keychain does.
    #[derive(Debug, Default)]
    struct UnreadableStore(MemorySecretStore);

    impl SecretStore for UnreadableStore {
        fn get(&self, _key: &str) -> Result<Option<String>, ProxyError> {
            Err(ProxyError::new(ProxyErrorKind::Secret, "locked"))
        }
        fn set(&self, key: &str, value: &str) -> Result<(), ProxyError> {
            self.0.set(key, value)
        }
        fn delete(&self, key: &str) -> Result<(), ProxyError> {
            self.0.delete(key)
        }
    }

    #[test]
    fn an_unreadable_secret_store_keeps_the_first_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let store =
                ProfileStore::open(dir.path(), Arc::new(MemorySecretStore::new())).expect("open");
            store.add(multi("home")).expect("add");
        }
        let store =
            ProfileStore::open(dir.path(), Arc::new(UnreadableStore::default())).expect("reopen");
        let profile = store.get(&ProxyProfileId::new("proxy_0")).expect("profile");
        assert_eq!(
            profile
                .access_keys
                .iter()
                .map(|key| key.id.as_str())
                .collect::<Vec<_>>(),
            ["k0", "k1"]
        );
        // Told apart from a key with no secret, for Test to say so.
        assert!(profile.access_keys.iter().all(|key| key.unreadable));
    }

    #[test]
    fn a_profile_file_that_kept_keys_in_itself_moves_them_to_the_key_file() {
        // What this branch's earlier commits wrote: keys inside the profile
        // file, `version: 1`, no key file.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = serde_json::json!({
            "version": 1,
            "next_id": 1,
            "profiles": [{
                "id": "proxy_0", "name": "home", "base_url": "http://127.0.0.1:8317",
                "default": true,
                "harnesses": {"claude-code": {"enabled": true, "access_key": "k1"}},
                "access_keys": [{"id": "k0", "label": "main"}, {"id": "k1", "label": "cheap"}],
                "next_key": 2
            }]
        });
        std::fs::write(
            dir.path().join(METADATA_FILE),
            serde_json::to_vec(&file).expect("json"),
        )
        .expect("write");
        let secrets = Arc::new(MemorySecretStore::new());
        secrets
            .set("proxy/proxy_0/api-key", "secret-main")
            .expect("seed");
        secrets
            .set("proxy/proxy_0/api-key/k1", "secret-cheap")
            .expect("seed");
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
        let profile = store.get(&ProxyProfileId::new("proxy_0")).expect("profile");
        assert_eq!(
            keys_of(&profile),
            [
                ("k0".into(), "main".into(), Some("secret-main".into())),
                ("k1".into(), "cheap".into(), Some("secret-cheap".into())),
            ]
        );
        assert_eq!(
            choice(&profile, HarnessKind::ClaudeCode).as_deref(),
            Some("k1")
        );
        let raw = std::fs::read_to_string(dir.path().join(METADATA_FILE)).expect("read");
        assert!(!raw.contains("access_keys") && !raw.contains("version"));
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(keys.contains("cheap"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(KEYS_FILE))
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // And it survives an older daemon from here on.
        old_daemon_rewrite(dir.path(), |_| {});
        drop(store);
        let store = ProfileStore::open(dir.path(), secrets).expect("reopen");
        let profile = store.get(&ProxyProfileId::new("proxy_0")).expect("profile");
        assert_eq!(profile.access_keys.len(), 2);
        assert_eq!(
            choice(&profile, HarnessKind::ClaudeCode).as_deref(),
            Some("k1")
        );
    }

    /// A store whose deletes can be refused, as a keychain may refuse them.
    #[derive(Debug, Default)]
    struct StubbornStore {
        inner: MemorySecretStore,
        refuse: std::sync::atomic::AtomicBool,
    }

    impl SecretStore for StubbornStore {
        fn get(&self, key: &str) -> Result<Option<String>, ProxyError> {
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> Result<(), ProxyError> {
            self.inner.set(key, value)
        }
        fn delete(&self, key: &str) -> Result<(), ProxyError> {
            if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ProxyError::new(ProxyErrorKind::Secret, "refused"));
            }
            self.inner.delete(key)
        }
    }

    #[test]
    fn a_removed_first_key_whose_secret_could_not_be_deleted_stays_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(StubbornStore::default());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let profile = store.add(multi("home")).expect("add");
            store
                .set_harness_override(&profile.id, HarnessKind::Codex, true, None)
                .expect("codex on the first key");
            secrets
                .refuse
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let patched = store
                .update(
                    &profile.id,
                    ProxyProfilePatch {
                        remove_access_keys: vec![FIRST_KEY_ID.into()],
                        ..ProxyProfilePatch::empty()
                    },
                )
                .expect("the removal itself succeeds");
            assert_eq!(patched.access_keys.len(), 1);
            profile.id
        };
        // The secret outlived the key.
        assert!(
            secrets
                .get(&secret_key(id.as_str(), API_SECRET))
                .expect("get")
                .is_some()
        );

        // A restart does not bring "main" back, and Codex stays on "cheap".
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        let profile = store.get(&id).expect("profile");
        assert_eq!(
            profile
                .access_keys
                .iter()
                .map(|key| key.id.as_str())
                .collect::<Vec<_>>(),
            ["k1"]
        );
        assert_eq!(
            store
                .active_for(HarnessKind::Codex)
                .and_then(|active| active.key().map(|key| key.label.clone())),
            Some("cheap".into())
        );

        // Once the store lets go, the next start deletes the secret and
        // forgets the mark...
        drop(store);
        secrets
            .refuse
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        assert!(
            secrets
                .get(&secret_key(id.as_str(), API_SECRET))
                .expect("get")
                .is_none()
        );
        assert_eq!(store.get(&id).expect("profile").access_keys.len(), 1);
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(!keys.contains("pending_deletes"));

        // ...so an older daemon setting the key again is followed as before.
        drop(store);
        secrets
            .set(&secret_key(id.as_str(), API_SECRET), "secret-again")
            .expect("set");
        let store = ProfileStore::open(dir.path(), secrets).expect("reopen");
        assert_eq!(store.get(&id).expect("profile").access_keys[0].id, "k0");
    }

    /// A store that refuses to write any secret whose name contains `refuse`.
    #[derive(Debug, Default)]
    struct PickyStore {
        inner: MemorySecretStore,
        refuse: std::sync::Mutex<Option<String>>,
    }

    impl SecretStore for PickyStore {
        fn get(&self, key: &str) -> Result<Option<String>, ProxyError> {
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> Result<(), ProxyError> {
            let refuse = self.refuse.lock().expect("lock").clone();
            if refuse.is_some_and(|part| key.contains(&part)) {
                return Err(ProxyError::new(ProxyErrorKind::Secret, "refused"));
            }
            self.inner.set(key, value)
        }
        fn delete(&self, key: &str) -> Result<(), ProxyError> {
            self.inner.delete(key)
        }
    }

    #[test]
    fn a_patch_whose_later_secret_fails_puts_back_the_earlier_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(PickyStore::default());
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
        let profile = store.add(multi("home")).expect("add");
        let files = |dir: &Path| {
            (
                std::fs::read_to_string(dir.join(METADATA_FILE)).expect("profiles"),
                std::fs::read_to_string(dir.join(KEYS_FILE)).expect("keys"),
            )
        };
        let before = files(dir.path());
        // The new key (k2) is written after k0's replacement, and refused.
        *secrets.refuse.lock().expect("lock") = Some("api-key/k2".into());
        let error = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    api_key: Some("secret-replaced".into()),
                    management_key: Some("mgmt-replaced".into()),
                    add_access_keys: vec![key_draft("spare", "secret-spare")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect_err("refused");
        assert_eq!(error.kind, ProxyErrorKind::Secret);
        let reread = store.get(&profile.id).expect("profile");
        assert_eq!(reread.api_key(), Some("secret-main"), "k0 is put back");
        assert_eq!(reread.management_key.as_deref(), Some("mgmt"));
        assert_eq!(reread.access_keys.len(), 2);
        assert_eq!(files(dir.path()), before);
    }

    #[test]
    fn a_save_that_fails_leaves_no_key_file_for_the_next_start_to_apply() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
        let profile = store.add(multi("home")).expect("add");
        let keys_before = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("keys");
        // The key file can be written, the profile file cannot: its temp
        // path is taken by a directory.
        let blocker = dir.path().join(METADATA_FILE).with_extension("json.tmp");
        std::fs::create_dir(&blocker).expect("blocker");
        let error = store
            .update(
                &profile.id,
                ProxyProfilePatch {
                    api_key: Some("secret-replaced".into()),
                    add_access_keys: vec![key_draft("spare", "secret-spare")],
                    remove_access_keys: vec!["k1".into()],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect_err("the save fails");
        assert_eq!(error.kind, ProxyErrorKind::Secret);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("keys"),
            keys_before,
            "the key file is back to the old state"
        );
        assert_eq!(
            secrets
                .get("proxy/proxy_0/api-key")
                .expect("get")
                .as_deref(),
            Some("secret-main")
        );
        assert_eq!(
            secrets.get("proxy/proxy_0/api-key/k2").expect("get"),
            None,
            "the new key's secret is gone again"
        );
        // A restart sees the profile as it was.
        drop(store);
        std::fs::remove_dir(&blocker).expect("unblock");
        let store = ProfileStore::open(dir.path(), secrets).expect("reopen");
        let reread = store.get(&profile.id).expect("profile");
        assert_eq!(
            reread
                .access_keys
                .iter()
                .map(|key| key.label.as_str())
                .collect::<Vec<_>>(),
            ["main", "cheap"]
        );
        assert_eq!(reread.api_key(), Some("secret-main"));
    }

    #[test]
    fn a_profile_s_first_key_is_always_k0_so_an_older_daemon_finds_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let mut keyless = draft("home");
            keyless.api_key = None;
            store.add(keyless).expect("add").id
        };
        // After a restart the first key added is still `k0`, under the name
        // a daemon from before access keys reads.
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        let patched = store
            .update(
                &id,
                ProxyProfilePatch {
                    add_access_keys: vec![key_draft("main", "secret-main")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("add key");
        assert_eq!(patched.access_keys[0].id, "k0");
        assert_eq!(
            secrets
                .get(&secret_key(id.as_str(), API_SECRET))
                .expect("get")
                .as_deref(),
            Some("secret-main")
        );
        // Removing every key and adding one in the same change gives `k0`
        // again, with the new secret (not deleted after the write).
        let patched = store
            .update(
                &id,
                ProxyProfilePatch {
                    remove_access_keys: vec!["k0".into()],
                    add_access_keys: vec![key_draft("fresh", "secret-fresh")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("replace");
        assert_eq!(patched.access_keys[0].id, "k0");
        assert_eq!(patched.api_key(), Some("secret-fresh"));
        // Later keys keep counting.
        let patched = store
            .update(
                &id,
                ProxyProfilePatch {
                    add_access_keys: vec![key_draft("cheap", "secret-cheap")],
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("second");
        assert_eq!(patched.access_keys[1].id, "k1");
    }

    #[test]
    fn a_missing_profile_file_never_deletes_a_secret() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(MemorySecretStore::new());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            store.add(multi("home")).expect("add").id
        };
        let backup = std::fs::read(dir.path().join(METADATA_FILE)).expect("backup");
        std::fs::remove_file(dir.path().join(METADATA_FILE)).expect("reset");

        // With no profile file nothing is known to be removed.
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        assert!(store.all().is_empty());
        assert_eq!(
            secrets
                .get(&key_secret(id.as_str(), "k1"))
                .expect("get")
                .as_deref(),
            Some("secret-cheap")
        );
        // A new profile does not take the detached entry's id.
        let other = store.add(draft("other")).expect("add").id;
        assert_ne!(other, id);
        drop(store);
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        assert_eq!(
            secrets
                .get(&key_secret(id.as_str(), "k1"))
                .expect("get")
                .as_deref(),
            Some("secret-cheap"),
            "still kept once a profile file exists again"
        );
        drop(store);

        // The backup comes back: the profile has its keys again.
        std::fs::write(dir.path().join(METADATA_FILE), backup).expect("restore");
        let store = ProfileStore::open(dir.path(), secrets).expect("reopen");
        let restored = store.get(&id).expect("profile");
        assert_eq!(
            keys_of(&restored),
            [
                ("k0".into(), "main".into(), Some("secret-main".into())),
                ("k1".into(), "cheap".into(), Some("secret-cheap".into())),
            ]
        );
    }

    /// Counts reads per secret name.
    #[derive(Debug, Default)]
    struct CountingStore {
        inner: MemorySecretStore,
        reads: std::sync::Mutex<Vec<String>>,
    }

    impl CountingStore {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.reads.lock().expect("lock"))
        }
    }

    impl SecretStore for CountingStore {
        fn get(&self, key: &str) -> Result<Option<String>, ProxyError> {
            self.reads.lock().expect("lock").push(key.to_owned());
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> Result<(), ProxyError> {
            self.inner.set(key, value)
        }
        fn delete(&self, key: &str) -> Result<(), ProxyError> {
            self.inner.delete(key)
        }
    }

    #[test]
    fn listing_and_starting_a_session_read_only_what_they_need() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(CountingStore::default());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let id = store.add(multi("home")).expect("add").id;
            store
                .set_harness_override(&id, HarnessKind::Codex, true, Some("k1".into()))
                .expect("toggle");
            id
        };
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        secrets.take();

        // A subagent's credential label reads nothing.
        assert_eq!(
            store.route_labels(HarnessKind::Codex),
            Some(("home".into(), Some("cheap".into()), true))
        );
        assert!(secrets.take().is_empty());

        // A session reads its own key and nothing else.
        let active = store.active_for(HarnessKind::Codex).expect("routed");
        assert_eq!(
            active.key().and_then(|key| key.secret.as_deref()),
            Some("secret-cheap")
        );
        assert_eq!(secrets.take(), [key_secret(id.as_str(), "k1")]);

        // The list reads what it does not know yet, once.
        let listed = store.public_profiles(&HashMap::new());
        assert!(listed[0].has_management_key);
        assert_eq!(
            listed[0]
                .access_keys
                .iter()
                .map(|key| key.has_secret)
                .collect::<Vec<_>>(),
            [Some(true), Some(true)]
        );
        let first = secrets.take();
        assert!(!first.is_empty() && first.len() <= 3, "{first:?}");
        store.public_profiles(&HashMap::new());
        store.public(&id, None).expect("profile");
        assert!(
            secrets.take().is_empty(),
            "the second listing reads nothing"
        );

        // A change through the store is seen at once.
        store
            .update(
                &id,
                ProxyProfilePatch {
                    clear_management_key: true,
                    ..ProxyProfilePatch::empty()
                },
            )
            .expect("clear");
        assert!(!store.public(&id, None).expect("profile").has_management_key);
    }

    fn refuse(secrets: &StubbornStore, on: bool) {
        secrets
            .refuse
            .store(on, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn a_removed_key_whose_secret_could_not_be_deleted_is_retried_at_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(StubbornStore::default());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let id = store.add(multi("home")).expect("add").id;
            refuse(&secrets, true);
            store
                .update(
                    &id,
                    ProxyProfilePatch {
                        remove_access_keys: vec!["k1".into()],
                        ..ProxyProfilePatch::empty()
                    },
                )
                .expect("removed");
            id
        };
        let name = key_secret(id.as_str(), "k1");
        assert!(
            secrets.get(&name).expect("get").is_some(),
            "the secret outlived the key"
        );
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(keys.contains("pending_deletes"));
        assert!(keys.contains(&digest("secret-cheap")));
        assert!(!keys.contains("secret-cheap"), "a digest, never the secret");

        // Still refused: kept for the next start.
        drop(ProfileStore::open(dir.path(), secrets.clone()).expect("reopen"));
        assert!(secrets.get(&name).expect("get").is_some());
        // Allowed: deleted, and the entry goes.
        refuse(&secrets, false);
        drop(ProfileStore::open(dir.path(), secrets.clone()).expect("reopen"));
        assert!(secrets.get(&name).expect("get").is_none());
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(!keys.contains("pending_deletes"));
    }

    #[test]
    fn a_new_api_key_set_by_an_older_daemon_is_not_deleted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(StubbornStore::default());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            let id = store.add(multi("home")).expect("add").id;
            refuse(&secrets, true);
            store
                .update(
                    &id,
                    ProxyProfilePatch {
                        remove_access_keys: vec!["k0".into()],
                        ..ProxyProfilePatch::empty()
                    },
                )
                .expect("removed");
            id
        };
        // After a downgrade the older daemon stores a different key under
        // `api-key`; the refused delete was for the old one.
        refuse(&secrets, false);
        secrets
            .set(
                &secret_key(id.as_str(), API_SECRET),
                "secret-from-old-daemon",
            )
            .expect("set");
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        let profile = store.get(&id).expect("profile");
        assert_eq!(profile.access_keys[0].id, "k0", "the new key is followed");
        assert_eq!(profile.api_key(), Some("secret-from-old-daemon"));
        let keys = std::fs::read_to_string(dir.path().join(KEYS_FILE)).expect("key file");
        assert!(!keys.contains("pending_deletes"));
    }

    #[test]
    fn a_key_file_with_the_earlier_retired_mark_still_keeps_k0_away() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(StubbornStore::default());
        let id = {
            let store = ProfileStore::open(dir.path(), secrets.clone()).expect("open");
            store.add(multi("home")).expect("add").id
        };
        // What this branch wrote before `pending_deletes`: k0 gone, its
        // secret left, a bare mark.
        let path = dir.path().join(KEYS_FILE);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        let entry = &mut file["profiles"][id.as_str()];
        entry["keys"] = serde_json::json!([{"id": "k1", "label": "cheap"}]);
        entry["first_key_retired"] = true.into();
        std::fs::write(&path, serde_json::to_vec(&file).expect("json")).expect("write");
        refuse(&secrets, true);
        let store = ProfileStore::open(dir.path(), secrets.clone()).expect("reopen");
        assert_eq!(store.get(&id).expect("profile").access_keys.len(), 1);
        let keys = std::fs::read_to_string(&path).expect("key file");
        assert!(keys.contains("pending_deletes") && !keys.contains("first_key_retired"));
    }
}
