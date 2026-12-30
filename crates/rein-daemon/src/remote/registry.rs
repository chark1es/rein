//! The persisted device registry: who may reach this daemon, and as what.
//!
//! The transport allowlist only says a Noise key may complete a handshake. This
//! registry says what that key is allowed to *do*, and it is the single source
//! of authorisation for `/secure` (client devices) and `/secure-mcp` (peer
//! daemons). Every entry records:
//!
//! - the key, which is the only identity the daemon trusts (it is proven by the
//!   Noise handshake; a device id or machine name from the relay or from a
//!   frame is a claim, never an identity);
//! - the [`Role`]: a `Client` device holds scopes, a `Host` peer daemon holds
//!   none and may only use the MCP tunnel;
//! - the [`Provenance`]: `Connect` entries are managed by rein-connect (its
//!   snapshots are authoritative), `Direct` ones came from a LAN/tailnet pairing
//!   and are only removed by an explicit revoke.
//!
//! One key can hold both grants: a phone pairs over the LAN and signs in to
//! rein-connect with the same Noise key. A connect entry then carries the
//! direct pairing in [`Entry::direct`]. The grants stay independent: the key
//! holds the union of the live ones, and losing one (a sign-out, a snapshot,
//! a revoked direct pairing) leaves the other exactly as it was.
//!
//! A key with no entry is denied. The file survives restarts so pairing state
//! and scopes are not forgotten, and the transport allowlist is rebuilt from it.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use rein_protocol::{HostId, PairScope, PairingConfirmation, ProtoError, ProtoErrorCode};
use rein_transport::keys::{KEY_LEN, read_secret_file, write_secret_file};
use rein_transport::server_session::PairingPolicy;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What a registered key is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A user device (phone, browser, desktop) that holds [`PairScope`]s.
    Client,
    /// A peer daemon allowed to open the MCP tunnel, nothing else.
    Host,
}

/// How a device got its entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Paired through rein-connect; connect snapshots are authoritative.
    Connect,
    /// Paired over LAN/tailnet with a one-time secret.
    Direct,
}

/// One registered key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Noise static key, hex.
    pub key: String,
    /// Connect device id for `Connect` clients; the daemon's device label for
    /// hosts, when known.
    pub device_id: Option<String>,
    /// Client or peer daemon.
    pub role: Role,
    /// Scopes held. Always contains `view` for a client; empty for a host.
    pub scopes: Vec<PairScope>,
    /// Pairing provenance.
    pub provenance: Provenance,
    /// The machine a `Host` entry stands for.
    pub machine: Option<String>,
    /// A relay-provisioned device whose key was announced but not admitted
    /// until the host confirms the pairing. Pending entries have no effective
    /// scopes and are kept off the transport allowlist.
    #[serde(default)]
    pub pending: bool,
    /// When a direct pairing completed. Older files lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Confirmed by this run's authoritative source: a connect snapshot for a
    /// connect client, a peer report for a peer daemon, or the pairing itself
    /// for a direct one. Never serialised: every connect entry starts a restart
    /// unverified, so a revocation that happened while the daemon could not
    /// reach connect cannot outlive it.
    #[serde(skip)]
    pub verified: bool,
    /// A direct (LAN/tailnet) pairing the same key holds next to its connect
    /// grant. Only a connect client carries one; a key paired only directly
    /// is a `Direct` entry. It does not depend on connect, so it is in effect
    /// whatever the connect grant's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<DirectGrant>,
    /// The connect grant is in effect because rein-connect vouches for the
    /// device through the account (ADR-097), not because the host confirmed
    /// a code. If the relay later lists it as a pairing (a code was claimed),
    /// the grant waits for the host's confirmation like any new pairing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account: bool,
    /// When an account grant stops being in effect unless rein-connect lists
    /// the device again (ADR-097): the latest expiry of the device's live
    /// sessions, as the relay reported it. Checked on every request, on this
    /// daemon's clock with [`LINK_EXPIRY_SKEW`] to spare. `None` for every
    /// other grant, and from relays that do not report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// How far this daemon's clock may run ahead of rein-connect's before an
/// account grant that is still live there counts as lapsed here.
pub const LINK_EXPIRY_SKEW: chrono::TimeDelta = chrono::TimeDelta::seconds(60);

/// A clock for the registry; see [`DeviceRegistry::set_clock`].
pub type Clock = std::sync::Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>;

/// The registry's clock: the system's unless one was set.
#[derive(Default)]
struct ClockCell(RwLock<Option<Clock>>);

impl std::fmt::Debug for ClockCell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Clock")
    }
}

impl ClockCell {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        match &*self
            .0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            Some(clock) => clock(),
            None => chrono::Utc::now(),
        }
    }
}

/// A direct pairing held next to a connect grant; see [`Entry::direct`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectGrant {
    /// Scopes the direct pairing granted.
    pub scopes: Vec<PairScope>,
    /// When the direct pairing completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Entry {
    fn key_bytes(&self) -> Option<[u8; KEY_LEN]> {
        hex::decode(&self.key).ok()?.as_slice().try_into().ok()
    }

    /// Whether this entry's own grant is in effect at `now`: confirmed by the
    /// host, verified by this run's source and, for an account grant, not
    /// past its expiry.
    fn grant_live(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        !self.pending && self.verified && !self.lapsed(now)
    }

    /// Whether this entry's account grant has lapsed at `now`.
    fn lapsed(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.expires_at
            .is_some_and(|expires| now > expires + LINK_EXPIRY_SKEW)
    }

    fn admits(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.grant_live(now) || self.direct.is_some()
    }

    /// The scopes in effect at `now`: the union of the live grants.
    fn effective_scopes(&self, now: chrono::DateTime<chrono::Utc>) -> Vec<PairScope> {
        let Some(direct) = &self.direct else {
            return self.scopes.clone();
        };
        let mut scopes = direct.scopes.clone();
        if self.grant_live(now) {
            scopes.extend(self.scopes.iter().copied());
        }
        PairScope::normalize(scopes)
    }

    /// What this entry authorises at `now`, if anything.
    fn authorization(&self, now: chrono::DateTime<chrono::Utc>) -> Option<Authorization> {
        self.admits(now).then(|| Authorization {
            role: self.role,
            scopes: self.effective_scopes(now),
            device_id: self.device_id.clone(),
            provenance: self.effective_provenance(now),
            machine: self.machine.clone().map(HostId::new),
            account: self.account && self.grant_live(now),
        })
    }

    /// The grant `authorization` reports: the connect grant while it is live,
    /// otherwise the direct pairing the key also holds.
    fn effective_provenance(&self, now: chrono::DateTime<chrono::Utc>) -> Provenance {
        if self.direct.is_some() && !self.grant_live(now) {
            Provenance::Direct
        } else {
            self.provenance
        }
    }

    /// Whether this is a client the direct-pairing list shows.
    fn has_direct_grant(&self) -> bool {
        self.role == Role::Client
            && (self.provenance == Provenance::Direct || self.direct.is_some())
    }

    /// A connect client with a direct pairing, seen as that direct pairing.
    fn as_direct(&self) -> Entry {
        match &self.direct {
            Some(direct) => Entry {
                key: self.key.clone(),
                device_id: None,
                role: Role::Client,
                scopes: direct.scopes.clone(),
                provenance: Provenance::Direct,
                machine: None,
                pending: false,
                paired_at: direct.paired_at,
                verified: true,
                direct: None,
                account: false,
                expires_at: None,
            },
            None => self.clone(),
        }
    }

    /// Drops this entry's connect grant. A key that also holds a direct
    /// pairing becomes that direct pairing again; returns whether anything is
    /// left, so the caller keeps the entry.
    fn drop_connect_grant(&mut self) -> bool {
        match self.direct.take() {
            Some(direct) => {
                *self = Entry {
                    key: std::mem::take(&mut self.key),
                    device_id: None,
                    role: Role::Client,
                    scopes: direct.scopes,
                    provenance: Provenance::Direct,
                    machine: None,
                    pending: false,
                    paired_at: direct.paired_at,
                    verified: true,
                    direct: None,
                    account: false,
                    expires_at: None,
                };
                true
            }
            None => false,
        }
    }
}

/// Why a registry change could not be made durable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistError(String);
impl PersistError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PersistError {}

fn confirmation_id(device_id: &str, key: &[u8; KEY_LEN]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(device_id.as_bytes());
    hash.update(key);
    hash.finalize().to_hex().to_string()
}

/// The key a pairing decision applied to and whether it was a confirmation.
/// `None` means there was no pending device to decide.
pub type PairingDecision = Option<([u8; KEY_LEN], bool)>;

/// What the registry knows about an authenticated key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authorization {
    /// Client or host.
    pub role: Role,
    /// Scopes held (clients only).
    pub scopes: Vec<PairScope>,
    /// Connect device id or host label.
    pub device_id: Option<String>,
    /// Pairing provenance.
    pub provenance: Provenance,
    /// Machine a host entry stands for.
    pub machine: Option<HostId>,
    /// Admitted through an account grant that is live now: rein-connect
    /// vouches the device is an app of this computer's account (ADR-097).
    pub account: bool,
}

/// A device as reported by connect, for reconciliation.
#[derive(Clone, Debug)]
pub struct ConnectEntry {
    /// Connect device id.
    pub device_id: String,
    /// Noise static key.
    pub key: [u8; KEY_LEN],
    /// Granted scopes; an empty list is read as `view` only.
    pub scopes: Vec<PairScope>,
    /// rein-connect vouches for the device through the account (ADR-097):
    /// it is admitted at once, with no code comparison.
    pub account_trusted: bool,
    /// When that account grant lapses; see [`Entry::expires_at`].
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// How a connect grant being written stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectGrant {
    /// Admitted: the host confirmed it, or the caller decided.
    Confirmed,
    /// Admitted because rein-connect vouches for it through the account,
    /// until the expiry it gave, if any.
    Account(Option<chrono::DateTime<chrono::Utc>>),
    /// Announced by the relay as a pairing: waits for the host unless it
    /// was already confirmed.
    Announced,
}

/// Preserve the array format older daemons read. Each entry in a replacement
/// acknowledges the exact sidecar revision already applied to it. No marker,
/// or disagreement between entries, means the removals still take precedence.
#[derive(Serialize, Deserialize)]
struct StoredEntry<T> {
    #[serde(flatten)]
    entry: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applied_revocations: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed_keys: Vec<[u8; KEY_LEN]>,
}

// Keep every live grant readable by older daemons. Only a registry with no
// grants needs a separate shape to hold the last device's removal.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyRegistry {
    removed_keys: Vec<[u8; KEY_LEN]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applied_revocations: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredRegistry {
    Entries(Vec<StoredEntry<Entry>>),
    Empty(EmptyRegistry),
}

#[derive(Debug, Default)]
struct Revocations {
    /// Explicit removals only. A refusal hint, never a source of grants.
    removed_keys: Vec<[u8; KEY_LEN]>,
    /// Last revision committed to devices.json, even after cleanup.
    applied: Option<Uuid>,
    /// The sidecar still on disk, pending application or cleanup.
    revision: Option<Uuid>,
    keys: BTreeSet<String>,
    legacy: bool,
    unsaved: bool,
}

impl Revocations {
    fn load(path: &Path) -> Result<Self, PersistError> {
        let mut notes = Self::default();
        let Some(bytes) = read_secret_file(path).map_err(|e| PersistError::new(e.to_string()))?
        else {
            return Ok(notes);
        };
        for line in String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            if let Some(id) = line.strip_prefix("revision:") {
                if notes.revision.is_some() {
                    return Err(PersistError::new("duplicate revocation revision"));
                }
                notes.revision = Some(
                    Uuid::parse_str(id)
                        .map_err(|_| PersistError::new("invalid revocation revision"))?,
                );
                continue;
            }
            let key = line
                .strip_prefix("connect:")
                .or_else(|| line.strip_prefix("direct:"))
                .unwrap_or(line);
            if key.len() != KEY_LEN * 2 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(PersistError::new("invalid device revocation"));
            }
            notes.keys.insert(line.to_ascii_lowercase());
        }
        notes.legacy = notes.revision.is_none() && !notes.keys.is_empty();
        Ok(notes)
    }

    fn revision_time(id: Uuid) -> Option<Duration> {
        let (seconds, nanos) = id.get_timestamp()?.to_unix();
        Some(Duration::new(seconds, nanos))
    }

    /// UUIDv7 timestamps can reveal a rollback, but cannot prove that a
    /// backup includes removals which never reached the registry. Compare
    /// only the time, not the random bits of IDs from the same millisecond.
    fn predates(&self, applied: Option<Uuid>) -> bool {
        self.revision
            .and_then(Self::revision_time)
            .zip(applied.and_then(Self::revision_time))
            .is_some_and(|(file, registry)| file < registry)
    }

    /// Keep the acknowledgement across writes if cleanup fails. An older
    /// daemon cannot interpret it, so retry cleanup before a downgrade.
    fn retry_cleanup(&mut self, registry: &Path) {
        if self.revision.is_none()
            || self.revision != self.applied
            || !self.keys.is_empty()
            || self.unsaved
        {
            return;
        }
        let path = registry.with_file_name("devices.revoked");
        // A retry may be much later. Never clear a different file that
        // appeared after the registry acknowledged our revision.
        match Self::load(&path) {
            Ok(current) if current.revision == self.revision => self.clear_acknowledged(&path),
            Ok(_) if matches!(path.try_exists(), Ok(false)) => self.revision = None,
            _ => {
                tracing::warn!(path = %path.display(), "could not verify the acknowledged revocation file");
            }
        }
    }

    fn clear_acknowledged(&mut self, path: &Path) {
        match std::fs::remove_file(path) {
            Ok(()) => self.revision = None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.revision = None,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not clear the device revocation sidecar")
            }
        }
    }

    fn save(&mut self, path: &Path) -> Result<(), PersistError> {
        // A new revision even for another removal of the very same key.
        // Legacy readers still see the individual hex lines.
        let mut revision = Uuid::now_v7();
        // A clock adjustment or two writes in one millisecond must not make
        // our own next removal look like a restored backup on restart.
        if let Some(last) = self.revision.or(self.applied).and_then(Self::revision_time)
            && Self::revision_time(revision) <= Some(last)
        {
            let next = last + Duration::from_millis(1);
            if next.as_millis() >= 1 << 48 {
                return Err(PersistError::new(
                    "device revocation timestamp out of range",
                ));
            }
            revision = Uuid::new_v7(uuid::Timestamp::from_unix(
                uuid::NoContext,
                next.as_secs(),
                next.subsec_nanos(),
            ));
        }
        let mut body = format!("revision:{revision}");
        for key in &self.keys {
            body.push('\n');
            body.push_str(key);
        }
        write_secret_file(path, body.as_bytes()).map_err(|e| PersistError::new(e.to_string()))?;
        self.revision = Some(revision);
        self.legacy = false;
        self.unsaved = false;
        Ok(())
    }
}

/// The persisted registry.
#[derive(Debug, Default)]
pub struct DeviceRegistry {
    entries: RwLock<HashMap<[u8; KEY_LEN], Entry>>,
    path: Option<PathBuf>,
    /// The file is there and could not be read, though nothing says that it is
    /// damaged. Nothing is saved over it in this run, unless it is gone by then.
    unread: AtomicBool,
    /// A sidecar we could not apply prevents all admissions and writes.
    revocation_error: Option<PersistError>,
    /// A failed removal left memory ahead of disk. Read and written only
    /// under the entries lock, like the revocation sidecar.
    dirty: AtomicBool,
    /// Always taken after the entries lock.
    revocations: Mutex<Revocations>,
    #[cfg(test)]
    writes: std::sync::atomic::AtomicUsize,
    /// Scopes the next direct pairing grants.
    pending_direct: Mutex<Option<Vec<PairScope>>>,
    /// Typed-code pairings waiting for a human to compare the SAS.
    confirmations: Mutex<Vec<PairingConfirmation>>,
    /// The clock account grants expire on.
    clock: ClockCell,
    /// Fired when the earliest account-grant expiry may have moved (a list
    /// from rein-connect, a new clock), so the expiry timer looks again.
    expiry_changed: tokio::sync::Notify,
    /// Invalidate cached grants and wake idle streams before releasing a write.
    grants: tokio::sync::watch::Sender<u64>,
    /// Fired when the relay reports that the account's machines or devices may
    /// have changed (snapshot, presence, pairing, revocation), so the peer
    /// directory refreshes on a push instead of polling connect.
    topology: tokio::sync::Notify,
    /// The rein-connect session whose devices the connect grants are
    /// (ADR-097). Taken before `entries` whenever both are held.
    owner: Mutex<Option<super::SessionIdentity>>,
    /// Test-only failure injection for the durable write.
    #[cfg(test)]
    fail_persist: std::sync::atomic::AtomicBool,
}

impl DeviceRegistry {
    /// An in-memory registry (tests, signed-out tools).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Opens (or creates) the registry stored at `path`.
    ///
    /// A missing file is an empty registry. A corrupt file is *also* an empty
    /// registry, never an open one: every device must pair again. So is a list
    /// a newer rein wrote, which waits beside it until a version that can read
    /// it starts and finds no other list (ADR-262).
    ///
    /// A file that cannot be read (its permissions, a failing disk) may hold
    /// every pairing still. It is left as it is, and until a start that can
    /// read it no change can be saved, so no new device is admitted. Once nothing
    /// is at the path any more there is no list to protect, and saving works.
    ///
    /// Connect entries load unverified: connect is the authority for them, and
    /// until this run's first snapshot (or peer report) arrives, a device that
    /// was revoked while the daemon was offline must not be admitted. Direct
    /// pairings do not depend on connect, so they load admitted.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut entries = HashMap::new();
        let mut unread = false;
        let mut applied = None;
        let mut removed_keys = Vec::new();
        match crate::atomic_file::read_secret_json::<StoredRegistry>(&path) {
            Ok(None) => {}
            Ok(Some(StoredRegistry::Empty(empty))) => {
                removed_keys = empty.removed_keys;
                applied = empty.applied_revocations;
            }
            Ok(Some(StoredRegistry::Entries(mut list))) => {
                if let Some(first) = list.first_mut() {
                    removed_keys = std::mem::take(&mut first.removed_keys);
                }
                applied = list
                    .first()
                    .and_then(|first| first.applied_revocations)
                    .filter(|id| {
                        list.iter()
                            .all(|item| item.applied_revocations == Some(*id))
                    });
                for StoredEntry { mut entry, .. } in list {
                    entry.verified = entry.provenance == Provenance::Direct;
                    if let Some(key) = entry.key_bytes() {
                        entries.insert(key, entry);
                    }
                }
            }
            Err(error) => {
                unread = true;
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "could not read the device registry; it is left as it is, and no device can pair until reind starts with it readable"
                )
            }
        }
        let sidecar = path.with_file_name("devices.revoked");
        let (mut notes, issue) = match Revocations::load(&sidecar) {
            Ok(notes) if notes.predates(applied) => (
                Revocations::default(),
                Some("is older than the removal record in devices.json"),
            ),
            Ok(notes) => (notes, None),
            Err(error) => {
                tracing::warn!(%error, path = %sidecar.display(), "could not read device revocations");
                (Revocations::default(), Some("cannot be read"))
            }
        };
        let revocation_error = issue.map(|reason| {
            // Direct pairings are the only grants restored without asking
            // Connect. Show their IDs the same way Settings does.
            let mut ids: Vec<_> = entries
                .iter()
                .filter(|(_, entry)| entry.has_direct_grant())
                .map(|(key, _)| hex::encode_upper(&key[..4]))
                .collect();
            ids.sort_unstable();
            let devices = if ids.is_empty() {
                String::new()
            } else {
                format!(" Check directly paired devices {}.", ids.join(", "))
            };
            let warning = PersistError::new(format!(
                "{} {reason}. Device access and pairing are blocked.{devices} \
                 Keep this computer isolated until you review the device list after restarting. \
                 Fix permissions or restore a copy made after the last device removal with its matching devices.revoked.key, then restart reind. \
                 Without a current copy, stop reind, move devices.json, devices.revoked and any devices.unread.json aside with their .key files, then restart reind and pair again.",
                sidecar.display()
            ));
            tracing::warn!("{warning}");
            entries.clear();
            warning
        });
        if revocation_error.is_none() && removed_keys.len() <= PairingPolicy::RECENT_REVOCATIONS {
            removed_keys.retain(|key| !entries.contains_key(key));
            notes.removed_keys = removed_keys;
        }
        notes.applied = applied;
        if applied.is_some() && applied == notes.revision {
            notes.keys.clear();
        }
        let registry = Self {
            entries: RwLock::new(entries),
            revocations: Mutex::new(notes),
            path: Some(path),
            unread: AtomicBool::new(unread),
            revocation_error,
            dirty: AtomicBool::new(false),
            #[cfg(test)]
            writes: Default::default(),
            pending_direct: Mutex::new(None),
            confirmations: Mutex::new(Vec::new()),
            clock: ClockCell::default(),
            expiry_changed: tokio::sync::Notify::new(),
            grants: Default::default(),
            topology: tokio::sync::Notify::new(),
            owner: Mutex::new(None),
            #[cfg(test)]
            fail_persist: std::sync::atomic::AtomicBool::new(false),
        };
        registry.apply_pending_revocations();
        registry
    }

    /// The topology-change signal; see the field docs.
    pub fn topology(&self) -> &tokio::sync::Notify {
        &self.topology
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<[u8; KEY_LEN], Entry>> {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Applies `change`, then persists. When `rollback` is set, a failed write
    /// restores the previous entries so an admission the file cannot record is
    /// not in effect for this run either. A revocation passes `false`: staying
    /// revoked in memory is safer than putting a revoked key back.
    fn mutate<R>(
        &self,
        rollback: bool,
        change: impl FnOnce(&mut HashMap<[u8; KEY_LEN], Entry>) -> R,
    ) -> (R, Result<(), PersistError>) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = guard.clone();
        let result = change(&mut guard);
        (result, self.persist_change(&mut guard, before, rollback))
    }

    fn persist_change(
        &self,
        guard: &mut HashMap<[u8; KEY_LEN], Entry>,
        before: HashMap<[u8; KEY_LEN], Entry>,
        rollback: bool,
    ) -> Result<(), PersistError> {
        let mut persisted = self.persist(guard);
        if let Err(error) = &persisted {
            if rollback {
                *guard = before;
            } else if let Err(sidecar) = self.record_removals(&before, guard) {
                persisted = Err(PersistError::new(format!(
                    "The removal holds only until rein restarts. Rein will retry saving it within a minute. Registry error: {error}. Revocation file error: {sidecar}"
                )));
            }
        }
        self.invalidate_grants();
        persisted
    }

    /// The path and repair instructions belong only on this computer.
    pub(crate) fn pairing_warning(&self, origin: &super::SessionOrigin) -> Option<String> {
        if origin.is_remote() {
            return None;
        }
        if let Some(error) = &self.revocation_error {
            return Some(error.to_string());
        }
        let path = self.path.as_ref()?.with_file_name("devices.revoked");
        let notes = self.revocations.lock().unwrap_or_else(|p| p.into_inner());
        let issue = if notes.unsaved {
            "A device removal is only in memory. Do not restart or downgrade until it is saved."
        } else if !notes.keys.is_empty() {
            "A device removal is waiting to be saved in devices.json."
        } else if notes.revision.is_some() {
            "A device removal was saved but its recovery file could not be cleared."
        } else {
            return None;
        };
        Some(format!(
            "{issue} Check free space and permissions. Rein retries every minute. Only downgrade once {} is gone.",
            path.display()
        ))
    }

    fn invalidate_grants(&self) {
        self.grants
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub(crate) fn grant_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.grants.subscribe()
    }

    fn persist(&self, entries: &HashMap<[u8; KEY_LEN], Entry>) -> Result<(), PersistError> {
        if let Some(error) = &self.revocation_error {
            return Err(error.clone());
        }
        #[cfg(test)]
        self.writes.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        if self
            .fail_persist
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PersistError::new("injected persist failure"));
        }
        let mut notes = self.revocations.lock().unwrap_or_else(|p| p.into_inner());
        // Even a pending new pairing supersedes the old removal. A failed
        // admission must leave the old refusal in place along with its grant state.
        let mut removed_keys = notes.removed_keys.clone();
        removed_keys.retain(|key| !entries.contains_key(key));
        let Some(path) = &self.path else {
            notes.removed_keys = removed_keys;
            return Ok(());
        };
        if self.unread.load(Ordering::Relaxed) {
            // A list that can be read by now still holds pairings this run does
            // not know; only a file that is gone leaves nothing to lose.
            if matches!(read_secret_file(path), Ok(None)) {
                self.unread.store(false, Ordering::Relaxed);
            }
        }
        if self.unread.load(Ordering::Relaxed) {
            return Err(PersistError::new(format!(
                "the device list {} could not be read when reind started, so nothing is saved over it; make it readable and restart reind",
                path.display()
            )));
        }
        if notes.legacy {
            // Version legacy removals before a later pairing can supersede them.
            notes.save(&path.with_file_name("devices.revoked"))?;
        }
        let applied_revocations = notes.revision.or(notes.applied);
        let mut list: Vec<_> = entries
            .values()
            .map(|entry| StoredEntry {
                entry,
                applied_revocations,
                removed_keys: Vec::new(),
            })
            .collect();
        list.sort_by(|a, b| a.entry.key.cmp(&b.entry.key));
        let body =
            if list.is_empty() && (!removed_keys.is_empty() || applied_revocations.is_some()) {
                serde_json::to_vec(&EmptyRegistry {
                    removed_keys: removed_keys.clone(),
                    applied_revocations,
                })
            } else {
                if let Some(first) = list.first_mut() {
                    first.removed_keys.clone_from(&removed_keys);
                }
                serde_json::to_vec(&list)
            }
            .map_err(|error| {
                PersistError::new(format!("serialise the device registry: {error}"))
            })?;
        write_secret_file(path, &body)
            .map_err(|error| PersistError::new(format!("write the device registry: {error}")))?;
        self.dirty.store(false, Ordering::Relaxed);
        let just_applied = notes.applied != applied_revocations;
        notes.applied = applied_revocations;
        notes.removed_keys = removed_keys;
        notes.keys.clear();
        notes.unsaved = false;
        if just_applied {
            // We just committed this revision under the registry lock. Its
            // decryption key may already be gone, and we no longer need it.
            notes.clear_acknowledged(&path.with_file_name("devices.revoked"));
        } else {
            notes.retry_cleanup(path);
        }
        Ok(())
    }

    /// Called under the entries write lock when the last grant was removed
    /// by a person. Snapshot omissions, expiries and sign-outs never call it.
    fn note_explicit_removal(&self, key: [u8; KEY_LEN]) {
        let mut notes = self.revocations.lock().unwrap_or_else(|p| p.into_inner());
        notes.removed_keys.retain(|old| *old != key);
        if notes.removed_keys.len() == PairingPolicy::RECENT_REVOCATIONS {
            notes.removed_keys.remove(0);
        }
        notes.removed_keys.push(key);
    }

    pub(super) fn restore_removals(&self, service: &rein_transport::server::SecureService) {
        let keys = self
            .revocations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .removed_keys
            .clone();
        for key in keys {
            service.revoke(key);
        }
    }

    pub(super) fn explicitly_removed(&self, key: &[u8; KEY_LEN]) -> bool {
        let entries = self.read();
        !entries.contains_key(key)
            && self
                .revocations
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .removed_keys
                .contains(key)
    }

    fn record_removals(
        &self,
        before: &HashMap<[u8; KEY_LEN], Entry>,
        after: &HashMap<[u8; KEY_LEN], Entry>,
    ) -> Result<(), PersistError> {
        self.dirty.store(true, Ordering::Relaxed);
        let removed = before.iter().filter_map(|(key, old)| {
            let prefix = match after.get(key) {
                None => "",
                Some(new) if old.direct.is_some() && new.provenance == Provenance::Direct => {
                    "connect:"
                }
                Some(new) if old.direct.is_some() && new.direct.is_none() => "direct:",
                _ => return None,
            };
            Some(format!("{prefix}{}", hex::encode(key)))
        });
        self.remember_revocations(removed)
    }

    fn remember_revocations(
        &self,
        keys: impl IntoIterator<Item = String>,
    ) -> Result<(), PersistError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut keys = keys.into_iter().peekable();
        if keys.peek().is_none() {
            return Ok(());
        }
        if let Some(error) = &self.revocation_error {
            return Err(error.clone());
        }
        let mut notes = self.revocations.lock().unwrap_or_else(|p| p.into_inner());
        notes.keys.extend(keys);
        notes.unsaved = true;
        notes.save(&path.with_file_name("devices.revoked"))
    }

    /// Direct pairings can be removed while signed out, with no future
    /// relay snapshot to retry the write. Save only the current grants.
    pub(super) fn retry_revocations(&self) {
        if !self.dirty.load(Ordering::Relaxed) {
            if let Some(path) = &self.path {
                self.revocations
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retry_cleanup(path);
            }
            return;
        }
        let entries = self.read();
        if self.dirty.load(Ordering::Relaxed)
            && let Err(error) = self.persist(&entries)
        {
            tracing::warn!(%error, "device registry retry failed");
            let mut notes = self.revocations.lock().unwrap_or_else(|p| p.into_inner());
            if notes.unsaved
                && let Some(path) = &self.path
                && let Err(error) = notes.save(&path.with_file_name("devices.revoked"))
            {
                tracing::warn!(%error, "pending device removals still only hold until restart");
            }
        }
    }

    /// Apply unacknowledged removals before admitting any device.
    fn apply_pending_revocations(&self) {
        let revoked = self
            .revocations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys
            .clone();
        if revoked.is_empty() {
            return;
        }
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The keys may be in a list that waits for another version: an empty
        // one saved now would take its place, and the note would be gone.
        if guard.is_empty()
            && self
                .path
                .as_ref()
                .is_some_and(|path| crate::atomic_file::kept_path(path).exists())
        {
            return;
        }
        guard.retain(|key, entry| {
            let key = hex::encode(key);
            if revoked.contains(&key) {
                return false;
            }
            if revoked.contains(&format!("direct:{key}")) {
                if entry.provenance == Provenance::Direct {
                    return false;
                }
                entry.direct = None;
            }
            !revoked.contains(&format!("connect:{key}"))
                || entry.provenance == Provenance::Direct
                || entry.drop_connect_grant()
        });
        self.dirty.store(true, Ordering::Relaxed);
        if let Err(error) = self.persist(&guard) {
            tracing::warn!(%error, "could not persist the applied device revocations");
        }
    }

    /// Registers a connect-paired client. Pairing again replaces its scopes.
    /// An empty scope list is read as `view` only: missing authority is never
    /// widened.
    pub fn insert_scoped(
        &self,
        device_id: impl Into<String>,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
    ) -> Result<(), PersistError> {
        self.upsert_connect(device_id.into(), key, scopes, ConnectGrant::Confirmed)
    }

    /// Registers a device rein-connect vouches for through the account
    /// (ADR-097): admitted at once, with no code comparison, and marked as
    /// held through the account rather than confirmed on the host.
    ///
    /// `expires_at` is when the account stops vouching for it unless
    /// rein-connect lists it again; `None` (an older relay) never lapses.
    pub fn insert_account(
        &self,
        device_id: impl Into<String>,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<(), PersistError> {
        let persisted = self.upsert_connect(
            device_id.into(),
            key,
            scopes,
            ConnectGrant::Account(expires_at),
        );
        self.expiry_changed.notify_one();
        persisted
    }

    /// Registers a relay-announced device that is not admitted yet.
    ///
    /// A key connect announced but nobody compared a code for has no scopes
    /// and stays off the transport allowlist. A snapshot that still lists it
    /// must never promote it: only [`Self::decide_pending`] may.
    ///
    /// A key that was admitted only because the account vouched for it, and
    /// is now announced as a pairing (its code was claimed), waits for the
    /// host again: the person compares the same code on both screens.
    pub fn provision_scoped(
        &self,
        device_id: impl Into<String>,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
    ) -> Result<(), PersistError> {
        self.upsert_connect(device_id.into(), key, scopes, ConnectGrant::Announced)
    }

    /// Registers a connect-paired client with `view` only.
    pub fn insert(
        &self,
        device_id: impl Into<String>,
        key: [u8; KEY_LEN],
    ) -> Result<(), PersistError> {
        self.insert_scoped(device_id, key, Vec::new())
    }

    /// Inserts or updates a connect-managed client without ever re-rolling a
    /// peer daemon key; `grant` says how the connect grant stands.
    fn upsert_connect(
        &self,
        device_id: String,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
        grant: ConnectGrant,
    ) -> Result<(), PersistError> {
        self.mutate(true, |entries| {
            let mut by_id = Self::client_ids(entries);
            Self::apply_connect(entries, &mut by_id, device_id, key, scopes, grant);
        })
        .1
    }

    fn client_ids(entries: &HashMap<[u8; KEY_LEN], Entry>) -> HashMap<String, [u8; KEY_LEN]> {
        entries
            .iter()
            .filter(|(_, entry)| {
                entry.role == Role::Client && entry.provenance == Provenance::Connect
            })
            .filter_map(|(key, entry)| Some((entry.device_id.clone()?, *key)))
            .collect()
    }

    fn apply_connect(
        entries: &mut HashMap<[u8; KEY_LEN], Entry>,
        by_id: &mut HashMap<String, [u8; KEY_LEN]>,
        device_id: String,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
        grant: ConnectGrant,
    ) {
        if entries
            .get(&key)
            .is_some_and(|entry| entry.role == Role::Host)
        {
            tracing::warn!(device = %device_id, "refusing to replace a peer daemon entry with a client");
            return;
        }
        // A rotation removes the old connect grant, never a LAN pairing.
        if let Some(old) = by_id.insert(device_id.clone(), key)
            && old != key
            && !entries.get_mut(&old).is_some_and(Entry::drop_connect_grant)
        {
            entries.remove(&old);
        }
        let existing = entries.remove(&key);
        if let Some(id) = existing.as_ref().and_then(|entry| entry.device_id.as_ref())
            && id != &device_id
        {
            by_id.remove(id);
        }
        let confirmed = existing.as_ref().is_some_and(|entry| {
            entry.provenance == Provenance::Connect
                && !entry.pending
                && !entry.account
                && entry.device_id.as_ref() == Some(&device_id)
        });
        let direct = existing.and_then(|entry| match entry.provenance {
            Provenance::Direct => Some(DirectGrant {
                scopes: entry.scopes,
                paired_at: entry.paired_at,
            }),
            Provenance::Connect => entry.direct,
        });
        entries.insert(
            key,
            Entry {
                key: hex::encode(key),
                device_id: Some(device_id),
                role: Role::Client,
                scopes: PairScope::normalize(scopes),
                provenance: Provenance::Connect,
                machine: None,
                pending: grant == ConnectGrant::Announced && !confirmed,
                paired_at: None,
                verified: true,
                direct,
                account: matches!(grant, ConnectGrant::Account(_)),
                expires_at: match grant {
                    ConnectGrant::Account(expiry) => expiry,
                    _ => None,
                },
            },
        );
    }

    /// Registers a direct (LAN/tailnet) pairing with explicit scopes.
    ///
    /// A key that already holds a connect grant keeps it: the direct pairing
    /// is recorded next to it ([`Entry::direct`]).
    pub fn insert_direct(
        &self,
        key: [u8; KEY_LEN],
        scopes: Vec<PairScope>,
    ) -> Result<(), PersistError> {
        let scopes = PairScope::normalize(scopes);
        let paired_at = Some(chrono::Utc::now());
        let entry = Entry {
            key: hex::encode(key),
            device_id: None,
            role: Role::Client,
            scopes: scopes.clone(),
            provenance: Provenance::Direct,
            machine: None,
            pending: false,
            paired_at,
            verified: true,
            direct: None,
            account: false,
            expires_at: None,
        };
        let ((), persisted) = self.mutate(true, |entries| match entries.get_mut(&key) {
            Some(existing)
                if existing.provenance == Provenance::Connect && existing.role == Role::Client =>
            {
                existing.direct = Some(DirectGrant { scopes, paired_at });
            }
            _ => {
                entries.insert(key, entry);
            }
        });
        persisted
    }

    /// Registers a peer daemon, identified by its Noise key, as the host for
    /// `machine`. It may use the MCP tunnel and nothing else.
    pub fn register_host(
        &self,
        machine: HostId,
        key: [u8; KEY_LEN],
        device_id: Option<String>,
    ) -> Result<(), PersistError> {
        let entry = Entry {
            key: hex::encode(key),
            device_id,
            role: Role::Host,
            scopes: Vec::new(),
            provenance: Provenance::Connect,
            machine: Some(machine.to_string()),
            pending: false,
            paired_at: None,
            verified: true,
            direct: None,
            account: false,
            expires_at: None,
        };
        let ((), persisted) = self.mutate(true, |entries| {
            entries.insert(key, entry);
        });
        persisted
    }

    /// Scopes the next direct pairing will grant. The caller arms this before
    /// the one-time secret; the transport's pairing hook consumes it.
    pub fn arm_direct(&self, scopes: Vec<PairScope>) {
        *self
            .pending_direct
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PairScope::normalize(scopes));
    }

    /// Drops the armed scopes without recording a device.
    ///
    /// Called with the secret: an armed window must not outlive the
    /// `direct-pairing.json` that opened it, or a later arm-less pairing would
    /// inherit the wrong authority.
    pub fn clear_direct(&self) {
        *self
            .pending_direct
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Records the device that just paired directly with the armed scopes.
    ///
    /// With nothing armed (an operator-provisioned `REIN_PAIRING_PSK`) the
    /// device gets `view` and `approve`: nothing says which scopes were meant
    /// for it. Wider authority needs an explicit arm.
    pub fn complete_direct(&self, key: [u8; KEY_LEN]) -> Result<(), PersistError> {
        let scopes = self
            .pending_direct
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .unwrap_or_else(|| PairScope::MINIMAL.to_vec());
        self.insert_direct(key, scopes)
    }

    /// Records a newly connect-paired device so the person can confirm the
    /// short authentication string.
    ///
    /// The string is computed here, in Rust, from the device key connect gave
    /// this daemon and this daemon's own key. A relay that substituted the
    /// daemon key shown to the device cannot make the two agree.
    pub fn note_confirmation(
        &self,
        device_id: &str,
        device_name: &str,
        device_key: &[u8; KEY_LEN],
        daemon_key: &[u8; KEY_LEN],
    ) {
        // A late relay notification must not replace a newer card.
        let entries = self.read();
        if !entries
            .get(device_key)
            .is_some_and(|entry| entry.pending && entry.device_id.as_deref() == Some(device_id))
        {
            return;
        }
        let sas = rein_transport::pairing::short_auth_string(device_key, daemon_key);
        let mut list = self
            .confirmations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        list.retain(|entry| entry.device_id != device_id);
        list.push(PairingConfirmation {
            device_id: device_id.to_owned(),
            device_name: device_name.to_owned(),
            sas,
            paired_at: chrono::Utc::now(),
            confirmation_id: Some(confirmation_id(device_id, device_key)),
        });
    }

    /// Confirmations still worth showing, newest first. Entries that were
    /// confirmed, rejected or removed since are dropped.
    ///
    /// A pending device does not expire: until the host decides, it stays
    /// blocked and listed rather than silently becoming an orphan.
    pub fn pending_confirmations(&self) -> Vec<PairingConfirmation> {
        let entries = self.read();
        let live: HashMap<_, _> = entries
            .iter()
            .filter(|(_, entry)| entry.pending)
            .filter_map(|(key, entry)| Some((entry.device_id.as_deref()?, key)))
            .collect();
        let mut list = self
            .confirmations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        list.retain(|card| {
            live.get(card.device_id.as_str()).is_some_and(|key| {
                card.confirmation_id.as_deref()
                    == Some(confirmation_id(&card.device_id, key).as_str())
            })
        });
        let mut out = list.clone();
        out.sort_by_key(|entry| std::cmp::Reverse(entry.paired_at));
        out
    }

    /// Records the host's decision on a pending relay pairing. A missing
    /// approval ID or a stale ID for either decision returns a conflict.
    ///
    /// Returns the key and the decision so the caller can admit or revoke it
    /// on the transport. `None` means the device is no longer pending, which
    /// makes the request safe to retry. The paired [`Result`] says whether the
    /// decision was written to disk:
    ///
    /// - a confirmation that cannot be persisted is rolled back, so the device
    ///   stays pending and the caller must not admit it;
    /// - a rejection that cannot be persisted stays revoked in memory and is
    ///   recorded in the revocation sidecar, so a restart still refuses it.
    pub fn decide_pending(
        &self,
        device_id: &str,
        confirm: bool,
        expected: Option<&str>,
    ) -> Result<(PairingDecision, Result<(), PersistError>), ProtoError> {
        let mut entries = self.entries.write().unwrap_or_else(|p| p.into_inner());
        let Some(key) = entries.iter().find_map(|(key, entry)| {
            (entry.pending
                && entry.role == Role::Client
                && entry.device_id.as_deref() == Some(device_id))
            .then_some(*key)
        }) else {
            return Ok((None, Ok(())));
        };
        // An older app may reject without having read the pending list.
        let current = confirmation_id(device_id, &key);
        if (confirm || expected.is_some()) && expected != Some(current.as_str()) {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                "The pairing confirmation is missing or has changed",
                "Refresh Settings → Devices and compare the digits again",
            ));
        }
        let before = entries.clone();
        let entry = entries.get_mut(&key).expect("pending under the same lock");
        if confirm {
            entry.pending = false;
            entry.verified = true;
        } else if !entry.drop_connect_grant() {
            entries.remove(&key);
        }
        let persisted = self.persist_change(&mut entries, before, confirm);
        // A confirmation whose write failed was rolled back: the device is
        // still pending, so the caller must not admit it.
        let decided = if confirm && persisted.is_err() {
            None
        } else {
            self.confirmations
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|card| card.device_id != device_id);
            Some((key, confirm))
        };
        if let Err(error) = &persisted
            && let Some((_, false)) = decided
        {
            tracing::warn!(device = %device_id, %error, "a pairing rejection could not be saved");
        }
        Ok((decided, persisted))
    }

    #[cfg(test)]
    pub(super) fn decide_current(
        &self,
        device_id: &str,
        confirm: bool,
    ) -> (PairingDecision, Result<(), PersistError>) {
        let id = self
            .key_for_device(device_id)
            .map(|key| confirmation_id(device_id, &key));
        self.decide_pending(device_id, confirm, id.as_deref())
            .unwrap()
    }

    /// What `key` is authorised as, or `None` when it has no entry, is still
    /// waiting for the host to confirm its pairing, or has not been confirmed
    /// by this run's authoritative connect or peer source.
    pub fn authorization(&self, key: &[u8; KEY_LEN]) -> Option<Authorization> {
        let now = self.now();
        self.read()
            .get(key)
            .and_then(|entry| entry.authorization(now))
    }

    /// The registry's time: the system clock unless [`Self::set_clock`] gave
    /// it another.
    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now()
    }

    /// Makes account grants expire on `clock` rather than the system clock
    /// (tests that hold time still, tools that replay). The expiry timer
    /// looks again at once.
    pub fn set_clock(&self, clock: Clock) {
        *self
            .clock
            .0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(clock);
        self.invalidate_grants();
        self.expiry_changed.notify_one();
    }

    /// Fires when the earliest account-grant expiry may have moved; see
    /// [`super::run_grant_expiry`].
    pub fn expiry_changed(&self) -> &tokio::sync::Notify {
        &self.expiry_changed
    }

    /// When the next account grant lapses (its expiry plus
    /// [`LINK_EXPIRY_SKEW`]), on [`Self::now`]'s clock. A grant that already
    /// lapsed but was not dropped yet gives a time in the past.
    pub fn next_expiry(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.read()
            .values()
            .filter(|entry| entry.provenance == Provenance::Connect && !entry.pending)
            .filter_map(|entry| entry.expires_at)
            .min()
            .map(|expires| expires + LINK_EXPIRY_SKEW)
    }

    /// Drops every account grant that lapsed (ADR-097), persisted. A key that
    /// also holds a direct pairing keeps it. Returns what the keys could do
    /// just before their grant lapsed, for [`super::settle_grants`]: their
    /// sessions end unless what is left still allows all of it.
    pub fn expire_grants(&self) -> super::GrantsBefore {
        let now = self.now();
        let lapsed: super::GrantsBefore = self
            .read()
            .iter()
            .filter(|(_, entry)| {
                entry.provenance == Provenance::Connect
                    && entry.role == Role::Client
                    && !entry.pending
                    && entry.lapsed(now)
            })
            .map(|(key, entry)| {
                // Just before it lapsed, the grant was still in effect.
                let lived = entry.expires_at.unwrap_or(now);
                (*key, entry.authorization(lived).map(|grant| grant.scopes))
            })
            .collect();
        if lapsed.is_empty() {
            return lapsed;
        }
        let ((), persisted) = self.mutate(false, |entries| {
            for (key, _) in &lapsed {
                // Checked again under the write lock: a list may have just
                // renewed it.
                if !entries.get(key).is_some_and(|entry| entry.lapsed(now)) {
                    continue;
                }
                let kept = entries.get_mut(key).is_some_and(Entry::drop_connect_grant);
                if !kept {
                    entries.remove(key);
                }
            }
        });
        if let Err(error) = persisted {
            tracing::warn!(%error, "dropping lapsed account devices could not be saved");
        }
        lapsed
    }

    /// What `keys` can do right now, to hand to
    /// [`super::settle_grants`] after a change.
    pub fn grants_before(
        &self,
        keys: impl IntoIterator<Item = [u8; KEY_LEN]>,
    ) -> super::GrantsBefore {
        keys.into_iter()
            .map(|key| (key, self.authorization(&key).map(|grant| grant.scopes)))
            .collect()
    }

    /// Every key that holds a connect grant as a client.
    pub fn connect_client_keys(&self) -> Vec<[u8; KEY_LEN]> {
        self.read()
            .iter()
            .filter(|(_, entry)| {
                entry.provenance == Provenance::Connect && entry.role == Role::Client
            })
            .map(|(key, _)| *key)
            .collect()
    }

    /// Every key connect let in: the account's devices and its other computers.
    fn connect_keys(&self) -> Vec<[u8; KEY_LEN]> {
        self.read()
            .iter()
            .filter(|(_, entry)| entry.provenance == Provenance::Connect)
            .map(|(key, _)| *key)
            .collect()
    }

    /// The session the connect grants belong to now.
    pub fn connect_owner(&self) -> Option<super::SessionIdentity> {
        self.owner().clone()
    }

    fn owner(&self) -> std::sync::MutexGuard<'_, Option<super::SessionIdentity>> {
        self.owner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keeps the owner stable through a peer retry, including while signed out.
    pub(crate) fn with_connect_owner<R>(
        &self,
        apply: impl FnOnce(Option<&super::SessionIdentity>) -> R,
    ) -> R {
        let current = self.owner();
        apply(current.as_ref())
    }

    /// Records the session the daemon starts with as the owner of the
    /// connect grants, without touching them: they load unverified, and only
    /// that session's first snapshot admits them.
    pub fn init_connect_owner(&self, owner: Option<super::SessionIdentity>) {
        *self.owner() = owner;
    }

    /// Makes `owner` the session the connect grants belong to (ADR-097).
    ///
    /// When it is a different session (another account or relay, a new
    /// enrolment, a sign-out, a session rein-connect refused), every connect
    /// grant leaves at once, persisted: the old account's devices must not
    /// reach this computer, over the relay or the LAN, while the new session
    /// has not listed its own yet (its relay may be unreachable). The
    /// account's other computers go with them: they can start agents here. Direct
    /// pairings stay. Returns what the dropped keys could do, for
    /// [`super::settle_grants`].
    pub fn set_connect_owner(&self, owner: Option<super::SessionIdentity>) -> super::GrantsBefore {
        let mut current = self.owner();
        if *current == owner {
            return Vec::new();
        }
        *current = owner;
        let keys = self.connect_keys();
        if keys.is_empty() {
            return Vec::new();
        }
        let before = self.grants_before(keys.iter().copied());
        let ((), persisted) = self.mutate(false, |entries| {
            for key in &keys {
                let kept = entries.get_mut(key).is_some_and(Entry::drop_connect_grant);
                if !kept {
                    entries.remove(key);
                }
            }
        });
        if let Err(error) = persisted {
            tracing::warn!(%error, devices = keys.len(), "dropping the previous session's devices could not be saved");
        }
        before
    }

    /// Runs `apply` (a change from a relay socket) only while `session` is
    /// still the session the connect grants belong to, and holds that for
    /// the whole change: a socket of a session this computer already left
    /// can never bring its account's devices back. `None` means it was not
    /// run.
    pub fn as_owner<R>(
        &self,
        session: &super::SessionIdentity,
        apply: impl FnOnce() -> R,
    ) -> Option<R> {
        let current = self.owner();
        (current.as_ref() == Some(session)).then(apply)
    }

    /// The connect device id owning `key`, for audit attribution.
    pub fn device_for_key(&self, key: &[u8; KEY_LEN]) -> Option<String> {
        self.read()
            .get(key)
            .filter(|entry| entry.admits(self.now()))
            .and_then(|entry| entry.device_id.clone())
    }

    /// The Noise key of a connect device id.
    pub fn key_for_device(&self, device_id: &str) -> Option<[u8; KEY_LEN]> {
        self.read()
            .iter()
            .find(|(_, entry)| entry.device_id.as_deref() == Some(device_id))
            .map(|(key, _)| *key)
    }

    /// The scopes a client key holds; `None` when unregistered or not a client.
    pub fn scopes_for_key(&self, key: &[u8; KEY_LEN]) -> Option<Vec<PairScope>> {
        self.authorization(key)
            .filter(|auth| auth.role == Role::Client)
            .map(|auth| auth.scopes)
    }

    /// Removes a connect device's grant by id, returning its key.
    ///
    /// A key that also holds a direct pairing keeps that pairing, so the
    /// caller ends the key's sessions and admits it again when
    /// [`Self::is_admitted`] still says so. A failed write keeps the removal
    /// in memory and records a fully removed key in the revocation sidecar: a
    /// restart must not bring a revoked device back.
    pub fn remove(&self, device_id: &str) -> (Option<[u8; KEY_LEN]>, Result<(), PersistError>) {
        let (removed, persisted) = self.mutate(false, |entries| {
            let key = entries
                .iter()
                .find(|(_, entry)| entry.device_id.as_deref() == Some(device_id))
                .map(|(key, _)| *key)?;
            let entry = entries.get_mut(&key)?;
            let confirmed = entry.role == Role::Client && !entry.pending;
            if !entry.drop_connect_grant() {
                entries.remove(&key);
                if confirmed {
                    self.note_explicit_removal(key);
                }
            }
            Some(key)
        });
        if let Err(error) = &persisted
            && removed.is_some()
        {
            tracing::warn!(device = %device_id, %error, "a device removal could not be saved");
        }
        (removed, persisted)
    }

    /// Drops a registration, for example when a peer daemon leaves the account.
    pub fn remove_key(&self, key: &[u8; KEY_LEN]) -> (bool, Result<(), PersistError>) {
        let (removed, persisted) = self.mutate(false, |entries| entries.remove(key).is_some());
        if let Err(error) = &persisted
            && removed
        {
            tracing::warn!(%error, "a key removal could not be saved");
        }
        (removed, persisted)
    }

    /// Makes a connect snapshot authoritative for connect-managed clients.
    ///
    /// Every device in `devices` is inserted or updated and marked verified;
    /// every connect-managed client entry that is *absent* loses its connect
    /// grant and its key is returned so the caller can terminate its sessions
    /// (admitting it again when a direct pairing keeps it admitted). Direct
    /// pairings and hosts are kept. If the single write fails, removals
    /// stay in memory and are recorded in the revocation sidecar.
    pub fn reconcile_connect(
        &self,
        devices: &[ConnectEntry],
    ) -> (Vec<[u8; KEY_LEN]>, Result<(), PersistError>) {
        let mut current = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = current.clone();
        let present: BTreeSet<_> = devices.iter().map(|device| device.key).collect();
        next.retain(|key, entry| {
            entry.provenance != Provenance::Connect
                || entry.role != Role::Client
                || present.contains(key)
                || entry.drop_connect_grant()
        });
        let mut by_id = Self::client_ids(&next);
        for device in devices {
            let grant = if device.account_trusted {
                ConnectGrant::Account(device.expires_at)
            } else {
                ConnectGrant::Announced
            };
            Self::apply_connect(
                &mut next,
                &mut by_id,
                device.device_id.clone(),
                device.key,
                device.scopes.clone(),
                grant,
            );
        }

        // Only verification is transient. Even a no-op must verify a
        // restarted daemon's clients, without verifying its peer hosts.
        let unchanged = current.len() == next.len()
            && current.iter().all(|(key, old)| {
                next.get(key).is_some_and(|new| {
                    if old.verified == new.verified {
                        return old == new;
                    }
                    let mut old = old.clone();
                    old.verified = new.verified;
                    old == *new
                })
            });
        let persisted = if unchanged && !self.dirty.load(Ordering::Relaxed) {
            Ok(())
        } else {
            self.persist(&next)
        };
        if persisted.is_err() {
            // No new grants, confirmations, scopes or extensions on failure.
            // Keep only the intersection of the two snapshots. In particular,
            // an account grant becoming a code pairing loses its old trust.
            let mut safe = current.clone();
            safe.retain(|key, old| {
                if old.provenance != Provenance::Connect || old.role != Role::Client {
                    return true;
                }
                let Some(new) = next.get(key).filter(|new| {
                    new.provenance == Provenance::Connect
                        && new.device_id == old.device_id
                        && old.account == new.account
                        && new.pending == old.pending
                }) else {
                    return old.drop_connect_grant();
                };
                old.scopes.retain(|scope| new.scopes.contains(scope));
                if let Some(expiry) = new.expires_at {
                    old.expires_at = Some(old.expires_at.map_or(expiry, |old| old.min(expiry)));
                }
                true
            });
            if let Err(error) = self.record_removals(&current, &safe) {
                tracing::warn!(%error, "could not save pending device revocations; will retry");
            }
            next = safe;
        }
        let removed = current
            .iter()
            .filter(|(key, old)| {
                old.role == Role::Client
                    && old.provenance == Provenance::Connect
                    && !next
                        .get(*key)
                        .is_some_and(|entry| entry.provenance == Provenance::Connect)
            })
            .map(|(key, _)| *key)
            .collect();
        *current = next;
        // Before the lock goes: a running screen or file watch checks its
        // grant again only when it is told to.
        self.invalidate_grants();
        drop(current);
        self.expiry_changed.notify_one();
        (removed, persisted)
    }

    /// Client devices paired directly (LAN/tailnet), most recent first.
    pub fn direct_devices(&self) -> Vec<Entry> {
        let mut devices: Vec<Entry> = self
            .read()
            .values()
            .filter(|entry| entry.has_direct_grant())
            .map(Entry::as_direct)
            .collect();
        devices.sort_by(|a, b| {
            b.paired_at
                .cmp(&a.paired_at)
                .then_with(|| a.key.cmp(&b.key))
        });
        devices
    }

    /// Removes a direct pairing. Connect grants and peer daemons are left
    /// alone: they are managed by their own source, so a key that is also
    /// signed in through rein-connect keeps that grant. Returns whether a
    /// direct pairing was removed; the caller ends the key's sessions and
    /// admits it again when [`Self::is_admitted`] still says so.
    pub fn remove_direct(&self, key: &[u8; KEY_LEN]) -> (bool, Result<(), PersistError>) {
        let (removed, persisted) = self.mutate(false, |entries| match entries.get_mut(key) {
            Some(entry) if entry.provenance == Provenance::Direct && entry.role == Role::Client => {
                self.note_explicit_removal(*key);
                entries.remove(key);
                true
            }
            Some(entry) if entry.direct.is_some() => {
                entry.direct = None;
                true
            }
            _ => false,
        });
        if let Err(error) = &persisted
            && removed
        {
            tracing::warn!(%error, "a direct device removal could not be saved");
        }
        (removed, persisted)
    }

    /// Every registered key, pending ones included.
    pub fn keys(&self) -> Vec<[u8; KEY_LEN]> {
        self.read().keys().copied().collect()
    }

    /// Keys the transport may admit: every registered entry whose pairing the
    /// host has confirmed *and* whose connect source has verified it this run.
    /// A pending relay device and an unverified connect entry are deliberately
    /// absent.
    pub fn admitted_keys(&self) -> Vec<[u8; KEY_LEN]> {
        let now = self.now();
        self.read()
            .iter()
            .filter(|(_, entry)| entry.admits(now))
            .map(|(key, _)| *key)
            .collect()
    }

    /// Whether `key` may be admitted to the transport right now.
    pub fn is_admitted(&self, key: &[u8; KEY_LEN]) -> bool {
        let now = self.now();
        self.read().get(key).is_some_and(|entry| entry.admits(now))
    }

    /// Whether `key` is registered but still waiting for the host to confirm
    /// the pairing.
    pub fn is_pending(&self, key: &[u8; KEY_LEN]) -> bool {
        self.read().get(key).is_some_and(|entry| entry.pending)
    }

    /// The role a key is registered with, ignoring whether this run has
    /// verified it. Used to keep a re-role from overwriting an entry that is
    /// merely waiting for its authoritative source.
    pub fn registered_role(&self, key: &[u8; KEY_LEN]) -> Option<Role> {
        self.read().get(key).map(|entry| entry.role)
    }

    /// Every connect-managed peer-daemon key, for reconciliation after a
    /// restart when the in-memory peer directory is empty.
    pub fn connect_host_keys(&self) -> Vec<[u8; KEY_LEN]> {
        self.read()
            .iter()
            .filter(|(_, entry)| {
                entry.role == Role::Host && entry.provenance == Provenance::Connect
            })
            .map(|(key, _)| *key)
            .collect()
    }

    /// Number of registered keys.
    pub fn len(&self) -> usize {
        self.read().len()
    }

    /// Whether nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes the next durable write fail, for the rollback tests.
    #[cfg(test)]
    pub(super) fn fail_persist_once(&self) {
        self.fail_persist
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_registry(path: &Path) -> DeviceRegistry {
        DeviceRegistry::open(path)
    }

    #[test]
    fn explicit_removals_survive_restart_even_after_the_last_pairing_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let phone = [1; KEY_LEN];
        let laptop = [2; KEY_LEN];
        let devices = open_registry(&path);
        devices.insert("phone", phone).unwrap();
        devices
            .insert_direct(laptop, vec![PairScope::View])
            .unwrap();
        devices.remove("phone").1.unwrap();

        // An older daemon still reads the surviving grant as a plain list.
        let bytes = read_secret_file(&path).unwrap().unwrap();
        let legacy: Vec<Entry> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].key_bytes(), Some(laptop));

        let devices = open_registry(&path);
        assert!(devices.explicitly_removed(&phone));
        assert!(devices.is_admitted(&laptop));
        devices.remove_direct(&laptop).1.unwrap();
        let devices = open_registry(&path);
        assert!(devices.is_empty());
        let service =
            rein_transport::server::SecureService::new(rein_transport::server::SecureOptions::new(
                rein_transport::keys::DeviceIdentity::generate().unwrap(),
            ));
        devices.restore_removals(&service);
        for key in [phone, laptop] {
            assert!(service.is_revoked(&key));
            assert!(!service.is_allowed(&key));
        }

        // An unsuccessful admission leaves the saved removal intact. Even a
        // pending new pairing clears it once saved, without admitting the key.
        devices.fail_persist_once();
        devices.insert("phone", phone).unwrap_err();
        assert!(devices.explicitly_removed(&phone));
        let before = devices.grants_before([phone]);
        devices
            .provision_scoped("phone", phone, vec![PairScope::View])
            .unwrap();
        super::super::settle_grants(&service, &devices, before);
        assert!(!service.is_revoked(&phone));
        assert!(!service.is_allowed(&phone));
        devices.remove("phone").1.unwrap();
        let devices = open_registry(&path);
        assert!(!devices.explicitly_removed(&phone));
        assert!(devices.explicitly_removed(&laptop));
        devices
            .insert_direct(laptop, vec![PairScope::View])
            .unwrap();
        let devices = open_registry(&path);
        assert!(devices.is_admitted(&laptop));
        assert!(!devices.explicitly_removed(&laptop));
    }

    #[test]
    fn older_removals_fall_back_to_unpaired_without_restoring_access() {
        let devices = DeviceRegistry::in_memory();
        for id in 0..=PairingPolicy::RECENT_REVOCATIONS {
            let key = [id as u8; KEY_LEN];
            devices.insert_direct(key, vec![PairScope::View]).unwrap();
            devices.remove_direct(&key).1.unwrap();
        }
        assert!(!devices.explicitly_removed(&[0; KEY_LEN]));
        assert!(devices.explicitly_removed(&[1; KEY_LEN]));
        assert!(devices.is_empty());
    }

    /// The devices pair again, but what is left of the old list is kept and
    /// the next pairing is saved.
    #[test]
    fn a_damaged_registry_is_set_aside_and_the_next_pairing_is_saved() {
        for damaged in crate::atomic_file::DAMAGED {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("devices.json");
            std::fs::write(&path, damaged).expect("damage");
            let devices = open_registry(&path);
            assert!(devices.keys().is_empty());
            assert_eq!(
                crate::atomic_file::set_aside_in(dir.path()),
                [damaged.to_vec()]
            );
            devices
                .insert_direct([7u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
            assert_eq!(open_registry(&path).keys(), [[7u8; KEY_LEN]]);
        }
    }

    /// Going back a version and forward again keeps the pairings, but not one
    /// that was revoked.
    #[test]
    fn a_newer_versions_list_waits_for_it_without_its_revoked_devices() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let waiting = crate::atomic_file::kept_path(&path);
        let (kept, revoked) = ([7u8; KEY_LEN], [8u8; KEY_LEN]);
        let devices = open_registry(&path);
        for key in [kept, revoked] {
            devices
                .insert_direct(key, vec![PairScope::View])
                .expect("persist");
        }
        devices
            .remember_revocations([hex::encode(revoked)])
            .unwrap();
        drop(devices);
        let list = read_secret_file(&path).expect("read").expect("a list");

        // This version is the older one for a list with a role it lacks.
        let newer = String::from_utf8(list.clone())
            .expect("text")
            .replace("\"client\"", "\"watch\"");
        write_secret_file(&path, newer.as_bytes()).expect("newer");
        for _ in 0..2 {
            assert!(open_registry(&path).keys().is_empty());
            assert!(!path.exists());
            assert_eq!(
                read_secret_file(&waiting).expect("read").as_deref(),
                Some(newer.as_bytes())
            );
        }
        assert!(crate::atomic_file::set_aside_in(dir.path()).is_empty());

        // And the newer one for a list it can read.
        write_secret_file(&waiting, &list).expect("readable");
        assert_eq!(open_registry(&path).keys(), [kept]);
        assert_eq!(open_registry(&path).keys(), [kept]);
        assert!(!waiting.exists());
    }

    /// A list that only could not be read still holds every pairing: neither a
    /// new pairing nor a pending revocation may replace it.
    #[test]
    fn a_registry_that_could_not_be_read_is_never_saved_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let (kept, revoked) = ([7u8; KEY_LEN], [8u8; KEY_LEN]);
        let devices = open_registry(&path);
        for key in [kept, revoked] {
            devices
                .insert_direct(key, vec![PairScope::View])
                .expect("persist");
        }
        devices
            .remember_revocations([hex::encode(revoked)])
            .unwrap();
        drop(devices);
        let list = std::fs::read(&path).expect("list");

        // A folder in the key's place fails the read as a bad disk would.
        let key = dir.path().join("devices.json.key");
        let hidden = dir.path().join("hidden");
        std::fs::rename(&key, &hidden).expect("hide the key");
        std::fs::create_dir(&key).expect("folder");
        let devices = open_registry(&path);
        assert!(devices.keys().is_empty());
        // It would work again, but what this run knows is not the whole list.
        std::fs::remove_dir(&key).expect("remove");
        std::fs::rename(&hidden, &key).expect("restore the key");
        devices
            .insert_direct([9u8; KEY_LEN], vec![PairScope::View])
            .expect_err("nothing is saved over the list");
        assert!(!devices.is_admitted(&[9u8; KEY_LEN]));
        assert_eq!(std::fs::read(&path).expect("list"), list);
        assert!(crate::atomic_file::set_aside_in(dir.path()).is_empty());

        assert_eq!(open_registry(&path).keys(), [kept]);
    }

    #[test]
    fn a_pending_pairing_survives_a_restart_without_admitting_the_key() {
        // A relay-announced key must stay blocked across restarts until the
        // host decides; neither reloading nor an old registry defaults it open.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        {
            let devices = open_registry(&path);
            devices
                .provision_scoped("d1", [7u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
        }
        let devices = open_registry(&path);
        assert!(devices.is_pending(&[7u8; KEY_LEN]));
        assert!(devices.authorization(&[7u8; KEY_LEN]).is_none());
        assert!(!devices.admitted_keys().contains(&[7u8; KEY_LEN]));
        let (key, persisted) = devices.decide_current("d1", true);
        persisted.expect("persist");
        let (key, confirm) = key.expect("pending");
        assert_eq!(key, [7u8; KEY_LEN]);
        assert!(confirm);
        assert!(devices.is_admitted(&[7u8; KEY_LEN]));
        assert_eq!(
            devices.scopes_for_key(&[7u8; KEY_LEN]),
            Some(vec![PairScope::View])
        );
    }

    /// A sign-out ends what the account's other computers may do here, not only
    /// its devices: a peer computer can start agents. Direct pairings stay.
    #[test]
    fn a_sign_out_drops_the_accounts_other_computers_too() {
        let devices = DeviceRegistry::in_memory();
        devices.init_connect_owner(Some(super::super::SessionIdentity {
            connect_url: "https://connect.example".into(),
            user_id: "user".into(),
            device_id: "device".into(),
            machine_id: "machine".into(),
            sign_in_id: "sign-in".into(),
        }));
        devices
            .register_host(HostId::new("host_b"), [2u8; KEY_LEN], None)
            .expect("persist");
        devices
            .insert_direct([3u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        assert!(devices.authorization(&[2u8; KEY_LEN]).is_some());
        let phone = [4; KEY_LEN];
        devices
            .insert_account("phone", phone, vec![PairScope::View], None)
            .unwrap();
        let service =
            rein_transport::server::SecureService::new(rein_transport::server::SecureOptions::new(
                rein_transport::keys::DeviceIdentity::generate().unwrap(),
            ));
        service.allow(phone);
        let before = devices.set_connect_owner(None);
        assert_eq!(before.len(), 2);
        super::super::settle_grants(&service, &devices, before);
        assert!(!service.is_allowed(&phone));
        assert!(!service.is_revoked(&phone));
        assert!(devices.authorization(&[2u8; KEY_LEN]).is_none());
        assert!(devices.authorization(&[3u8; KEY_LEN]).is_some());
    }

    #[test]
    fn a_restart_does_not_admit_unverified_connect_clients_or_hosts() {
        // H2: connect is the authority for its entries. A device revoked while
        // the daemon was offline from connect must not be admitted by a restart
        // before the first snapshot or peer report reconciles it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        {
            let devices = open_registry(&path);
            devices
                .insert_scoped("phone", [1u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
            devices
                .register_host(HostId::new("host_b"), [2u8; KEY_LEN], None)
                .expect("persist");
            devices
                .insert_direct([3u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
            assert!(devices.is_admitted(&[1u8; KEY_LEN]));
            assert!(devices.is_admitted(&[2u8; KEY_LEN]));
        }
        let devices = open_registry(&path);
        assert!(!devices.is_admitted(&[1u8; KEY_LEN]), "connect client");
        assert!(devices.authorization(&[1u8; KEY_LEN]).is_none());
        assert!(devices.scopes_for_key(&[1u8; KEY_LEN]).is_none());
        assert!(!devices.is_admitted(&[2u8; KEY_LEN]), "peer host");
        assert!(devices.authorization(&[2u8; KEY_LEN]).is_none());
        assert!(
            devices.is_admitted(&[3u8; KEY_LEN]),
            "a direct pairing does not depend on connect"
        );
        assert_eq!(
            devices.admitted_keys(),
            vec![[3u8; KEY_LEN]],
            "only the direct pairing may reach the transport"
        );
    }

    #[test]
    fn a_restart_snapshot_omitting_a_client_revokes_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        {
            let devices = open_registry(&path);
            devices
                .insert_scoped("gone", [1u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
        }
        let devices = open_registry(&path);
        let (removed, persisted) = devices.reconcile_connect(&[]);
        persisted.expect("persist");
        assert_eq!(removed, vec![[1u8; KEY_LEN]]);
        assert!(devices.authorization(&[1u8; KEY_LEN]).is_none());
        assert!(!devices.is_admitted(&[1u8; KEY_LEN]));
    }

    fn snapshot_entry(n: u8) -> ConnectEntry {
        ConnectEntry {
            device_id: format!("device-{n}"),
            key: [n; KEY_LEN],
            scopes: PairScope::DEFAULT.to_vec(),
            account_trusted: n & 1 == 0,
            expires_at: None,
        }
    }

    /// A running screen or file watch keeps its answer until the registry says
    /// that a grant may have changed.
    #[test]
    fn a_snapshot_that_drops_a_device_tells_the_running_streams() {
        let dir = tempfile::tempdir().unwrap();
        let registry = open_registry(&dir.path().join("devices.json"));
        registry.reconcile_connect(&[snapshot_entry(1)]).1.unwrap();
        let mut changes = registry.grant_changes();
        assert!(!changes.has_changed().unwrap());
        registry.reconcile_connect(&[]).1.unwrap();
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        assert!(!registry.is_admitted(&[1; KEY_LEN]));
    }

    #[test]
    fn snapshot_writes_once_only_when_durable_state_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = open_registry(&path);
        let mut snapshot: Vec<_> = (1..=100).map(snapshot_entry).collect();
        registry.reconcile_connect(&[]).1.unwrap();
        assert_eq!(registry.writes.load(Ordering::Relaxed), 0);
        registry.reconcile_connect(&snapshot).1.unwrap();
        snapshot.reverse();
        snapshot[0].scopes.reverse();
        snapshot[0].scopes.push(PairScope::View);
        registry.reconcile_connect(&snapshot).1.unwrap();
        assert_eq!(registry.writes.load(Ordering::Relaxed), 1);
        let registry = open_registry(&path);
        assert!(!registry.is_admitted(&[2; KEY_LEN]));
        registry.reconcile_connect(&snapshot).1.unwrap();
        assert!(registry.is_admitted(&[2; KEY_LEN]));
        assert!(!registry.is_admitted(&[1; KEY_LEN]));
        assert_eq!(registry.writes.load(Ordering::Relaxed), 0);
        snapshot[0].scopes.clear();
        snapshot.pop();
        snapshot.push(snapshot_entry(102));
        registry.reconcile_connect(&snapshot).1.unwrap();
        assert_eq!(registry.writes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn failed_snapshot_denies_additions_and_rotation_and_preserves_only_direct_access() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = open_registry(&path);
        registry
            .insert_direct([4; KEY_LEN], vec![PairScope::View])
            .unwrap();
        registry
            .reconcile_connect(&[
                snapshot_entry(2),
                snapshot_entry(4),
                snapshot_entry(6),
                snapshot_entry(8),
            ])
            .1
            .unwrap();
        let mut rotated = snapshot_entry(2);
        rotated.key = [3; KEY_LEN];
        rotated.account_trusted = false;
        let mut claimed = snapshot_entry(6);
        claimed.account_trusted = false;
        let mut narrowed = snapshot_entry(8);
        narrowed.scopes.clear();
        let snapshot = [rotated, claimed, narrowed, snapshot_entry(10)];
        registry.fail_persist_once();
        registry.reconcile_connect(&snapshot).1.unwrap_err();
        for n in [2, 3, 6, 10] {
            assert!(!registry.is_admitted(&[n; KEY_LEN]));
        }
        for n in [4, 8] {
            assert_eq!(
                registry.scopes_for_key(&[n; KEY_LEN]),
                Some(vec![PairScope::View])
            );
        }
        assert!(path.with_file_name("devices.revoked").exists());
        let reopened = open_registry(&path);
        for n in [2, 3, 6, 10] {
            assert!(!reopened.keys().contains(&[n; KEY_LEN]));
        }
        assert_eq!(
            reopened.scopes_for_key(&[4; KEY_LEN]),
            Some(vec![PairScope::View])
        );
        reopened.reconcile_connect(&snapshot).1.unwrap();
        assert!(reopened.is_admitted(&[10; KEY_LEN]));
        for n in [3, 6] {
            assert!(reopened.is_pending(&[n; KEY_LEN]));
            assert!(!reopened.is_admitted(&[n; KEY_LEN]));
        }
    }

    #[test]
    fn a_failed_direct_revoke_on_a_dual_grant_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = open_registry(&path);
        let key = [2; KEY_LEN];
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        registry.reconcile_connect(&[snapshot_entry(2)]).1.unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&key).1.unwrap_err();
        let registry = open_registry(&path);
        assert!(!registry.is_admitted(&key));
        assert!(registry.direct_devices().is_empty());
        registry.reconcile_connect(&[snapshot_entry(2)]).1.unwrap();
        assert!(registry.is_admitted(&key));
    }

    #[test]
    fn pending_removal_and_failed_cleanup_are_visible_locally_until_retried() {
        use super::super::SessionOrigin;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = path.with_file_name("devices.revoked");
        let registry = open_registry(&path);
        let key = [7; KEY_LEN];
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&key).1.unwrap_err();
        let warning = || registry.pairing_warning(&SessionOrigin::local());
        let pending = warning().unwrap();
        assert!(pending.contains("waiting to be saved"));
        assert!(pending.contains(sidecar.to_str().unwrap()));
        assert!(
            registry
                .pairing_warning(&SessionOrigin::secure(key))
                .is_none()
        );

        // The registry write succeeds but removing the sidecar fails.
        std::fs::remove_file(&sidecar).unwrap();
        std::fs::create_dir(&sidecar).unwrap();
        registry.retry_revocations();
        assert!(warning().unwrap().contains("could not be cleared"));
        std::fs::remove_dir(&sidecar).unwrap();
        let writes = registry.writes.load(Ordering::Relaxed);
        let replacement = format!("revision:{}\n{}", Uuid::now_v7(), hex::encode(key));
        write_secret_file(&sidecar, replacement.as_bytes()).unwrap();
        registry.retry_revocations();
        assert!(
            sidecar.exists(),
            "a different revision must survive a retry"
        );
        std::fs::remove_file(&sidecar).unwrap();
        registry.retry_revocations();
        assert_eq!(registry.writes.load(Ordering::Relaxed), writes);
        assert!(warning().is_none());
        assert!(!open_registry(&path).is_admitted(&key));
    }

    #[tokio::test(start_paused = true)]
    async fn a_direct_removal_that_fails_both_writes_warns_and_retries_while_signed_out() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = path.with_file_name("devices.revoked");
        let registry = Arc::new(open_registry(&path));
        let key = [7; KEY_LEN];
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        registry.fail_persist_once();
        std::fs::create_dir(&sidecar).unwrap();
        let (removed, error) = registry.remove_direct(&key);
        let message = error.unwrap_err().to_string();
        assert!(removed && !registry.is_admitted(&key));
        assert!(message.contains("only until rein restarts") && message.contains("retry"));
        assert!(
            registry
                .pairing_warning(&super::super::SessionOrigin::local())
                .unwrap()
                .contains("only in memory")
        );
        std::fs::remove_dir(&sidecar).unwrap();
        let options = rein_transport::server::SecureOptions::new(
            rein_transport::keys::DeviceIdentity::generate().unwrap(),
        );
        let task = tokio::spawn(super::super::run_grant_expiry(
            Arc::new(rein_transport::server::SecureService::new(options)),
            registry.clone(),
        ));
        tokio::time::timeout(super::super::EXPIRY_TICK * 2, async {
            while registry.dirty.load(Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
        .await
        .expect("retry before the second tick");
        assert!(!open_registry(&path).is_admitted(&key));
        task.abort();
    }

    #[test]
    fn replacing_connect_peers_holds_the_owner_through_publication() {
        let devices = DeviceRegistry::in_memory();
        let owner = super::super::SessionIdentity {
            connect_url: "https://c.example".into(),
            user_id: "account".into(),
            device_id: "device".into(),
            machine_id: "computer".into(),
            sign_in_id: "session".into(),
        };
        devices.init_connect_owner(Some(owner.clone()));
        let directory = crate::mcp_peers::PeerDirectory::new();
        assert!(directory.replace_connect(&devices, &owner, || {
            assert!(matches!(
                devices.owner.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            Vec::new()
        }));
        assert!(devices.owner.try_lock().is_ok());
    }

    #[test]
    fn a_stale_revocation_cannot_undo_a_saved_repairing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = path.with_file_name("devices.revoked");
        let key = [7; KEY_LEN];
        let other = [8; KEY_LEN];
        let registry = open_registry(&path);
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&key).1.unwrap_err();
        let stale = std::fs::read(&sidecar).unwrap();
        registry.insert_direct(key, vec![PairScope::Files]).unwrap();
        // The same revision can reappear from a backup even after another
        // normal save and restart. It must not undo the new pairing.
        open_registry(&path)
            .insert_direct(other, vec![PairScope::View])
            .unwrap();
        std::fs::write(&sidecar, stale).unwrap();
        let registry = open_registry(&path);
        assert!(
            registry
                .scopes_for_key(&key)
                .unwrap()
                .contains(&PairScope::Files)
        );
        registry
            .insert_direct(other, vec![PairScope::View])
            .unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&key).1.unwrap_err();
        // A fresh removal of the same key supersedes the acknowledgement.
        let registry = open_registry(&path);
        assert!(registry.is_admitted(&other));
        assert!(!registry.is_admitted(&key));
    }

    #[test]
    fn saving_the_removal_clears_the_sidecar_even_if_its_key_was_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = open_registry(&path);
        let removed = [1; KEY_LEN];
        let kept = [2; KEY_LEN];
        for key in [removed, kept] {
            registry.insert_direct(key, vec![PairScope::View]).unwrap();
        }
        registry.fail_persist_once();
        registry.remove_direct(&removed).1.unwrap_err();
        std::fs::remove_file(dir.path().join("devices.revoked.key")).unwrap();
        registry.retry_revocations();
        assert!(!dir.path().join("devices.revoked").exists());
        let registry = open_registry(&path);
        assert!(registry.is_admitted(&kept));
        assert!(!registry.is_admitted(&removed));
    }

    #[test]
    fn a_missing_sidecar_key_reports_the_repair_locally_until_restored() {
        use super::super::SessionOrigin;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = dir.path().join("devices.revoked");
        let key_file = dir.path().join("devices.revoked.key");
        let key = [8; KEY_LEN];
        let registry = open_registry(&path);
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&key).1.unwrap_err();
        let backup = std::fs::read(&key_file).unwrap();
        std::fs::remove_file(&key_file).unwrap();

        for _ in 0..2 {
            let registry = open_registry(&path);
            assert!(!registry.is_admitted(&key));
            let warning = registry.pairing_warning(&SessionOrigin::local()).unwrap();
            assert!(warning.contains(sidecar.to_str().unwrap()));
            assert!(warning.contains("devices.revoked.key"));
            assert!(warning.contains("after the last device removal"));
            assert!(warning.contains("devices.json, devices.revoked"));
            assert!(warning.contains("pair again"));
            assert!(warning.contains("restart reind"));
            assert!(
                registry
                    .pairing_warning(&SessionOrigin::secure(key))
                    .is_none()
            );
            let error = registry
                .insert_direct(key, vec![PairScope::View])
                .unwrap_err();
            assert_eq!(error.to_string(), warning);
            assert!(!registry.is_admitted(&key));
        }
        std::fs::write(&key_file, backup).unwrap();
        let registry = open_registry(&path);
        assert!(registry.pairing_warning(&SessionOrigin::local()).is_none());
        assert!(!registry.is_admitted(&key));
        registry
            .insert_direct([9; KEY_LEN], vec![PairScope::View])
            .unwrap();
    }

    #[test]
    fn an_older_restored_sidecar_blocks_access_and_names_uncertain_direct_pairings() {
        use super::super::SessionOrigin;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = dir.path().join("devices.revoked");
        let registry = open_registry(&path);
        let kept = [0xab; KEY_LEN];
        let removed = [0xcd; KEY_LEN];
        for key in [kept, removed] {
            registry.insert_direct(key, vec![PairScope::View]).unwrap();
        }
        registry.fail_persist_once();
        registry.remove_direct(&removed).1.unwrap_err();
        registry.retry_revocations();
        assert!(!sidecar.exists());
        let registry = open_registry(&path);
        assert!(registry.is_admitted(&kept));
        // An ordinary save must preserve the last applied revision. Now
        // only the sidecar knows about a later removal of the other device.
        registry
            .insert_direct(kept, vec![PairScope::Files])
            .unwrap();
        registry.fail_persist_once();
        registry.remove_direct(&kept).1.unwrap_err();

        // A readable but older replacement cannot be assumed complete.
        let old = b"revision:00000000-0001-7000-8000-000000000001";
        write_secret_file(&sidecar, old).unwrap();
        let registry = open_registry(&path);
        let warning = registry.pairing_warning(&SessionOrigin::local()).unwrap();
        assert!(warning.contains("older"));
        assert!(warning.contains("ABABABAB"));
        assert!(!warning.contains("CDCDCDCD"));
        assert!(
            registry
                .pairing_warning(&SessionOrigin::secure(kept))
                .is_none()
        );
        assert!(!registry.is_admitted(&kept));
        assert!(!registry.is_admitted(&removed));
        registry
            .insert_direct(kept, vec![PairScope::View])
            .unwrap_err();
        assert_eq!(read_secret_file(&sidecar).unwrap().unwrap().as_slice(), old);
    }

    #[test]
    fn a_clock_rollback_cannot_make_a_new_removal_look_stale() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = dir.path().join("devices.revoked");
        let registry = open_registry(&path);
        for n in 1..=3 {
            registry
                .insert_direct([n; KEY_LEN], vec![PairScope::View])
                .unwrap();
        }
        // The original clock was far ahead. The next two removals must
        // advance past the stored time and then past each other.
        let future = Uuid::parse_str("f0000000-0000-7000-8000-000000000001").unwrap();
        let body = format!("revision:{future}\n{}", hex::encode([1; KEY_LEN]));
        write_secret_file(&sidecar, body.as_bytes()).unwrap();
        let registry = open_registry(&path);
        assert!(!sidecar.exists());
        let mut previous = future;
        for n in 2..=3 {
            registry.fail_persist_once();
            registry.remove_direct(&[n; KEY_LEN]).1.unwrap_err();
            let current = Revocations::load(&sidecar).unwrap().revision.unwrap();
            assert!(Revocations::revision_time(current) > Revocations::revision_time(previous));
            previous = current;
        }
        let registry = open_registry(&path);
        assert!(registry.is_empty());
        assert!(registry.revocation_error.is_none());
        assert!(!sidecar.exists());
    }

    #[test]
    fn the_last_applied_revision_survives_an_empty_registry_and_a_later_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = path.with_file_name("devices.revoked");
        // A pre-revision empty registry has no marker. Legacy sidecars
        // must still be applied, even if they have no revision either.
        write_secret_file(&path, br#"{"removed_keys":[]}"#).unwrap();
        let key = [7; KEY_LEN];
        let registry = open_registry(&path);
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        write_secret_file(&sidecar, hex::encode(key).as_bytes()).unwrap();
        assert!(open_registry(&path).is_empty());
        assert!(!sidecar.exists());
        let empty = read_secret_file(&path).unwrap().unwrap();
        let empty: EmptyRegistry = serde_json::from_slice(&empty).unwrap();
        assert!(empty.removed_keys.is_empty());
        let applied = empty.applied_revocations.expect("acknowledged while empty");

        open_registry(&path)
            .insert_direct(key, vec![PairScope::Files])
            .unwrap();
        let bytes = read_secret_file(&path).unwrap().unwrap();
        // A downgrade can still read every live pairing as an ordinary array.
        let legacy: Vec<Entry> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(legacy[0].key_bytes(), Some(key));
        let list: Vec<StoredEntry<Entry>> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list[0].applied_revocations, Some(applied));
        // A legacy rewrite loses the marker. Removals must take precedence.
        write_secret_file(&path, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        write_secret_file(&sidecar, hex::encode(key).as_bytes()).unwrap();
        assert!(!open_registry(&path).is_admitted(&key));
    }

    #[test]
    fn legacy_or_unreadable_revocations_never_admit_a_removed_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let sidecar = path.with_file_name("devices.revoked");
        let key = [8; KEY_LEN];
        let registry = open_registry(&path);
        registry.insert_direct(key, vec![PairScope::View]).unwrap();
        write_secret_file(&sidecar, b"revision:broken").unwrap();
        let registry = open_registry(&path);
        assert!(!registry.is_admitted(&key));
        registry
            .insert_direct(key, vec![PairScope::View])
            .unwrap_err();
        write_secret_file(&sidecar, hex::encode(key).as_bytes()).unwrap();
        assert!(!open_registry(&path).is_admitted(&key));
    }

    #[test]
    fn failed_revocation_is_retried_even_when_the_next_snapshot_matches_memory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let registry = open_registry(&path);
        registry.reconcile_connect(&[snapshot_entry(2)]).1.unwrap();
        registry.fail_persist_once();
        registry.reconcile_connect(&[]).1.unwrap_err();
        assert!(!registry.is_admitted(&[2; KEY_LEN]));
        registry.reconcile_connect(&[]).1.unwrap();
        assert_eq!(registry.writes.load(Ordering::Relaxed), 3);
        assert!(!path.with_file_name("devices.revoked").exists());
        assert!(open_registry(&path).is_empty());
        registry.reconcile_connect(&[snapshot_entry(2)]).1.unwrap();
        assert_eq!(open_registry(&path).len(), 1);
    }

    #[test]
    fn account_devices_are_admitted_in_bulk_persisted_and_rechecked_after_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let account = |count: u8| -> Vec<ConnectEntry> {
            (1..=count)
                .map(|n| ConnectEntry {
                    device_id: format!("device-{n}"),
                    key: [n; KEY_LEN],
                    scopes: PairScope::DEFAULT.to_vec(),
                    account_trusted: true,
                    expires_at: None,
                })
                .collect()
        };
        {
            let devices = open_registry(&path);
            let (removed, persisted) = devices.reconcile_connect(&account(20));
            persisted.expect("persist");
            assert!(removed.is_empty());
            for n in 1..=20u8 {
                assert!(devices.is_admitted(&[n; KEY_LEN]), "device {n}");
            }
        }
        // After a restart the keys are known but not trusted until rein-connect
        // confirms them again, so a sign-out missed while offline is honoured.
        let devices = open_registry(&path);
        assert_eq!(devices.len(), 20);
        assert!(!devices.is_admitted(&[1u8; KEY_LEN]));
        let (removed, persisted) = devices.reconcile_connect(&account(15));
        persisted.expect("persist");
        assert_eq!(removed.len(), 5);
        assert!(devices.is_admitted(&[15u8; KEY_LEN]));
        assert!(!devices.is_admitted(&[16u8; KEY_LEN]));
        assert_eq!(open_registry(&path).len(), 15);
    }

    #[test]
    fn an_account_sign_in_and_sign_out_leave_a_direct_pairing_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let key = [9u8; KEY_LEN];
        let account = ConnectEntry {
            device_id: "phone".into(),
            key,
            scopes: PairScope::DEFAULT.to_vec(),
            account_trusted: true,
            expires_at: None,
        };
        let devices = open_registry(&path);
        // Paired over the LAN for viewing only.
        devices
            .insert_direct(key, vec![PairScope::View])
            .expect("persist");
        let paired_at = devices.direct_devices()[0].paired_at;

        // The same phone signs in to the account: both grants hold.
        let (removed, persisted) = devices.reconcile_connect(std::slice::from_ref(&account));
        persisted.expect("persist");
        assert!(removed.is_empty());
        assert_eq!(
            devices.scopes_for_key(&key),
            Some(PairScope::normalize(PairScope::DEFAULT.to_vec())),
            "the key holds the union of its grants"
        );
        let direct = devices.direct_devices();
        assert_eq!(direct.len(), 1, "the direct pairing is still listed");
        assert_eq!(direct[0].scopes, vec![PairScope::View]);
        assert_eq!(direct[0].paired_at, paired_at);

        // Both survive a restart; the connect grant waits for its snapshot.
        drop(devices);
        let devices = open_registry(&path);
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
        let (_, persisted) = devices.reconcile_connect(std::slice::from_ref(&account));
        persisted.expect("persist");
        assert_eq!(
            devices.scopes_for_key(&key),
            Some(PairScope::normalize(PairScope::DEFAULT.to_vec()))
        );

        // Signing out drops the account link from the snapshot: the direct
        // pairing is exactly as it was.
        let (removed, persisted) = devices.reconcile_connect(&[]);
        persisted.expect("persist");
        assert_eq!(removed, vec![key], "the caller ends the key's sessions");
        assert!(devices.is_admitted(&key));
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
        let auth = devices.authorization(&key).expect("still paired");
        assert_eq!(auth.provenance, Provenance::Direct);
        assert_eq!(auth.device_id, None);
        let direct = devices.direct_devices();
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].scopes, vec![PairScope::View]);
        assert_eq!(direct[0].paired_at, paired_at);
        drop(devices);
        let devices = open_registry(&path);
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));

        // A relay revocation by device id behaves the same way.
        devices
            .insert_scoped("phone", key, PairScope::DEFAULT.to_vec())
            .expect("persist");
        let (revoked, persisted) = devices.remove("phone");
        persisted.expect("persist");
        assert_eq!(revoked, Some(key));
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
    }

    #[test]
    fn removing_a_direct_pairing_leaves_the_account_grant() {
        let key = [10u8; KEY_LEN];
        let devices = DeviceRegistry::in_memory();
        let account = vec![PairScope::View, PairScope::Approve];
        devices
            .insert_scoped("phone", key, account.clone())
            .expect("persist");
        // Paired over the LAN afterwards, with admin for this computer.
        devices
            .insert_direct(key, vec![PairScope::View, PairScope::Admin])
            .expect("persist");
        assert_eq!(
            devices.scopes_for_key(&key),
            Some(vec![PairScope::View, PairScope::Approve, PairScope::Admin])
        );
        assert_eq!(devices.direct_devices().len(), 1);

        let (removed, persisted) = devices.remove_direct(&key);
        persisted.expect("persist");
        assert!(removed);
        assert!(devices.direct_devices().is_empty());
        assert_eq!(
            devices.scopes_for_key(&key),
            Some(account),
            "the account grant is untouched"
        );
        assert_eq!(devices.key_for_device("phone"), Some(key));
    }

    #[test]
    fn an_unconfirmed_relay_pairing_never_widens_a_direct_key() {
        let key = [11u8; KEY_LEN];
        let devices = DeviceRegistry::in_memory();
        devices
            .insert_direct(key, vec![PairScope::View])
            .expect("persist");
        devices
            .provision_scoped("phone", key, PairScope::ALL.to_vec())
            .expect("persist");
        assert!(devices.is_pending(&key));
        assert!(
            devices.is_admitted(&key),
            "the direct pairing still admits it"
        );
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
        assert_eq!(devices.pending_confirmations().len(), 0);

        // Rejecting the relay pairing keeps the direct one.
        let (decided, persisted) = devices.decide_current("phone", false);
        persisted.expect("persist");
        assert_eq!(decided, Some((key, false)));
        assert!(devices.is_admitted(&key));
        assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
        assert_eq!(devices.direct_devices().len(), 1);
    }

    #[test]
    fn a_restart_snapshot_including_a_client_admits_it_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        {
            let devices = open_registry(&path);
            devices
                .insert_scoped("kept", [1u8; KEY_LEN], vec![PairScope::View])
                .expect("persist");
        }
        let devices = open_registry(&path);
        assert!(!devices.is_admitted(&[1u8; KEY_LEN]));
        let (removed, persisted) = devices.reconcile_connect(&[ConnectEntry {
            device_id: "kept".into(),
            key: [1u8; KEY_LEN],
            scopes: vec![PairScope::View, PairScope::Approve],
            account_trusted: false,
            expires_at: None,
        }]);
        persisted.expect("persist");
        assert!(removed.is_empty());
        assert!(devices.is_admitted(&[1u8; KEY_LEN]));
        assert_eq!(
            devices.scopes_for_key(&[1u8; KEY_LEN]),
            Some(vec![PairScope::View, PairScope::Approve])
        );
    }

    #[test]
    fn an_unpersistable_confirmation_rolls_back_and_reports() {
        // H4: a confirm the file cannot record must leave the device pending
        // and tell the caller, not report success and admit it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let devices = open_registry(&path);
        devices
            .provision_scoped("d1", [7u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices.fail_persist_once();
        let (decided, persisted) = devices.decide_current("d1", true);
        assert!(
            decided.is_none(),
            "a rolled-back confirmation admits nothing"
        );
        assert!(persisted.is_err());
        assert!(devices.is_pending(&[7u8; KEY_LEN]));
        assert!(devices.authorization(&[7u8; KEY_LEN]).is_none());
        // The in-memory card is still there for a retry, which persists.
        assert_eq!(devices.pending_confirmations().len(), 0);
        let (decided, persisted) = devices.decide_current("d1", true);
        persisted.expect("persist");
        assert!(decided.is_some());
        assert!(devices.is_admitted(&[7u8; KEY_LEN]));
    }

    #[test]
    fn an_unpersistable_rejection_stays_revoked_and_survives_a_restart() {
        // H4: a revoke is safer in memory than on disk, so it stays revoked
        // and the sidecar keeps a restart from re-admitting it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let devices = open_registry(&path);
        devices
            .insert_direct([7u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices.fail_persist_once();
        let (removed, persisted) = devices.remove_key(&[7u8; KEY_LEN]);
        assert!(removed);
        assert!(persisted.is_err());
        assert!(!devices.is_admitted(&[7u8; KEY_LEN]));
        assert!(
            path.with_file_name("devices.revoked").exists(),
            "the revocation sidecar is the retry that survives a crash"
        );
        drop(devices);
        let reopened = open_registry(&path);
        assert!(reopened.authorization(&[7u8; KEY_LEN]).is_none());
        assert!(reopened.keys().is_empty());
        assert!(
            !path.with_file_name("devices.revoked").exists(),
            "a successful rewrite clears the sidecar"
        );
    }

    #[test]
    fn an_unpersistable_pairing_rejection_is_recorded_in_the_sidecar() {
        // The exact path `ConfirmPairing { confirm: false }` takes.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        let devices = open_registry(&path);
        devices
            .provision_scoped("d1", [7u8; KEY_LEN], vec![PairScope::View])
            .expect("persist");
        devices.fail_persist_once();
        let (decided, persisted) = devices.decide_current("d1", false);
        assert_eq!(decided, Some(([7u8; KEY_LEN], false)));
        assert!(persisted.is_err());
        assert!(!devices.is_pending(&[7u8; KEY_LEN]));
        assert!(!devices.authorization(&[7u8; KEY_LEN]).is_some());
        drop(devices);
        let reopened = open_registry(&path);
        assert!(reopened.keys().is_empty());
    }
}
