//! MCP servers synced between the account's machines (ADR-136).
//!
//! The daemon's registry stays what each machine runs. Sync copies changes
//! through rein-connect, behind the account's "Sync skills and MCP servers"
//! switch, with the rules skills sync settled on (ADR-135):
//!
//! - rein-connect decides the switch. Every sync reads it once, after all of
//!   its preparing, and runs at the revision it read as on: the push carries
//!   it and is refused once it moved, every pull answer names the revision it
//!   was served under and is applied only when it is the same one.
//! - A sync belongs to one Connect session from start to finish; another one
//!   (a sign-out, another account, another sign-in) starts all sync state
//!   over ([`crate::sync_store::SyncStore::follow`]).
//! - Notices from rein-connect only make it faster.
//!
//! What is new for MCP is the secret values. They are sealed by a machine
//! that holds them to each of the account's machines the person confirmed
//! ([`crate::seal`]), so rein-connect forwards ciphertext it cannot open, and
//! a machine runs another machine's definition only once it opened a packet
//! for exactly that definition's revision, version and edit. The rules:
//!
//! 1. A packet is bound in its seal to the account, the server, the
//!    definition revision, version and edit, its sender and its recipient.
//! 2. A machine never applies a revision older than, or equal to, the one it
//!    holds: an old definition or packet cannot roll a server back.
//! 3. Only a machine that holds a server's current revision, unchanged,
//!    seals it for another machine (a new one, or one that missed it).
//! 4. Trust is local: a machine seals to, and opens packets and removals
//!    from, only machines the person confirmed on it, for the key whose
//!    fingerprint the person compared (`derive_trust`); never because
//!    rein-connect lists a key, and never because another machine said so.
//!    A machine's "I confirmed you" only makes its recipient ask the person,
//!    so values flow between two machines once each confirmed the other.
//!    Values reach a machine that the writer does not trust through a
//!    machine both trust, which seals again what it holds (rule 3).
//! 5. A removal deletes nothing until a machine it hears from sealed it.
//! 6. Values go only to the secret store, never to `mcp.db`, a log or the
//!    UI. A synced server whose packet has not arrived shows as waiting and
//!    does not run.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rein_protocol::library_sync::{LibrarySwitch, LibrarySyncView};
use rein_protocol::mcp_sync::MAX_EDIT_QUERIES;
use rein_protocol::{
    McpEditDecision, McpEditQuery, McpPacketNeed, McpSealedConfirmation, McpSealedPacket,
    McpServerStatusKind, McpServerSync, McpServerView, McpServerWait, McpSyncAsk, McpSyncConflict,
    McpSyncConflictKind, McpSyncDefinition, McpSyncEntry, McpSyncHold, McpSyncMachine, McpSyncPull,
    McpSyncPullResponse, McpSyncPush, McpSyncPushResponse, McpSyncRefusal, McpSyncResolution,
    McpSyncState, McpSyncStatus, McpTransportView,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::hub::{HubError, HubEvent, McpHub, SyncHook, secret_kind};
use crate::import::stored_view;
use crate::names;
use crate::registry::{RegistryError, ServerRecord, SqliteRegistry, StoredSecret, StoredTransport};
use crate::seal::{self, Purpose, SealContext};
use crate::secrets::{SecretError, secret_id};
use crate::sync_store::{
    Commit, Confirmer, ConflictRow, Meta, SyncStore, Trust, TrustLevel, Unopened, new_edit,
};

/// How long after a change here the daemon waits before syncing, so a burst
/// of changes goes out once.
pub const SYNC_DEBOUNCE: Duration = Duration::from_secs(2);
/// How often the daemon syncs when nothing told it to.
pub const SYNC_PERIOD: Duration = Duration::from_secs(5 * 60);
/// First retry after rein-connect could not be reached; doubles up to
/// [`SYNC_MAX_BACKOFF`].
pub const SYNC_FIRST_BACKOFF: Duration = Duration::from_secs(30);
/// Longest wait between retries while offline.
pub const SYNC_MAX_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// The largest request body one push carries, well under rein-connect's
/// request body limit (16 MiB): more goes out as several pushes, each
/// answered on its own (review round 5). A server sealed to many machines is
/// split too: its definition first, its packets in the pushes after it
/// (review round 6).
pub const MAX_PUSH_BYTES: usize = 4 * 1024 * 1024;

/// Why a sync step failed.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// Another Connect session is signed in than the one the sync started
    /// with (ADR-135): nothing goes out as the new one.
    #[error("the rein-connect session changed")]
    SessionChanged,
    /// The account's sync switch is off, or moved since it was read.
    #[error("sync is off for this account")]
    Off,
    /// This rein-connect does not sync MCP servers yet.
    #[error("rein-connect does not sync MCP servers yet; it needs an update")]
    Unsupported,
    /// The network or rein-connect failed.
    #[error("{0}")]
    Failed(String),
    /// Something on this machine failed.
    #[error("{0}")]
    Local(String),
}

impl From<RegistryError> for SyncError {
    fn from(error: RegistryError) -> Self {
        Self::Local(error.to_string())
    }
}

impl From<HubError> for SyncError {
    fn from(error: HubError) -> Self {
        Self::Local(error.to_string())
    }
}

impl From<SecretError> for SyncError {
    fn from(error: SecretError) -> Self {
        Self::Local(error.to_string())
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(error: serde_json::Error) -> Self {
        Self::Local(error.to_string())
    }
}

/// Who this machine is in a Connect session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncAccount {
    /// The account (rein-connect user id).
    pub user_id: String,
    /// This daemon's connect device id.
    pub device_id: String,
}

/// One of the account's daemons, as rein-connect lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDevice {
    /// Connect device id.
    pub device_id: String,
    /// Its name (the machine's).
    pub name: String,
    /// Its daemon's X25519 static key.
    pub noise_public: [u8; seal::KEY_LEN],
}

/// The account's machines MCP sync may know, from `GET /v1/me`: daemons
/// that are neither revoked nor waiting for approval (ADR-121), with a
/// usable X25519 key. A device nobody approved is never sealed to or heard
/// from, whatever else is true of it.
pub fn sync_devices(me: rein_protocol::ConnectMeResponse) -> Vec<SyncDevice> {
    let pending: std::collections::BTreeSet<String> = me.pending_approval.into_iter().collect();
    me.devices
        .into_iter()
        .filter(|device| {
            device.kind == rein_protocol::ConnectDeviceKind::Daemon
                && device.revoked_at.is_none()
                && !pending.contains(&device.id)
        })
        .filter_map(|device| {
            let key = URL_SAFE_NO_PAD
                .decode(device.noise_static_public_key?.trim())
                .ok()?;
            Some(SyncDevice {
                device_id: device.id,
                name: device.name,
                noise_public: key.as_slice().try_into().ok()?,
            })
        })
        .collect()
}

/// What the daemon implements on top of its connect client. Every request
/// names the Connect session the sync started with, and goes out only while
/// it is still the one signed in (ADR-135).
#[async_trait]
pub trait McpSyncApi: Send + Sync {
    /// The Connect session signed in now; `None` when signed out.
    fn session(&self) -> Option<String>;
    /// This machine's account and device in `session`, while it is the one
    /// signed in.
    fn account(&self, session: &str) -> Option<SyncAccount>;
    /// The account's daemons that are not revoked, as `session`.
    async fn devices(&self, session: &str) -> Result<Vec<SyncDevice>, SyncError>;
    /// The account's sync switch, read now as `session`.
    async fn library_sync(&self, session: &str) -> Result<LibrarySwitch, SyncError>;
    /// Pushes, carrying the switch revision the sync read as on.
    async fn push(
        &self,
        session: &str,
        request: McpSyncPush,
        revision: Option<i64>,
    ) -> Result<McpSyncPushResponse, SyncError>;
    /// Pulls everything after the cursor, and the packets of `waiting`.
    async fn pull(
        &self,
        session: &str,
        request: McpSyncPull,
    ) -> Result<McpSyncPullResponse, SyncError>;
}

/// The plaintext of a packet: a server's secret values at one version.
#[derive(Serialize, Deserialize)]
struct PacketBody {
    version: String,
    edit_id: String,
    values: BTreeMap<String, String>,
}

/// A server's definition as it syncs.
pub fn definition_of(record: &ServerRecord) -> McpSyncDefinition {
    McpSyncDefinition {
        name: record.name.clone(),
        transport: stored_view(&record.transport),
        tags: record.tags.clone(),
        enabled: record.enabled.clone(),
    }
}

/// The version of a definition ([`McpSyncDefinition::version_of`]).
pub fn version_of(server_id: &str, definition: Option<&McpSyncDefinition>) -> String {
    McpSyncDefinition::version_of(server_id, definition)
}

/// The record a synced definition becomes on this machine: secret ids are
/// this machine's, for the server's id.
pub fn record_from(
    server_id: &str,
    definition: &McpSyncDefinition,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
) -> ServerRecord {
    let refs = |kind: &str, names: &[String]| -> Vec<StoredSecret> {
        names
            .iter()
            .map(|name| StoredSecret {
                name: name.clone(),
                secret_id: secret_id(server_id, kind, name),
            })
            .collect()
    };
    let transport = match &definition.transport {
        McpTransportView::Stdio {
            command,
            args,
            cwd,
            env_keys,
        } => StoredTransport::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
            env: refs("env", env_keys),
        },
        McpTransportView::Http { url, header_keys } => StoredTransport::Http {
            url: url.clone(),
            headers: refs("header", header_keys),
        },
        McpTransportView::Sse { url, header_keys } => StoredTransport::Sse {
            url: url.clone(),
            headers: refs("header", header_keys),
        },
    };
    ServerRecord {
        id: server_id.to_owned(),
        name: definition.name.clone(),
        transport,
        tags: definition.tags.clone(),
        enabled: definition.enabled.clone(),
        imported_from: None,
        created_at,
        updated_at,
        // Set when it is written ([`McpSync::apply_record`]): this
        // computer's own, never another's.
        revision: String::new(),
    }
}

/// `record` with its secret ids pointing under `prefix`.
fn rekeyed(record: &ServerRecord, server_id: &str, prefix: Option<&str>) -> ServerRecord {
    let kind = secret_kind(&record.transport);
    let id = |name: &str| match prefix {
        Some(prefix) => format!("{prefix}/{kind}/{name}"),
        None => secret_id(server_id, kind, name),
    };
    let map = |secrets: &[StoredSecret]| -> Vec<StoredSecret> {
        secrets
            .iter()
            .map(|secret| StoredSecret {
                name: secret.name.clone(),
                secret_id: id(&secret.name),
            })
            .collect()
    };
    let transport = match &record.transport {
        StoredTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => StoredTransport::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
            env: map(env),
        },
        StoredTransport::Http { url, headers } => StoredTransport::Http {
            url: url.clone(),
            headers: map(headers),
        },
        StoredTransport::Sse { url, headers } => StoredTransport::Sse {
            url: url.clone(),
            headers: map(headers),
        },
    };
    ServerRecord {
        id: server_id.to_owned(),
        transport,
        ..record.clone()
    }
}

/// A packet opened for this machine: one server's values at one edit.
struct Opened {
    revision: i64,
    version: String,
    edit_id: String,
    values: BTreeMap<String, String>,
}

/// One machine's need for one server's packet: (server, recipient,
/// revision, edit).
type NeedKey = (String, String, i64, String);

fn need_key(need: &McpPacketNeed) -> NeedKey {
    (
        need.server_id.clone(),
        need.recipient_device_id.clone(),
        need.revision,
        need.edit_id.clone(),
    )
}

/// The edit id an unsent change goes out as: the one recorded with the
/// change, so a retried push is the same edit.
fn edit_of(meta: Option<&Meta>) -> String {
    meta.and_then(|meta| meta.local_edit.clone())
        .unwrap_or_else(new_edit)
}

/// The edit this server's last push went out as, when that push was never
/// answered and the server changed (or was removed) here since: it waits
/// for rein-connect's decision about that edit before anything else of it
/// goes out (ADR-136 rule 5).
fn unanswered(meta: &Meta) -> Option<&str> {
    meta.pushed_edit
        .as_deref()
        .filter(|pushed| meta.local_edit.as_deref() != Some(*pushed))
}

/// The plaintext of a confirmation statement: "I confirmed your key `key`".
/// A machine says it only to a machine the person confirmed on it, about
/// that machine itself; nobody passes one on.
#[derive(Serialize, Deserialize)]
struct StatementBody {
    key: String,
}

/// The account's machines as this one sees them for one sync: each
/// approved daemon rein-connect lists, and what this machine's own trust
/// makes of it (ADR-136).
#[derive(Clone, Default)]
struct Peers {
    listed: BTreeMap<String, SyncDevice>,
    trust: TrustView,
}

impl Peers {
    /// The person confirmed it here, for the key it shows now: secrets are
    /// sealed to it and its packets and removals are opened.
    fn trusts(&self, device_id: &str) -> bool {
        self.trust.trusted.contains(device_id)
    }

    /// The person decided about it here (for the key it shows now, or
    /// declined it for any key): it is not asked about.
    fn decided(&self, device_id: &str) -> bool {
        self.trusts(device_id) || self.trust.declined.contains(device_id)
    }
}

/// What a sync read before it went to the network.
struct Prepared {
    account: SyncAccount,
    /// Every definition and removal going out, across the batches.
    entries: Vec<McpSyncEntry>,
    /// What goes out, in pushes of at most [`MAX_PUSH_BYTES`].
    batches: Vec<Batch>,
    /// The `changed` counter of every pushed server at the snapshot.
    changed: BTreeMap<String, i64>,
    cursor: Option<String>,
    waiting: Vec<String>,
    /// Edits pushed earlier whose answer never came, of servers changed or
    /// removed here since: the pull asks rein-connect what it decided.
    asked: Vec<McpEditQuery>,
    peers: Peers,
}

/// One push of a sync, and what its answer settles.
struct Batch {
    push: McpSyncPush,
    /// The needs it seals for.
    sealed_needs: BTreeSet<NeedKey>,
    /// The (device, key) of each "I confirmed you" it carries, marked told
    /// when it is answered.
    told: Vec<(String, String)>,
}

/// Splits what a sync sends into pushes whose request body is at most
/// [`MAX_PUSH_BYTES`] (review round 6: the request is bounded, not the
/// server): the statements first, at most
/// [`rein_protocol::mcp_sync::MAX_CONFIRMATIONS`] a push, then each server's
/// definition followed by its packets. Packets that do not fit go in the
/// next push, after the one carrying their definition: rein-connect stores a
/// packet only for a definition it holds, and [`exchange`] leaves them out
/// once that definition is refused. Only an element larger than a push on
/// its own goes alone.
fn batches(
    entries: &[McpSyncEntry],
    packets: Vec<McpSealedPacket>,
    sealed_needs: &BTreeSet<NeedKey>,
    confirmations: Vec<McpSealedConfirmation>,
    told: Vec<(String, String)>,
) -> Result<Vec<Batch>, SyncError> {
    let mut by_server: BTreeMap<String, (Vec<McpSyncEntry>, Vec<McpSealedPacket>)> =
        BTreeMap::new();
    for entry in entries {
        by_server
            .entry(entry.server_id.clone())
            .or_default()
            .0
            .push(entry.clone());
    }
    for packet in packets {
        by_server
            .entry(packet.server_id.clone())
            .or_default()
            .1
            .push(packet);
    }
    let mut packer = Packer {
        out: Vec::new(),
        size: 0,
        empty: serde_json::to_vec(&McpSyncPush::default())?.len(),
    };
    for (confirmation, told) in confirmations.into_iter().zip(told) {
        let full = packer.out.last().is_some_and(|batch| {
            batch.push.confirmations.len() >= rein_protocol::mcp_sync::MAX_CONFIRMATIONS
        });
        let batch = packer.place(weight(&confirmation)?, full);
        batch.push.confirmations.push(confirmation);
        batch.told.push(told);
    }
    for (entries, packets) in by_server.into_values() {
        for entry in entries {
            let batch = packer.place(weight(&entry)?, false);
            batch.push.entries.push(entry);
        }
        for packet in packets {
            let batch = packer.place(weight(&packet)?, false);
            let key = (
                packet.server_id.clone(),
                packet.recipient_device_id.clone(),
                packet.revision,
                packet.edit_id.clone(),
            );
            if sealed_needs.contains(&key) {
                batch.sealed_needs.insert(key);
            }
            batch.push.packets.push(packet);
        }
    }
    Ok(packer.out)
}

/// The bytes one element adds to a push's body: its JSON and a comma.
fn weight(element: &impl Serialize) -> Result<usize, SyncError> {
    Ok(serde_json::to_vec(element)?.len() + 1)
}

/// Fills pushes one element at a time ([`batches`]).
struct Packer {
    out: Vec<Batch>,
    /// The body size of the last push so far.
    size: usize,
    /// The body size of a push with nothing in it.
    empty: usize,
}

impl Packer {
    /// The push an element of `weight` bytes goes in: the last one, unless
    /// that would take it over [`MAX_PUSH_BYTES`] (or `full` says it holds
    /// as many of its kind as a push may), when a new one starts.
    fn place(&mut self, weight: usize, full: bool) -> &mut Batch {
        let fits = self.size + weight <= MAX_PUSH_BYTES;
        if self.out.is_empty() || full || !fits {
            self.out.push(Batch {
                push: McpSyncPush::default(),
                sealed_needs: BTreeSet::new(),
                told: Vec::new(),
            });
            self.size = self.empty;
        }
        self.size += weight;
        self.out.last_mut().expect("a push was just started")
    }
}

/// What came back.
struct Exchanged {
    /// The answer of every batch rein-connect took, by its index.
    pushes: Vec<(usize, McpSyncPushResponse)>,
    pull: Option<McpSyncPullResponse>,
    /// What stopped the pull after the relay took the push.
    pull_stopped: Option<SyncError>,
}

/// What this machine's waiting servers wait on (names of the account's
/// machines), for the page ([`McpSyncStatus`]).
#[derive(Clone, Debug, Default)]
struct Waits {
    /// No machine has confirmed this one.
    awaiting: bool,
    /// Confirmed here and confirmed this one: they send once online.
    waiting_on: Vec<String>,
    /// Confirmed this one, not confirmed here yet.
    accept_here: Vec<String>,
    /// Confirmed here, have not confirmed this one yet.
    confirm_on: Vec<String>,
}

/// MCP sync for one daemon.
pub struct McpSync {
    hub: Arc<McpHub>,
    store: SyncStore,
    api: Option<Arc<dyn McpSyncApi>>,
    /// This daemon's X25519 static secret (its Noise key).
    noise_secret: [u8; seal::KEY_LEN],
    view: Mutex<LibrarySyncView>,
    status: RwLock<McpSyncStatus>,
    gate: tokio::sync::Mutex<()>,
    wake: Notify,
    pull_wake: Notify,
    /// What the last pull said some machine lacks, for the session sync
    /// belongs to; sealed by the next sync where this machine holds it.
    needs: Mutex<Vec<McpPacketNeed>>,
    /// The account's daemons as last listed: device id to name.
    names: Mutex<BTreeMap<String, String>>,
    /// This machine's device id in the session sync belongs to.
    me: Mutex<Option<String>>,
    /// Machines that need secrets this one holds, or that confirmed this
    /// one, and that the person has not confirmed here, as the last pull
    /// showed.
    asks: Mutex<Vec<McpSyncMachine>>,
    /// What servers waiting for secrets wait on, as the last pull showed.
    waits: Mutex<Waits>,
    /// What each waiting server's revision waits on, by server id, as the
    /// last pull showed (review round 8).
    server_waits: Mutex<BTreeMap<String, McpServerWait>>,
    /// Servers held back from the push, each with why when known (a value
    /// missing here, values too large to seal, a definition too large for a
    /// request): shown, never retried on their own (ADR-136 rule 8).
    held_back: Mutex<BTreeMap<String, Option<McpSyncHold>>>,
    /// Needs a push already sealed for: one still listed afterwards (the
    /// relay dropped the packet) waits for the timed sync instead of waking
    /// one at once, so nothing loops.
    sealed_needs: Mutex<BTreeSet<NeedKey>>,
    /// The needs of the last pull this machine can meet: only these wake a
    /// sync.
    meetable: Mutex<BTreeSet<NeedKey>>,
    /// The last server whose unanswered edit the last pull asked about, when
    /// there were more than one pull may ask: the next asks from after it
    /// ([`ask_window`]).
    ask_after: Mutex<Option<String>>,
    /// Tests: the next registry commit is followed by a simulated crash.
    crash_after_commit: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for McpSync {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("McpSync").finish_non_exhaustive()
    }
}

impl McpSync {
    /// Opens sync over the hub and its registry, and attaches it to the hub.
    pub async fn open(
        hub: Arc<McpHub>,
        registry: &SqliteRegistry,
        api: Option<Arc<dyn McpSyncApi>>,
        noise_secret: [u8; seal::KEY_LEN],
    ) -> Result<Arc<Self>, SyncError> {
        let store = SyncStore::open(registry.pool()).await?;
        let session = api.as_ref().and_then(|api| api.session());
        let status = if session.is_some() {
            McpSyncStatus::idle()
        } else {
            signed_out(&McpSyncStatus::idle())
        };
        let sync = Arc::new(Self {
            hub: Arc::clone(&hub),
            store,
            api,
            noise_secret,
            view: Mutex::new(LibrarySyncView::of(session.clone())),
            status: RwLock::new(status),
            gate: tokio::sync::Mutex::new(()),
            wake: Notify::new(),
            pull_wake: Notify::new(),
            needs: Mutex::new(Vec::new()),
            names: Mutex::new(BTreeMap::new()),
            me: Mutex::new(None),
            asks: Mutex::new(Vec::new()),
            waits: Mutex::new(Waits::default()),
            server_waits: Mutex::new(BTreeMap::new()),
            held_back: Mutex::new(BTreeMap::new()),
            sealed_needs: Mutex::new(BTreeSet::new()),
            meetable: Mutex::new(BTreeSet::new()),
            ask_after: Mutex::new(None),
            crash_after_commit: std::sync::atomic::AtomicBool::new(false),
        });
        // All sync state belongs to the session signed in now; any other
        // session's, or state that names none, starts over before the first
        // sync (ADR-135 rule 3), and another account's servers go first
        // (ADR-136 rule 1).
        {
            let _edit = hub.edit_lock().await;
            sync.recover().await?;
            sync.follow_store(session.as_deref()).await?;
        }
        let hook: Arc<dyn SyncHook> = sync.clone();
        hub.set_sync(Arc::downgrade(&hook));
        Ok(sync)
    }

    /// The status now.
    pub fn sync_status(&self) -> McpSyncStatus {
        self.status
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn view(&self) -> std::sync::MutexGuard<'_, LibrarySyncView> {
        self.view
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn current_session(&self) -> Option<String> {
        self.api.as_ref().and_then(|api| api.session())
    }

    fn set_status(&self, status: McpSyncStatus) {
        let status = self.decorate(status);
        *self
            .status
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = status.clone();
        let _ = self
            .hub
            .event_sender()
            .send(HubEvent::SyncChanged { status });
    }

    /// The Connect session may have changed: wakes the loop, which starts
    /// sync over for the new one. Callable from anywhere.
    pub fn session_moved(&self) {
        self.pull_wake.notify_one();
    }

    /// The account's daemons may have changed (the relay told the daemon of
    /// a pairing, an approval or a revocation, over a socket of `session`):
    /// a machine may need its packets, or need asking about, so sync now.
    /// Returns whether it woke the sync: a notice from a session sync does
    /// not belong to changes nothing.
    pub fn devices_changed(&self, session: &str) -> bool {
        if !self.view().is_of(session) {
            return false;
        }
        self.pull_wake.notify_one();
        true
    }

    /// Another machine changed the account's MCP servers (a relay notice,
    /// ADR-135): pull at once. A notice for a cursor already reached, or
    /// from a session sync does not belong to, is ignored.
    pub async fn remote_changed(&self, session: &str, seq: Option<&str>) {
        if !self.view().is_of(session) {
            return;
        }
        if let Some(seq) = seq.and_then(|seq| seq.parse::<i64>().ok()) {
            let have = self
                .store
                .cursor()
                .await
                .ok()
                .flatten()
                .and_then(|cursor| cursor.parse::<i64>().ok());
            if have.is_some_and(|have| have >= seq) {
                return;
            }
            // The session may have changed while the cursor was read: a
            // notice of the old one wakes nothing for the new one.
            if !self.view().is_of(session) {
                return;
            }
        }
        self.pull_wake.notify_one();
    }

    /// The account's sync switch moved (rein-connect's notice). One older
    /// than what is known, or from another session, changes nothing. Off
    /// shows at once, even mid-sync.
    pub fn library_sync_changed(&self, session: &str, on: bool, revision: Option<i64>) {
        let mut view = self.view();
        if !view.is_of(session) {
            return;
        }
        self.switch_moved_locked(&mut view, LibrarySwitch { on, revision });
    }

    fn switch_moved_locked(&self, view: &mut LibrarySyncView, switch: LibrarySwitch) {
        if !view.accept(switch) {
            return;
        }
        if switch.on {
            self.pull_wake.notify_one();
            return;
        }
        let current = self.sync_status();
        if !matches!(current.state, McpSyncState::SignedOut | McpSyncState::Off) {
            self.set_status(off(&current));
        }
    }

    /// Whether the switch is known on and has not moved since `epoch`.
    fn unchanged(&self, epoch: u64) -> bool {
        self.view().unchanged_since(epoch)
    }

    /// Makes sync belong to the session signed in now; another one starts
    /// it over. Returns the session.
    async fn follow_session_locked(&self) -> Result<Option<String>, SyncError> {
        let session = self.current_session();
        if self.view().session == session {
            return Ok(session);
        }
        {
            let _edit = self.hub.edit_lock().await;
            self.follow_store(session.as_deref()).await?;
        }
        self.needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.asks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.server_waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.sealed_needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.meetable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .me
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let fresh = McpSyncStatus {
            conflicts: self.conflict_views().await.unwrap_or_default(),
            ..McpSyncStatus::idle()
        };
        {
            let mut view = self.view();
            view.reset(session.clone());
            self.set_status(if session.is_some() {
                fresh
            } else {
                signed_out(&fresh)
            });
        }
        if session.is_some() {
            self.pull_wake.notify_one();
        }
        Ok(session)
    }

    /// Makes the stored sync state belong to `session`, with the hub's edit
    /// lock held. A session of another account first removes every server
    /// (and its secret values) that came here from the previous account:
    /// they are that account's, never this machine's to send to the new one
    /// (ADR-136 rule 1). The same account signed in again keeps what it
    /// holds; signing out keeps everything as it is.
    async fn follow_store(&self, session: Option<&str>) -> Result<(), SyncError> {
        let account = match session {
            Some(session) => Some(
                self.api
                    .as_ref()
                    .and_then(|api| api.account(session))
                    .ok_or(SyncError::SessionChanged)?
                    .user_id,
            ),
            None => None,
        };
        let Some(plan) = self.store.follow_plan(session, account.as_deref()).await? else {
            return Ok(());
        };
        for server_id in &plan.remove {
            self.hub.remove_synced(server_id).await?;
        }
        self.store
            .follow(session, account.as_deref(), &plan)
            .await?;
        Ok(())
    }

    /// Follows the session signed in now (a sign-in, a sign-out, another
    /// account).
    pub async fn follow_session(&self) -> Result<(), SyncError> {
        if self.view().session == self.current_session() {
            return Ok(());
        }
        let _gate = self.gate.lock().await;
        self.follow_session_locked().await.map(|_| ())
    }

    /// Pushes what changed here and pulls what changed elsewhere. Never two
    /// at once.
    pub async fn sync_now(&self) -> McpSyncStatus {
        let Some(api) = self.api.clone() else {
            let status = signed_out(&self.sync_status());
            self.set_status(status.clone());
            return status;
        };
        let _gate = self.gate.lock().await;
        let session = match self.follow_session_locked().await {
            Ok(Some(session)) => session,
            Ok(None) => {
                let status = signed_out(&self.sync_status());
                self.set_status(status.clone());
                return status;
            }
            Err(error) => {
                let status = failed(&self.sync_status(), &error);
                self.set_status(status.clone());
                return status;
            }
        };
        let before = self.sync_status();
        self.set_status(McpSyncStatus {
            state: McpSyncState::Syncing,
            ..before.clone()
        });
        let status = match self.cycle(api.as_ref(), &session, &before).await {
            Ok(status) => status,
            Err(SyncError::SessionChanged) => {
                self.session_moved();
                before.clone()
            }
            Err(error) => failed(&before, &error),
        };
        // Off decided under the view lock, which an Off notice holds while
        // it publishes: whichever comes last, Off stays.
        let view = self.view();
        let status = if view.on == Some(false)
            && !matches!(status.state, McpSyncState::Off | McpSyncState::SignedOut)
        {
            off(&status)
        } else {
            status
        };
        self.set_status(status);
        drop(view);
        self.sync_status()
    }

    /// Reads the switch from rein-connect as `session`; returns the epoch
    /// and revision when it is on.
    async fn read_switch(
        &self,
        api: &dyn McpSyncApi,
        session: &str,
    ) -> Result<Option<(u64, Option<i64>)>, SyncError> {
        let switch = api.library_sync(session).await?;
        let mut view = self.view();
        if !view.is_of(session) {
            return Err(SyncError::SessionChanged);
        }
        view.accept(switch);
        // A notice newer than this read arrived while it was out: the sync
        // runs only at a revision it read itself, so it stops here and the
        // notice's own sync follows.
        if switch.revision.is_some() && view.revision != switch.revision {
            if view.on == Some(true) {
                self.pull_wake.notify_one();
            }
            return Ok(None);
        }
        Ok((view.on == Some(true)).then_some((view.epoch, view.revision)))
    }

    fn stopped(&self, before: &McpSyncStatus) -> McpSyncStatus {
        let known = self.view().on;
        match known {
            Some(false) => off(before),
            known => {
                if known.is_none() {
                    self.pull_wake.notify_one();
                }
                before.clone()
            }
        }
    }

    async fn cycle(
        &self,
        api: &dyn McpSyncApi,
        session: &str,
        before: &McpSyncStatus,
    ) -> Result<McpSyncStatus, SyncError> {
        // 0. Unless the switch is known on, ask before anything else: off,
        //    nothing is built, sealed or sent.
        let known_on = self.view().on == Some(true);
        if !known_on && self.read_switch(api, session).await?.is_none() {
            return Ok(self.stopped(before));
        }

        // 1. Preparing: who this machine is, the account's daemons (pinned),
        //    and, under the edit lock, one consistent snapshot of what to
        //    push and seal.
        let account = api.account(session).ok_or(SyncError::SessionChanged)?;
        let listed = api.devices(session).await?;
        let peers = self.peers(&account, listed).await?;
        let prepared = {
            let _edit = self.hub.edit_lock().await;
            self.prepare(account, peers).await?
        };

        // 2. The switch, once, after all of the preparing; the push goes
        //    out at that revision with nothing else awaited in between.
        let Some((epoch, revision)) = self.read_switch(api, session).await? else {
            return Ok(self.stopped(before));
        };
        let still_on = || self.unchanged(epoch);
        if !still_on() {
            return Ok(self.stopped(before));
        }
        let exchanged = exchange(api, session, &prepared, revision, &still_on).await;

        // 3. Under the edit lock: record the push, apply the pull.
        let exchanged = match exchanged {
            Ok(exchanged) => exchanged,
            Err(error) => return self.pull_failed(api, session, epoch, error, before).await,
        };
        let _edit = self.hub.edit_lock().await;
        if api.session().as_deref() != Some(session) {
            return Err(SyncError::SessionChanged);
        }
        for (index, push) in &exchanged.pushes {
            self.record_push(&prepared, &prepared.batches[*index], push)
                .await?;
        }
        let stop = match exchanged.pull_stopped {
            Some(stopped) => Some(stopped),
            None if !self.unchanged(epoch) => Some(SyncError::Off),
            None => None,
        };
        if let Some(stop) = stop {
            drop(_edit);
            return self.pull_failed(api, session, epoch, stop, before).await;
        }
        let Some(pull) = exchanged.pull else {
            return Ok(before.clone());
        };
        match &pull.library_sync {
            Some(served) if served.library_sync && Some(served.revision) == revision => {}
            None if revision.is_none() => {}
            Some(served) => {
                // Served under another switch: nothing of it is applied.
                {
                    let mut view = self.view();
                    self.switch_moved_locked(
                        &mut view,
                        LibrarySwitch {
                            on: served.library_sync,
                            revision: Some(served.revision),
                        },
                    );
                }
                drop(_edit);
                return Ok(self.stopped(before));
            }
            None => {
                return Err(SyncError::Failed(
                    "rein-connect did not say which sync switch its answer belongs to".into(),
                ));
            }
        }
        self.apply_pull(&prepared, pull).await?;
        drop(_edit);
        if self.unsent().await? {
            self.wake.notify_one();
        }
        let status = McpSyncStatus {
            state: McpSyncState::Synced,
            last_sync: Some(Utc::now()),
            message: None,
            waiting: waiting_count(&self.store.pending().await?),
            conflicts: self.conflict_views().await?,
            ..McpSyncStatus::idle()
        };
        let on = self.view().on == Some(true);
        Ok(if on { status } else { off(&status) })
    }

    /// How a sync ends when its pull is not applied.
    async fn pull_failed(
        &self,
        api: &dyn McpSyncApi,
        session: &str,
        epoch: u64,
        error: SyncError,
        before: &McpSyncStatus,
    ) -> Result<McpSyncStatus, SyncError> {
        match error {
            SyncError::Off if !self.unchanged(epoch) => Ok(self.stopped(before)),
            SyncError::Off => {
                self.view().refused();
                match self.read_switch(api, session).await {
                    Ok(Some(_)) => {
                        self.wake.notify_one();
                        Ok(self.stopped(before))
                    }
                    Ok(None) => Ok(self.stopped(before)),
                    Err(error) => Ok(failed(&self.sync_status(), &error)),
                }
            }
            SyncError::SessionChanged => Err(SyncError::SessionChanged),
            error => Ok(failed(&self.sync_status(), &error)),
        }
    }

    /// The account's daemons as rein-connect lists them (approved and
    /// unrevoked only), each with how far this machine trusts the key it is
    /// listed with. A machine whose listed key is not the key trusted for
    /// it is not trusted at all, and the log says so.
    async fn peers(
        &self,
        account: &SyncAccount,
        listed: Vec<SyncDevice>,
    ) -> Result<Peers, SyncError> {
        let mut peers = Peers::default();
        let mut names = BTreeMap::new();
        for device in listed {
            names.insert(device.device_id.clone(), device.name.clone());
            peers.listed.insert(device.device_id.clone(), device);
        }
        peers.trust = derive_trust(
            &account.device_id,
            &self.my_key(),
            &peers.listed,
            &self.store.trusts().await?,
            &self.store.confirmers().await?,
        );
        *self
            .names
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = names;
        *self
            .me
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(account.device_id.clone());
        Ok(peers)
    }

    fn my_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(seal::public_key(&self.noise_secret))
    }

    /// Opens the confirmation statements addressed to this machine ("I
    /// confirmed your key") and records who sent each, with the key it
    /// opened with ([`SyncStore::confirm_opened`]). A statement grants
    /// nothing (review round 7): it only makes this machine ask the person
    /// about its sender. Returns the machines as they stand afterwards.
    ///
    /// rein-connect serves a statement once. One that does not open with
    /// its sender's key as listed now (this machine read the device list
    /// before that machine's key changed, or before it was listed) is kept,
    /// the newest per sender, and tried again once the listed key is
    /// another (review round 8): otherwise its recipient would never ask,
    /// and its sender, which told it, would never tell it again. What opens
    /// it is still only the key rein-connect lists, compared by the person.
    async fn take_statements(
        &self,
        prepared: &Prepared,
        statements: &[McpSealedConfirmation],
    ) -> Result<Peers, SyncError> {
        let me = &prepared.account.device_id;
        let my_key = self.my_key();
        // The newest statement from each sender: those kept from before,
        // then what this pull brought, in the order rein-connect stored it.
        let mut newest: BTreeMap<String, Unopened> = BTreeMap::new();
        // What is kept already, so a statement kept unchanged is not written
        // again on every pull (review round 9).
        let mut kept_before: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for kept in self.store.unopened().await? {
            kept_before.insert(
                kept.sender_device_id.clone(),
                (kept.sealed.clone(), kept.tried_key.clone()),
            );
            newest.insert(kept.sender_device_id.clone(), kept);
        }
        for statement in statements {
            if statement.recipient_device_id != *me || statement.sender_device_id == *me {
                continue;
            }
            newest.insert(
                statement.sender_device_id.clone(),
                Unopened {
                    sender_device_id: statement.sender_device_id.clone(),
                    sealed: statement.sealed.clone(),
                    tried_key: None,
                },
            );
        }
        for (sender_id, statement) in newest {
            let Some(sender) = prepared.peers.listed.get(&sender_id) else {
                // Not listed (yet): kept for when it is, unless it is kept
                // exactly so already.
                let unchanged = kept_before
                    .get(&sender_id)
                    .is_some_and(|(sealed, tried)| *sealed == statement.sealed && tried.is_none());
                if unchanged {
                    continue;
                }
                self.store
                    .keep_unopened(&Unopened {
                        tried_key: None,
                        ..statement
                    })
                    .await?;
                continue;
            };
            let listed_key = URL_SAFE_NO_PAD.encode(sender.noise_public);
            if statement.tried_key.as_deref() == Some(listed_key.as_str()) {
                // Tried with this very key before: nothing changed.
                continue;
            }
            let Ok(sealed) = URL_SAFE_NO_PAD.decode(&statement.sealed) else {
                self.store.drop_unopened(&sender_id).await?;
                continue;
            };
            let context = statement_context(&prepared.account.user_id, &sender_id, me);
            let Ok(plaintext) =
                seal::open(&self.noise_secret, &sender.noise_public, &context, &sealed)
            else {
                tracing::warn!(sender = %sender_id, "an MCP confirmation did not open with its sender's listed key; kept for a newer one");
                self.store
                    .keep_unopened(&Unopened {
                        tried_key: Some(listed_key),
                        ..statement
                    })
                    .await?;
                continue;
            };
            let confirms_me = serde_json::from_slice::<StatementBody>(&plaintext)
                .is_ok_and(|body| body.key == my_key);
            if confirms_me {
                // Recorded and forgotten in one step (review round 9).
                self.store
                    .confirm_opened(&sender_id, &listed_key, &my_key)
                    .await?;
            } else {
                self.store.drop_unopened(&sender_id).await?;
            }
        }
        let mut peers = prepared.peers.clone();
        peers.trust = derive_trust(
            me,
            &my_key,
            &peers.listed,
            &self.store.trusts().await?,
            &self.store.confirmers().await?,
        );
        Ok(peers)
    }

    /// Answers "Send MCP secrets to …?" (ADR-136). The fingerprint
    /// is the one the person compared; when the machine's key no longer has
    /// it, nothing is recorded.
    async fn confirm_machine(
        &self,
        device_id: &str,
        fingerprint: &str,
        send: bool,
    ) -> Result<(), HubError> {
        let unavailable =
            || HubError::Invalid("this computer is not signed in to rein-connect".into());
        let api = self.api.clone().ok_or_else(unavailable)?;
        let session = api.session().ok_or_else(unavailable)?;
        if !self.view().is_of(&session) {
            return Err(unavailable());
        }
        let listed = api
            .devices(&session)
            .await
            .map_err(|error| HubError::Invalid(error.to_string()))?;
        let device = listed
            .into_iter()
            .find(|device| device.device_id == device_id)
            .ok_or_else(|| HubError::NotFound(device_id.to_owned()))?;
        if rein_protocol::mcp_sync::fingerprint(&device.noise_public) != fingerprint {
            return Err(HubError::Invalid(
                "that computer's key changed since it was shown; compare the fingerprint again"
                    .into(),
            ));
        }
        {
            let _gate = self.gate.lock().await;
            if !self.view().is_of(&session) {
                return Err(unavailable());
            }
            self.store
                .put_trust(&Trust {
                    device_id: device.device_id.clone(),
                    key: URL_SAFE_NO_PAD.encode(device.noise_public),
                    level: if send {
                        TrustLevel::Confirmed
                    } else {
                        TrustLevel::Declined
                    },
                    told: None,
                })
                .await?;
            self.asks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|ask| ask.device_id != device.device_id);
        }
        self.pull_wake.notify_one();
        Ok(())
    }

    /// Step 1, under the edit lock: what to push and what to seal.
    async fn prepare(&self, account: SyncAccount, peers: Peers) -> Result<Prepared, SyncError> {
        // Old values an earlier write could not delete yet (review round 6).
        self.recover().await?;
        let records = self.hub.registry().list().await?;
        // A server from before sync (or from before this session) has no
        // sync row yet: it is new to the account, and goes out as such.
        let known = self.store.metas().await?;
        // Removed here before any push of it was taken: nothing to tell
        // anyone. No push is out while a sync prepares (the gate). One whose
        // push went out and was never answered stays: rein-connect may hold
        // it, and the next pull settles which ([`Self::reconcile_unanswered`]).
        for meta in known.values() {
            if meta.deleted && meta.revision == 0 && meta.pushed_edit.is_none() {
                self.store.remove_meta(&meta.server_id).await?;
            }
        }
        let known = self.store.metas().await?;
        for record in &records {
            match known.get(&record.id) {
                None => self.store.mark_changed(&record.id, false).await?,
                // Due to go out without an edit id of its own yet: it gets
                // one now, kept until the push is answered, so a retried
                // push is the same edit.
                Some(meta)
                    if (meta.changed > 0 || meta.revision == 0) && meta.local_edit.is_none() =>
                {
                    self.store
                        .put_meta(&Meta {
                            local_edit: Some(new_edit()),
                            ..meta.clone()
                        })
                        .await?;
                }
                Some(_) => {}
            }
        }
        for meta in known.values() {
            if meta.deleted && meta.changed > 0 && meta.local_edit.is_none() {
                self.store
                    .put_meta(&Meta {
                        local_edit: Some(new_edit()),
                        ..meta.clone()
                    })
                    .await?;
            }
        }
        let metas = self.store.metas().await?;
        let mut entries = Vec::new();
        let mut packets = Vec::new();
        let mut changed = BTreeMap::new();
        let mut held_back = BTreeMap::new();
        let mut sealed_needs = BTreeSet::new();
        // Sealed only to machines the person confirmed here (ADR-136): never
        // to a key rein-connect merely lists, or another machine vouches for.
        let recipients: Vec<&SyncDevice> = peers
            .listed
            .values()
            .filter(|device| {
                device.device_id != account.device_id && peers.trusts(&device.device_id)
            })
            .collect();
        let budget = push_budget()?;
        for record in &records {
            let meta = metas.get(&record.id);
            if meta.is_some_and(|meta| meta.held) {
                continue;
            }
            // Never synced (a server from before sync, or new), or changed
            // here since: it goes out.
            let due = meta.is_none_or(|meta| meta.changed > 0 || meta.revision == 0);
            if !due || meta.is_some_and(|meta| unanswered(meta).is_some()) {
                continue;
            }
            let definition = definition_of(record);
            let version = version_of(&record.id, Some(&definition));
            let revision = meta.map_or(0, |meta| meta.revision) + 1;
            changed.insert(record.id.clone(), meta.map_or(0, |meta| meta.changed));
            let entry = McpSyncEntry {
                server_id: record.id.clone(),
                name: record.name.clone(),
                revision,
                version: version.clone(),
                edit_id: edit_of(meta),
                definition: Some(definition),
                deleted: false,
                updated_at: record.updated_at,
                updated_by: None,
            };
            // A definition goes out only with its values sealed for every
            // machine it is sent to: one whose value is missing here, or
            // that does not fit a packet, is held back on its own and the
            // rest of the sync goes on (ADR-136 rule 8).
            let Some(values) = self.hub.secret_values(record)? else {
                tracing::warn!(
                    server = %record.name,
                    "a secret of this MCP server is missing here; it does not sync until it is set again"
                );
                held_back.insert(record.id.clone(), Some(McpSyncHold::MissingValue));
                continue;
            };
            // Checked even when nobody is confirmed yet: a server that could
            // never be sealed must not go out now and strand every machine
            // confirmed later.
            if !fits_a_packet(&entry, &values)? {
                tracing::warn!(server = %record.name, "an MCP server's values are too large to seal; it does not sync");
                held_back.insert(record.id.clone(), Some(McpSyncHold::ValuesTooLarge));
                continue;
            }
            // A definition no request could carry would be refused every
            // time and stop every push after it (review round 7): only this
            // server is held back.
            if weight(&entry)? > budget {
                tracing::warn!(server = %record.name, "an MCP server's definition is too large to sync");
                held_back.insert(record.id.clone(), Some(McpSyncHold::DefinitionTooLarge));
                continue;
            }
            let sealed: Result<Vec<_>, _> = recipients
                .iter()
                .map(|device| self.seal_for(&account, device, &entry, &values))
                .collect();
            match sealed {
                Ok(sealed) => packets.extend(sealed),
                Err(error) => {
                    tracing::warn!(server = %record.name, %error, "an MCP server's values could not be sealed; it does not sync");
                    held_back.insert(record.id.clone(), None);
                    continue;
                }
            }
            entries.push(entry);
        }
        // Removed here since it last synced: a tombstone goes out.
        for meta in metas.values() {
            if !(meta.deleted && meta.changed > 0 && meta.revision > 0)
                || unanswered(meta).is_some()
            {
                continue;
            }
            changed.insert(meta.server_id.clone(), meta.changed);
            let entry = McpSyncEntry {
                server_id: meta.server_id.clone(),
                name: String::new(),
                revision: meta.revision + 1,
                version: version_of(&meta.server_id, None),
                edit_id: edit_of(Some(meta)),
                definition: None,
                deleted: true,
                updated_at: Utc::now(),
                updated_by: None,
            };
            // A removal is sealed like a definition, with no values: only a
            // machine of the account can remove a server elsewhere
            // (ADR-136 rule 3).
            let sealed: Result<Vec<_>, _> = recipients
                .iter()
                .map(|device| self.seal_for(&account, device, &entry, &BTreeMap::new()))
                .collect();
            match sealed {
                Ok(sealed) => packets.extend(sealed),
                Err(error) => {
                    tracing::warn!(%error, "an MCP removal could not be sealed");
                    continue;
                }
            }
            entries.push(entry);
        }
        // Machines that lack a revision this machine holds unchanged.
        let needs = std::mem::take(
            &mut *self
                .needs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for need in needs {
            if entries
                .iter()
                .any(|entry| entry.server_id == need.server_id)
                || need.recipient_device_id == account.device_id
            {
                continue;
            }
            let Some(device) = peers.listed.get(&need.recipient_device_id) else {
                continue;
            };
            // Only to a machine confirmed here, and that opens what this one
            // seals: rein-connect would not keep it otherwise.
            if !peers.trusts(&device.device_id) || !need.opens_yours {
                continue;
            }
            let Some(meta) = metas.get(&need.server_id) else {
                continue;
            };
            if meta.revision != need.revision
                || meta.version != need.version
                || meta.edit_id != need.edit_id
                || meta.changed > 0
                || meta.held
            {
                continue;
            }
            // A removal this machine holds is sealed with no values.
            let (name, values) = if meta.deleted {
                (String::new(), BTreeMap::new())
            } else {
                let Some(record) = records.iter().find(|record| record.id == need.server_id) else {
                    continue;
                };
                let Some(values) = self.hub.secret_values(record)? else {
                    continue;
                };
                (record.name.clone(), values)
            };
            let entry = McpSyncEntry {
                server_id: need.server_id.clone(),
                name,
                revision: meta.revision,
                version: meta.version.clone(),
                edit_id: meta.edit_id.clone(),
                definition: None,
                deleted: meta.deleted,
                updated_at: Utc::now(),
                updated_by: None,
            };
            match self.seal_for(&account, device, &entry, &values) {
                Ok(packet) => {
                    sealed_needs.insert(need_key(&need));
                    packets.push(packet);
                }
                Err(error) => {
                    // Held back like a server that cannot be pushed: shown
                    // on the page, and no longer a need this machine can
                    // meet, so it wakes nothing (rule 8).
                    tracing::warn!(%error, "an MCP server's values could not be sealed for another machine");
                    held_back.insert(need.server_id.clone(), None);
                }
            }
        }
        *self
            .held_back
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = held_back;
        // Every machine confirmed here is told so once per key of each (its
        // and this machine's), sealed to it: it asks the person "Accept MCP
        // secrets from this one?" and, while it waits, says whom it waits on.
        // It grants nothing and goes nowhere else.
        let trusts = self.store.trusts().await?;
        let my_key = self.my_key();
        let mut confirmations = Vec::new();
        let mut told = Vec::new();
        for device in peers.listed.values() {
            let key = URL_SAFE_NO_PAD.encode(device.noise_public);
            let untold = trusts.get(&device.device_id).is_some_and(|trust| {
                trust.told.as_deref() != Some(my_key.as_str()) && trust.key == key
            });
            if device.device_id == account.device_id || !peers.trusts(&device.device_id) || !untold
            {
                continue;
            }
            confirmations.push(self.seal_statement(&account, device)?);
            told.push((device.device_id.clone(), key));
        }
        // Every edit about to go out is recorded before it does: if the
        // answer is lost, the next pull tells whether rein-connect took it
        // (ADR-136 rule 5).
        for entry in &entries {
            if let Some(meta) = self.store.meta(&entry.server_id).await? {
                self.store
                    .put_meta(&Meta {
                        pushed_edit: Some(entry.edit_id.clone()),
                        ..meta
                    })
                    .await?;
            }
        }
        let unanswered_edits: Vec<McpEditQuery> = self
            .store
            .metas()
            .await?
            .values()
            .filter_map(|meta| {
                unanswered(meta).map(|edit_id| McpEditQuery {
                    server_id: meta.server_id.clone(),
                    edit_id: edit_id.to_owned(),
                })
            })
            .collect();
        let asked = {
            let mut after = self
                .ask_after
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let asked = ask_window(unanswered_edits.clone(), after.as_deref());
            *after = (unanswered_edits.len() > asked.len())
                .then(|| asked.last().map(|query| query.server_id.clone()))
                .flatten();
            asked
        };
        let batches = batches(&entries, packets, &sealed_needs, confirmations, told)?;
        Ok(Prepared {
            account,
            entries,
            batches,
            changed,
            cursor: self.store.cursor().await?,
            waiting: self.store.pending().await?.into_keys().collect(),
            asked,
            peers,
        })
    }

    /// "I confirmed your key", sealed to `recipient` with this machine's key.
    fn seal_statement(
        &self,
        account: &SyncAccount,
        recipient: &SyncDevice,
    ) -> Result<McpSealedConfirmation, SyncError> {
        let body = serde_json::to_vec(&StatementBody {
            key: URL_SAFE_NO_PAD.encode(recipient.noise_public),
        })?;
        let context = statement_context(&account.user_id, &account.device_id, &recipient.device_id);
        let sealed = seal::seal(&self.noise_secret, &recipient.noise_public, &context, &body)
            .map_err(|error| SyncError::Local(error.to_string()))?;
        Ok(McpSealedConfirmation {
            recipient_device_id: recipient.device_id.clone(),
            sender_device_id: account.device_id.clone(),
            sealed: URL_SAFE_NO_PAD.encode(sealed),
        })
    }

    fn seal_for(
        &self,
        account: &SyncAccount,
        device: &SyncDevice,
        entry: &McpSyncEntry,
        values: &BTreeMap<String, String>,
    ) -> Result<McpSealedPacket, SyncError> {
        let body = serde_json::to_vec(&PacketBody {
            version: entry.version.clone(),
            edit_id: entry.edit_id.clone(),
            values: values.clone(),
        })?;
        let context = SealContext {
            purpose: Purpose::Secrets,
            user_id: &account.user_id,
            server_id: &entry.server_id,
            revision: entry.revision,
            version: &entry.version,
            edit_id: &entry.edit_id,
            sender_device_id: &account.device_id,
            recipient_device_id: &device.device_id,
        };
        let sealed = seal::seal(&self.noise_secret, &device.noise_public, &context, &body)
            .map_err(|error| SyncError::Local(error.to_string()))?;
        Ok(McpSealedPacket {
            server_id: entry.server_id.clone(),
            revision: entry.revision,
            version: entry.version.clone(),
            edit_id: entry.edit_id.clone(),
            recipient_device_id: device.device_id.clone(),
            recipient_key: Some(URL_SAFE_NO_PAD.encode(device.noise_public)),
            sender_device_id: account.device_id.clone(),
            sender_key: Some(self.my_key()),
            sealed: URL_SAFE_NO_PAD.encode(sealed),
        })
    }

    /// Records what rein-connect did with the push.
    async fn record_push(
        &self,
        prepared: &Prepared,
        batch: &Batch,
        push: &McpSyncPushResponse,
    ) -> Result<(), SyncError> {
        self.store.told(&self.my_key(), &batch.told).await?;
        self.sealed_needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(batch.sealed_needs.iter().cloned());
        for ack in &push.acks {
            let Some(entry) = prepared.entries.iter().find(|entry| {
                entry.server_id == ack.server_id
                    && entry.revision == ack.revision
                    && entry.edit_id == ack.edit_id
            }) else {
                continue;
            };
            let Some(meta) = self.store.meta(&entry.server_id).await? else {
                continue;
            };
            // Answered: the push's outcome is known now. Clearing the edit
            // that was out, recording what rein-connect decided and keeping
            // what the person did since are one write (with its conflict,
            // one transaction), so no crash can leave a removal with no
            // edit out and no revision, which the next sync would drop
            // (review round 5).
            let meta = Meta {
                pushed_edit: None,
                ..meta
            };
            let snapshot = prepared.changed.get(&entry.server_id).copied().unwrap_or(0);
            // A change made here while the push was out still goes, as its
            // own edit, and a removal made meanwhile stays a removal: the
            // row keeps what the person did since, not what was pushed
            // (ADR-136 rule 5).
            let moved_on = meta.changed != snapshot;
            let (changed, local_edit, deleted) = if moved_on {
                (meta.changed, meta.local_edit.clone(), meta.deleted)
            } else {
                (0, None, entry.deleted)
            };
            if ack.accepted {
                // Stored, or this very edit was already (a retried push).
                self.store
                    .put_meta(&Meta {
                        server_id: entry.server_id.clone(),
                        revision: entry.revision,
                        version: entry.version.clone(),
                        edit_id: entry.edit_id.clone(),
                        deleted,
                        changed,
                        local_edit,
                        held: false,
                        from_device: Some(prepared.account.device_id.clone()),
                        downloaded: meta.downloaded,
                        yield_to: None,
                        pushed_edit: None,
                    })
                    .await?;
                if self.crashed() {
                    return Err(SyncError::Local("simulated crash".into()));
                }
                continue;
            }
            if moved_on {
                // Refused, and the person changed (or removed) it since: the
                // next push carries that, and is decided then. Nothing is
                // joined, held or kept as a conflict for a server that is no
                // longer what was pushed.
                self.store.put_meta(&meta).await?;
                continue;
            }
            match ack.refusal {
                Some(McpSyncRefusal::NameTaken) => self.name_taken(entry, ack, &meta).await?,
                // Another machine changed it first: theirs is in use, this
                // machine's change is kept for the person to restore.
                _ => {
                    let settled = Meta {
                        changed: 0,
                        local_edit: None,
                        deleted: false,
                        ..meta
                    };
                    if entry.deleted {
                        self.store.put_meta(&settled).await?;
                    } else {
                        self.keep_as_conflict(&settled).await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Tests: a simulated crash was asked for ([`Self::crash_after_next_commit`]).
    fn crashed(&self) -> bool {
        self.crash_after_commit
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Keeps this machine's version of a server (and its values, under the
    /// conflict's own secret ids) for the person to restore, and writes the
    /// server's sync row `meta` in the same transaction.
    async fn keep_as_conflict(&self, meta: &Meta) -> Result<(), SyncError> {
        let server_id = meta.server_id.as_str();
        let Some(record) = self
            .hub
            .registry()
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == server_id)
        else {
            self.store.put_meta(meta).await?;
            return Ok(());
        };
        let downloaded = meta.downloaded;
        let id = format!("changed_{}", uuid::Uuid::now_v7().simple());
        let prefix = format!("mcp-conflict/{id}");
        let kept = rekeyed(&record, server_id, Some(&prefix));
        if let Some(values) = self.hub.secret_values(&record)? {
            let secrets = self.hub.secrets();
            for secret in kept.transport.secrets() {
                let key = format!("{}/{}", secret_kind(&kept.transport), secret.name);
                if let Some(value) = values.get(&key) {
                    secrets.put(&secret.secret_id, value)?;
                }
            }
        }
        self.store
            .put_meta_with_conflict(
                meta,
                &ConflictRow {
                    id,
                    server_id: server_id.to_owned(),
                    kind: McpSyncConflictKind::ChangedElsewhere,
                    record: kept,
                    other_server_id: None,
                    created_at: Utc::now(),
                    downloaded,
                },
            )
            .await?;
        Ok(())
    }

    /// Another synced server has this one's name. Both are kept: this
    /// machine's keeps running here, held back from sync, and the person
    /// decides (ADR-136 rule 4). Two that are the same server, definition
    /// and values alike, join by themselves once the other machine's values
    /// open here ([`Self::settle`]); one whose values differ never does.
    async fn name_taken(
        &self,
        entry: &McpSyncEntry,
        ack: &rein_protocol::McpSyncAck,
        meta: &Meta,
    ) -> Result<(), SyncError> {
        let other = ack.stored_server_id.clone().unwrap_or_default();
        let Some(record) = self
            .hub
            .registry()
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == entry.server_id)
        else {
            self.store.put_meta(meta).await?;
            return Ok(());
        };
        self.store
            .put_meta_with_conflict(
                &Meta {
                    held: true,
                    ..meta.clone()
                },
                &ConflictRow {
                    id: format!("name_{}", record.id),
                    server_id: record.id.clone(),
                    kind: McpSyncConflictKind::SameName,
                    record,
                    other_server_id: (!other.is_empty()).then_some(other),
                    created_at: Utc::now(),
                    downloaded: meta.downloaded,
                },
            )
            .await?;
        Ok(())
    }

    /// Writes `record` with its `values`, as sync's every write of a server
    /// does (applying another machine's change, a join, a conflict settled):
    ///
    /// 1. the values go to the secret store under references of their own,
    ///    new for this write, so the values the server runs with now are
    ///    never touched (review round 5);
    /// 2. one transaction writes the registry row with those references (in
    ///    place of `commit.replaces`, moving its share grants) and every sync
    ///    row change that goes with it: provenance, revision and edit, the
    ///    rows, pending entries and conflicts it settles (ADR-136 rules 1 and
    ///    4);
    /// 3. the values `previous` named are deleted and the server (re)starts.
    ///
    /// Before step 1 both sets of references are recorded as loose, so a
    /// failure or crash anywhere leaves one side whole: before the
    /// transaction the original stays and the values written ahead go, after
    /// it the new one stays and the old values go ([`Self::recover`]).
    async fn apply_record(
        &self,
        previous: Option<&ServerRecord>,
        record: &ServerRecord,
        values: &BTreeMap<String, String>,
        commit: Commit,
    ) -> Result<(), HubError> {
        let staged = format!("mcp/{}/sync-{}", record.id, uuid::Uuid::now_v7().simple());
        let mut record = rekeyed(record, &record.id, Some(&staged));
        // The upstream revision (ADR-149) stays when only the name, the
        // switches or the storage keys of the values changed (sync makes new
        // keys for every write), and is new for another endpoint or value.
        // Values are compared here, never hashed or sent anywhere.
        let values_changed = match previous {
            Some(previous) => !matches!(
                self.hub.secret_values(previous),
                Ok(Some(old)) if old == *values
            ),
            None => true,
        };
        record.revision =
            crate::registry::next_revision(previous, &record.id, &record.transport, values_changed);
        let loose: Vec<String> = record
            .transport
            .secrets()
            .into_iter()
            .chain(
                previous
                    .map(|old| old.transport.secrets())
                    .unwrap_or_default(),
            )
            .map(|secret| secret.secret_id.clone())
            .collect();
        self.store.put_loose(&loose).await?;
        if let Err(error) = self.hub.stage_synced(&record, values) {
            // Nothing references what was written ahead: it goes now, or at
            // the next start.
            let _ = self.recover().await;
            return Err(error);
        }
        self.store.commit_record(&record, &commit).await?;
        if self.crashed() {
            return Err(HubError::Invalid(
                "simulated crash after the registry commit".into(),
            ));
        }
        // What was committed runs now, with the values just staged rather
        // than read back (review round 7), whatever becomes of the old values
        // (review round 6); they go last, and any the secret store will not
        // delete now stay loose for the next sweep.
        let activated = self.hub.synced_committed(previous, &record, values).await;
        if let Err(error) = self.recover().await {
            tracing::warn!(%error, "could not finish cleaning up after an MCP sync write");
        }
        activated
    }

    /// Tests: the next registry commit of a sync write is followed by a
    /// simulated crash, before anything after it runs. Reopening sync over
    /// the same database then plays the next start.
    #[doc(hidden)]
    pub fn crash_after_next_commit(&self) {
        self.crash_after_commit
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Deletes the values of loose references ([`SyncStore::put_loose`])
    /// that no registry row references: the old values a sync write leaves
    /// once it committed, or what one that failed or was cut short by a crash
    /// left behind, on either side. A value the secret store will not delete
    /// now stays loose and is tried again by the next sweep: at every start
    /// and every sync (review round 6). The caller holds the edit lock.
    async fn recover(&self) -> Result<(), SyncError> {
        let loose = self.store.loose().await?;
        if loose.is_empty() {
            return Ok(());
        }
        let records = self.hub.registry().list().await?;
        let referenced: BTreeSet<&str> = records
            .iter()
            .flat_map(|record| record.transport.secrets())
            .map(|secret| secret.secret_id.as_str())
            .collect();
        let secrets = self.hub.secrets();
        let mut settled = Vec::new();
        for id in loose {
            if !referenced.contains(id.as_str())
                && let Err(error) = secrets.delete(&id)
            {
                tracing::warn!(%error, "an old MCP secret could not be deleted yet; it is tried again with the next sync");
                continue;
            }
            settled.push(id);
        }
        self.store.remove_loose(&settled).await?;
        Ok(())
    }

    /// Step 3: applies what was pulled.
    async fn apply_pull(
        &self,
        prepared: &Prepared,
        pull: McpSyncPullResponse,
    ) -> Result<(), SyncError> {
        self.reconcile_unanswered(prepared, &pull.edits).await?;
        for entry in &pull.entries {
            let meta = self.store.meta(&entry.server_id).await?;
            // Never older than, or the same as, what this machine holds.
            if meta
                .as_ref()
                .is_some_and(|meta| meta.revision >= entry.revision)
            {
                continue;
            }
            // A removal is kept like a definition until it can be applied
            // (a change of this machine's to the server is still out): the
            // cursor moves past it, so dropping it would lose it for good
            // (ADR-136 rule 5).
            if !entry.deleted && entry.definition.is_none() {
                continue;
            }
            let pending = self.store.pending().await?;
            if pending
                .get(&entry.server_id)
                .is_some_and(|held| held.revision >= entry.revision)
            {
                continue;
            }
            self.store.put_pending(entry).await?;
        }
        let peers = self.take_statements(prepared, &pull.confirmations).await?;
        let opened = self.open_packets(prepared, &peers, &pull.packets);
        self.settle(&opened).await?;
        self.ask_about(prepared, &peers, &pull.needs).await?;
        let meetable: BTreeSet<NeedKey> = self
            .satisfiable(prepared, &peers, pull.needs.clone())
            .await?
            .iter()
            .map(need_key)
            .collect();
        if let Some(cursor) = &pull.etag {
            self.store.set_cursor(cursor).await?;
        }
        // Every need is kept for the next sync to check again (the person
        // may confirm a machine meanwhile), but only one this machine can
        // meet now wakes a sync: one it cannot (a machine nobody confirmed
        // here, a revision it does not hold, a value missing here) would only
        // make it sync again and again for nothing.
        self.sealed_needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|key| meetable.contains(key));
        *self
            .meetable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = meetable;
        *self
            .needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = pull.needs;
        Ok(())
    }

    /// Settles edits whose push went out and was never answered, from what
    /// rein-connect decided for each (ADR-136 rule 5, review round 3).
    /// rein-connect records every edit's decision by its id, and one a pull
    /// asks about with no decision yet is refused there and then, so the
    /// answer is final: nothing is decided from whether a pull happened to
    /// show the server.
    ///
    /// - Accepted as revision `n`: this machine holds `n` as its own, and
    ///   what the person did since (a removal, a change) goes out as `n + 1`.
    /// - Refused: nobody holds that edit. A server removed here that never
    ///   synced is dropped; anything else goes out as its own next edit.
    /// - No answer (an older relay): kept, and asked again.
    async fn reconcile_unanswered(
        &self,
        prepared: &Prepared,
        decisions: &[McpEditDecision],
    ) -> Result<(), SyncError> {
        for decision in decisions {
            let asked = prepared.asked.iter().any(|query| {
                query.server_id == decision.server_id && query.edit_id == decision.edit_id
            });
            if !asked {
                continue;
            }
            let Some(meta) = self.store.meta(&decision.server_id).await? else {
                continue;
            };
            if unanswered(&meta) != Some(decision.edit_id.as_str()) {
                continue;
            }
            match (decision.accepted, decision.revision, &decision.version) {
                (true, Some(revision), Some(version)) if revision > meta.revision => {
                    self.store
                        .put_meta(&Meta {
                            revision,
                            version: version.clone(),
                            edit_id: decision.edit_id.clone(),
                            from_device: Some(prepared.account.device_id.clone()),
                            pushed_edit: None,
                            ..meta
                        })
                        .await?;
                }
                (false, _, _) if meta.deleted && meta.revision == 0 => {
                    self.store.remove_meta(&meta.server_id).await?;
                    continue;
                }
                _ => {
                    self.store
                        .put_meta(&Meta {
                            pushed_edit: None,
                            ..meta
                        })
                        .await?;
                }
            }
            self.wake.notify_one();
        }
        Ok(())
    }

    /// Opens the packets addressed to this machine from machines it trusts.
    /// One that fails to open is dropped; its definition keeps waiting.
    fn open_packets(
        &self,
        prepared: &Prepared,
        peers: &Peers,
        packets: &[McpSealedPacket],
    ) -> BTreeMap<String, Opened> {
        let mut opened = BTreeMap::new();
        for packet in packets {
            if packet.recipient_device_id != prepared.account.device_id {
                continue;
            }
            // Only from a machine the person confirmed here, for the key it
            // shows. A key rein-connect merely lists, or another machine's
            // word, is not enough to make it run anything.
            if !peers.trusts(&packet.sender_device_id) {
                continue;
            }
            let Some(sender) = peers.listed.get(&packet.sender_device_id) else {
                continue;
            };
            // Sealed with the key trusted for its sender, end to end (review
            // round 7): one sealed before that machine's key changed is not.
            if packet.sender_key.as_deref()
                != Some(URL_SAFE_NO_PAD.encode(sender.noise_public).as_str())
            {
                continue;
            }
            let Ok(sealed) = URL_SAFE_NO_PAD.decode(&packet.sealed) else {
                continue;
            };
            let context = SealContext {
                purpose: Purpose::Secrets,
                user_id: &prepared.account.user_id,
                server_id: &packet.server_id,
                revision: packet.revision,
                version: &packet.version,
                edit_id: &packet.edit_id,
                sender_device_id: &packet.sender_device_id,
                recipient_device_id: &prepared.account.device_id,
            };
            let Ok(plaintext) =
                seal::open(&self.noise_secret, &sender.noise_public, &context, &sealed)
            else {
                tracing::warn!(server = %packet.server_id, "an MCP secret packet did not open");
                continue;
            };
            let Ok(body) = serde_json::from_slice::<PacketBody>(&plaintext) else {
                continue;
            };
            if body.version != packet.version || body.edit_id != packet.edit_id {
                continue;
            }
            let newer = opened
                .get(&packet.server_id)
                .is_none_or(|held: &Opened| held.revision < packet.revision);
            if newer {
                opened.insert(
                    packet.server_id.clone(),
                    Opened {
                        revision: packet.revision,
                        version: packet.version.clone(),
                        edit_id: packet.edit_id.clone(),
                        values: body.values,
                    },
                );
            }
        }
        opened
    }

    /// Applies every waiting definition that can be: its packet is here, no
    /// change of this machine's is still out, and its name is free. Repeats
    /// while anything applied, so a rename that frees a name lets the next
    /// one in.
    async fn settle(&self, opened: &BTreeMap<String, Opened>) -> Result<(), SyncError> {
        loop {
            let mut progress = false;
            let records = self.hub.registry().list().await?;
            for (server_id, entry) in self.store.pending().await? {
                let meta = self.store.meta(&server_id).await?;
                if meta
                    .as_ref()
                    .is_some_and(|meta| meta.revision >= entry.revision)
                {
                    self.store.remove_pending(&server_id).await?;
                    continue;
                }
                if meta
                    .as_ref()
                    .is_some_and(|meta| meta.changed > 0 || meta.held)
                {
                    continue;
                }
                if entry.deleted {
                    // A removal deletes nothing until a machine of the
                    // account sealed it for this one (ADR-136 rule 3): one
                    // rein-connect wrote on its own stays pending, and the
                    // server keeps running. One sealed for this machine is
                    // recorded even when it never held the server (review
                    // round 8): it is then passed on to the machines that
                    // trust this one like any revision applied here, and
                    // this machine may be the only way it reaches one.
                    let sealed = opened.get(&server_id).is_some_and(|packet| {
                        packet.revision == entry.revision
                            && packet.version == entry.version
                            && packet.edit_id == entry.edit_id
                    });
                    if !sealed {
                        continue;
                    }
                    if entry.version != version_of(&server_id, None) {
                        continue;
                    }
                    self.hub.remove_synced(&server_id).await?;
                    self.store
                        .put_meta(&Meta {
                            server_id: server_id.clone(),
                            revision: entry.revision,
                            version: entry.version.clone(),
                            edit_id: entry.edit_id.clone(),
                            deleted: true,
                            changed: 0,
                            local_edit: None,
                            held: false,
                            from_device: entry.updated_by.clone(),
                            downloaded: false,
                            yield_to: None,
                            pushed_edit: None,
                        })
                        .await?;
                    self.store.remove_pending(&server_id).await?;
                    progress = true;
                    continue;
                }
                let Some(definition) = &entry.definition else {
                    continue;
                };
                if names::validate_server_name(&definition.name).is_err() {
                    continue;
                }
                let taken = records
                    .iter()
                    .find(|record| record.name == definition.name && record.id != server_id);
                let Some(packet) = opened.get(&server_id) else {
                    continue;
                };
                // Exactly this revision, version and edit: an edit that lost
                // (the same definition with another token) never applies.
                if packet.revision != entry.revision
                    || packet.version != entry.version
                    || packet.edit_id != entry.edit_id
                {
                    continue;
                }
                let values = &packet.values;
                if version_of(&server_id, Some(definition)) != entry.version {
                    continue;
                }
                let meta_for = |downloaded: bool| Meta {
                    server_id: server_id.clone(),
                    revision: entry.revision,
                    version: entry.version.clone(),
                    edit_id: entry.edit_id.clone(),
                    deleted: false,
                    changed: 0,
                    local_edit: None,
                    held: false,
                    from_device: entry.updated_by.clone(),
                    downloaded,
                    yield_to: None,
                    pushed_edit: None,
                };
                let applied = if let Some(local) = taken {
                    // The name is this machine's own server's: it gives way
                    // only when it is the same server (definition and values)
                    // or the person chose the synced one.
                    let Some(local_meta) = self.store.meta(&local.id).await? else {
                        continue;
                    };
                    let same = local_meta.revision == 0
                        && version_of(&local.id, Some(&definition_of(local))) == entry.version
                        && self.hub.secret_values(local)?.as_ref() == Some(values);
                    let chosen = local_meta.yield_to.as_deref() == Some(server_id.as_str());
                    if !same && !chosen {
                        continue;
                    }
                    let record =
                        record_from(&server_id, definition, local.created_at, entry.updated_at);
                    // Joined with identical values, they stay what this
                    // machine's own were; otherwise the account's (rule 1).
                    let commit = Commit {
                        replaces: Some(local.id.clone()),
                        metas: vec![meta_for(local_meta.downloaded || !same)],
                        remove_metas: vec![local.id.clone()],
                        remove_pending: vec![server_id.clone()],
                        remove_conflicts: vec![format!("name_{}", local.id)],
                    };
                    self.apply_record(Some(local), &record, values, commit)
                        .await
                } else {
                    let previous = records.iter().find(|record| record.id == server_id);
                    let created_at = previous.map_or(entry.updated_at, |record| record.created_at);
                    let record = record_from(&server_id, definition, created_at, entry.updated_at);
                    // Another machine's definition and values: the
                    // account's, not this machine's (rule 1), written with
                    // the row in one transaction.
                    let commit = Commit {
                        metas: vec![meta_for(true)],
                        remove_pending: vec![server_id.clone()],
                        ..Commit::default()
                    };
                    self.apply_record(previous, &record, values, commit).await
                };
                if let Err(error) = applied {
                    tracing::warn!(server = %definition.name, %error, "could not apply a synced MCP server");
                    continue;
                }
                progress = true;
            }
            if !progress {
                return Ok(());
            }
        }
    }

    /// The needs this machine can meet now: for a machine it sends to, a
    /// revision it holds unchanged here, with every value here.
    async fn satisfiable(
        &self,
        prepared: &Prepared,
        peers: &Peers,
        needs: Vec<McpPacketNeed>,
    ) -> Result<Vec<McpPacketNeed>, SyncError> {
        let metas = self.store.metas().await?;
        let records = self.hub.registry().list().await?;
        let held_back = self
            .held_back
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut out = Vec::new();
        for need in needs {
            if need.recipient_device_id == prepared.account.device_id
                || !peers.trusts(&need.recipient_device_id)
                || !need.opens_yours
                || held_back.contains_key(&need.server_id)
            {
                continue;
            }
            let Some(meta) = metas.get(&need.server_id) else {
                continue;
            };
            if meta.revision != need.revision
                || meta.version != need.version
                || meta.edit_id != need.edit_id
                || meta.changed > 0
                || meta.held
            {
                continue;
            }
            if !meta.deleted {
                let Some(record) = records.iter().find(|record| record.id == need.server_id) else {
                    continue;
                };
                if self.hub.secret_values(record)?.is_none() {
                    continue;
                }
            }
            out.push(need);
        }
        Ok(out)
    }

    /// Works out which machines to ask the person about, each with its
    /// fingerprint, among those the person decided nothing about here (for
    /// the key they show now):
    ///
    /// - each that confirmed this machine: "Accept MCP secrets from …?"
    ///   (review round 7: confirmation happens on both sides, and this is how
    ///   the second side learns of the first);
    /// - each that needs a server this machine holds (unchanged, values
    ///   here): "Send MCP secrets to …?".
    ///
    /// Also what servers waiting for secrets wait on ([`Waits`]).
    async fn ask_about(
        &self,
        prepared: &Prepared,
        peers: &Peers,
        needs: &[McpPacketNeed],
    ) -> Result<(), SyncError> {
        let metas = self.store.metas().await?;
        let records = self.hub.registry().list().await?;
        let mut asks: BTreeMap<String, McpSyncMachine> = BTreeMap::new();
        let ask = |device: &SyncDevice, ask: McpSyncAsk| McpSyncMachine {
            device_id: device.device_id.clone(),
            name: device.name.clone(),
            fingerprint: rein_protocol::mcp_sync::fingerprint(&device.noise_public),
            ask,
            key_changed: peers.trust.rekeyed.contains(&device.device_id),
        };
        for device_id in &peers.trust.confirmed_me {
            if peers.decided(device_id) {
                continue;
            }
            if let Some(device) = peers.listed.get(device_id) {
                asks.insert(device_id.clone(), ask(device, McpSyncAsk::Accept));
            }
        }
        for need in needs {
            if need.recipient_device_id == prepared.account.device_id
                || asks.contains_key(&need.recipient_device_id)
            {
                continue;
            }
            let Some(device) = peers.listed.get(&need.recipient_device_id) else {
                continue;
            };
            if peers.decided(&device.device_id) {
                continue;
            }
            let Some(meta) = metas.get(&need.server_id) else {
                continue;
            };
            if meta.deleted
                || meta.changed > 0
                || meta.revision != need.revision
                || meta.edit_id != need.edit_id
            {
                continue;
            }
            let Some(record) = records.iter().find(|record| record.id == need.server_id) else {
                continue;
            };
            if self.hub.secret_values(record)?.is_none() {
                continue;
            }
            asks.insert(device.device_id.clone(), ask(device, McpSyncAsk::Send));
        }
        *self
            .asks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = asks.into_values().collect();
        let pending = self.store.pending().await?;
        let waiting = waiting_count(&pending) > 0;
        *self
            .waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = if waiting {
            waits_of(peers)
        } else {
            Waits::default()
        };
        *self
            .server_waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            server_waits_of(&prepared.account.device_id, peers, &pending, needs);
        Ok(())
    }

    /// What sync holds in memory that the status shows: this machine's
    /// fingerprint, the machines to ask about, and what waiting servers wait
    /// on.
    fn decorate(&self, mut status: McpSyncStatus) -> McpSyncStatus {
        status.fingerprint = Some(rein_protocol::mcp_sync::fingerprint(&seal::public_key(
            &self.noise_secret,
        )));
        status.confirm = self
            .asks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let waits = if status.waiting > 0 {
            self.waits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        } else {
            Waits::default()
        };
        status.awaiting_confirmation = waits.awaiting;
        status.waiting_on = waits.waiting_on;
        status.accept_here = waits.accept_here;
        status.confirm_on = waits.confirm_on;
        status
    }

    /// Whether something here has not gone out yet.
    /// Only what the next sync can actually send counts: a server held back
    /// (a value missing, too large) and a need already sealed for do not, so
    /// a sync never wakes the next one for nothing (ADR-136 rule 8).
    async fn unsent(&self) -> Result<bool, SyncError> {
        let metas = self.store.metas().await?;
        let records = self.hub.registry().list().await?;
        let held_back = self
            .held_back
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let sealed = self
            .sealed_needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        // A change waiting for rein-connect's decision about an earlier
        // edit of it is not unsent: the next pull asks, and its answer wakes
        // the push (rule 5).
        Ok(metas.values().any(|meta| {
            meta.changed > 0
                && !meta.held
                && (meta.revision > 0 || !meta.deleted)
                && !held_back.contains_key(&meta.server_id)
                && unanswered(meta).is_none()
        }) || records
            .iter()
            .any(|record| !metas.contains_key(&record.id) && !held_back.contains_key(&record.id))
            || self
                .meetable
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .any(|need| !sealed.contains(need)))
    }

    /// Whether a sync now would have something to send: a change here, or
    /// a need of another machine's this one can meet and has not sealed for
    /// yet. A sync wakes the next one only when this is true.
    pub async fn has_unsent(&self) -> bool {
        self.unsent().await.unwrap_or(false)
    }

    async fn conflict_views(&self) -> Result<Vec<McpSyncConflict>, SyncError> {
        let pending = self.store.pending().await?;
        let records = self.hub.registry().list().await?;
        Ok(self
            .store
            .conflicts()
            .await?
            .into_iter()
            .map(|conflict| {
                let theirs = match conflict.kind {
                    McpSyncConflictKind::SameName => conflict
                        .other_server_id
                        .as_ref()
                        .and_then(|other| pending.get(other))
                        .and_then(|entry| entry.definition.as_ref())
                        .map(|definition| definition.transport.clone()),
                    McpSyncConflictKind::ChangedElsewhere => records
                        .iter()
                        .find(|record| record.id == conflict.server_id)
                        .map(|record| stored_view(&record.transport))
                        .or_else(|| {
                            pending
                                .get(&conflict.server_id)
                                .and_then(|entry| entry.definition.as_ref())
                                .map(|definition| definition.transport.clone())
                        }),
                };
                McpSyncConflict {
                    id: conflict.id,
                    server: conflict.record.name.clone(),
                    kind: conflict.kind,
                    mine: stored_view(&conflict.record.transport),
                    theirs,
                    at: conflict.created_at,
                }
            })
            .collect())
    }

    /// Publishes the status again after a change outside a sync.
    async fn republish(&self) {
        let mut status = self.sync_status();
        if let Ok(conflicts) = self.conflict_views().await {
            status.conflicts = conflicts;
        }
        if let Ok(pending) = self.store.pending().await {
            status.waiting = waiting_count(&pending);
        }
        self.set_status(status);
    }

    /// Syncs on its own: [`SYNC_DEBOUNCE`] after a change here, at once when
    /// another machine's change is announced, every [`SYNC_PERIOD`] as a
    /// fallback. Offline it backs off.
    pub async fn run(self: Arc<Self>) {
        let mut backoff = SYNC_FIRST_BACKOFF;
        let mut next = tokio::time::Instant::now() + SYNC_DEBOUNCE;
        loop {
            tokio::select! {
                () = self.wake.notified() => {
                    tokio::time::sleep(SYNC_DEBOUNCE).await;
                    let _ = tokio::time::timeout(Duration::ZERO, self.wake.notified()).await;
                }
                () = self.pull_wake.notified() => {}
                () = tokio::time::sleep_until(next) => {}
            }
            if let Err(error) = self.follow_session().await {
                tracing::warn!(%error, "could not start MCP sync over for the new session");
            }
            if self.current_session().is_none() {
                next = tokio::time::Instant::now() + SYNC_PERIOD;
                continue;
            }
            let state = self.sync_now().await.state;
            next = tokio::time::Instant::now()
                + if state == McpSyncState::Offline {
                    let wait = backoff;
                    backoff = (backoff * 2).min(SYNC_MAX_BACKOFF);
                    wait
                } else {
                    backoff = SYNC_FIRST_BACKOFF;
                    SYNC_PERIOD
                };
        }
    }

    /// Settles a name conflict.
    async fn resolve_same_name(
        &self,
        conflict: &ConflictRow,
        resolution: McpSyncResolution,
    ) -> Result<(), HubError> {
        let local = conflict.server_id.clone();
        let registry = self.hub.registry();
        let Some(record) = registry
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == local)
        else {
            self.store.remove_meta(&local).await?;
            return Ok(());
        };
        match resolution {
            McpSyncResolution::KeepMine => {
                // This machine's server takes the synced one's place: under
                // its id, with its share grants moved, written before the
                // original goes (rule 4).
                let Some(other) = conflict.other_server_id.clone() else {
                    return Err(HubError::Invalid("the synced server is unknown".into()));
                };
                let values = self.hub.secret_values(&record)?.unwrap_or_default();
                let pending = self.store.pending().await?.remove(&other);
                let held = self.store.meta(&other).await?;
                let revision = pending
                    .as_ref()
                    .map(|entry| entry.revision)
                    .max(held.as_ref().map(|meta| meta.revision))
                    .unwrap_or(0);
                let replaced = rekeyed(&record, &other, None);
                let downloaded = conflict.downloaded
                    || self
                        .store
                        .meta(&local)
                        .await?
                        .is_some_and(|meta| meta.downloaded);
                // The swap, this machine's change of the synced server going
                // out, and the conflict settled: one transaction, so a crash
                // after it never leaves the replacement without its sync row
                // (which would go out as a new server).
                let commit = Commit {
                    replaces: Some(local.clone()),
                    metas: vec![Meta {
                        server_id: other.clone(),
                        revision,
                        version: String::new(),
                        edit_id: String::new(),
                        deleted: false,
                        changed: 1,
                        local_edit: Some(new_edit()),
                        held: false,
                        from_device: None,
                        downloaded,
                        yield_to: None,
                        pushed_edit: None,
                    }],
                    remove_metas: vec![local.clone()],
                    remove_pending: vec![other.clone()],
                    remove_conflicts: vec![conflict.id.clone()],
                };
                self.apply_record(Some(&record), &replaced, &values, commit)
                    .await?;
            }
            McpSyncResolution::UseSynced => {
                // This machine's server keeps running, held back, until the
                // synced one's values open here; then it gives way to it in
                // one step (rule 4).
                if let Some(meta) = self.store.meta(&local).await? {
                    self.store
                        .put_meta(&Meta {
                            held: true,
                            yield_to: conflict.other_server_id.clone(),
                            ..meta
                        })
                        .await?;
                }
            }
            McpSyncResolution::KeepBoth { name } => {
                let name = names::normalise_server_name(&name);
                names::validate_server_name(&name)?;
                if registry.get(&name).await?.is_some() {
                    return Err(HubError::Conflict(name));
                }
                let values = self.hub.secret_values(&record)?.unwrap_or_default();
                let renamed = ServerRecord {
                    name,
                    updated_at: Utc::now(),
                    ..record.clone()
                };
                // The renamed server keeps where it came from (rule 1).
                let downloaded = conflict.downloaded
                    || self
                        .store
                        .meta(&local)
                        .await?
                        .is_some_and(|meta| meta.downloaded);
                let commit = Commit {
                    metas: vec![Meta {
                        server_id: local,
                        revision: 0,
                        version: String::new(),
                        edit_id: String::new(),
                        deleted: false,
                        changed: 1,
                        local_edit: Some(new_edit()),
                        held: false,
                        from_device: None,
                        downloaded,
                        yield_to: None,
                        pushed_edit: None,
                    }],
                    remove_conflicts: vec![conflict.id.clone()],
                    ..Commit::default()
                };
                self.apply_record(Some(&record), &renamed, &values, commit)
                    .await?;
            }
        }
        Ok(())
    }

    /// Settles a "changed elsewhere" conflict.
    async fn resolve_changed(
        &self,
        conflict: &ConflictRow,
        resolution: McpSyncResolution,
    ) -> Result<(), HubError> {
        let secrets = self.hub.secrets();
        let kept = &conflict.record;
        let kind = secret_kind(&kept.transport);
        let mut values = BTreeMap::new();
        for secret in kept.transport.secrets() {
            if let Some(value) = secrets.get(&secret.secret_id)? {
                values.insert(format!("{kind}/{}", secret.name), value);
            }
        }
        match resolution {
            McpSyncResolution::UseSynced => {}
            McpSyncResolution::KeepMine => {
                let registry = self.hub.registry();
                if let Some(other) = registry.get(&kept.name).await?
                    && other.id != conflict.server_id
                {
                    return Err(HubError::Conflict(kept.name.clone()));
                }
                let restored = ServerRecord {
                    updated_at: Utc::now(),
                    ..rekeyed(kept, &conflict.server_id, None)
                };
                let previous = registry
                    .list()
                    .await?
                    .into_iter()
                    .find(|record| record.id == conflict.server_id);
                let meta = self.store.meta(&conflict.server_id).await?;
                let pending = self.store.pending().await?.remove(&conflict.server_id);
                let revision = meta
                    .as_ref()
                    .map(|meta| meta.revision)
                    .max(pending.as_ref().map(|entry| entry.revision))
                    .unwrap_or(0);
                // Restored with the provenance it was kept with (rule 1),
                // its row and the conflict settled in one transaction.
                let commit = Commit {
                    metas: vec![Meta {
                        server_id: conflict.server_id.clone(),
                        revision,
                        version: String::new(),
                        edit_id: meta
                            .as_ref()
                            .map(|meta| meta.edit_id.clone())
                            .unwrap_or_default(),
                        deleted: false,
                        changed: meta.as_ref().map_or(1, |meta| meta.changed + 1),
                        local_edit: Some(new_edit()),
                        held: false,
                        from_device: None,
                        downloaded: conflict.downloaded
                            || meta.as_ref().is_some_and(|meta| meta.downloaded),
                        yield_to: None,
                        pushed_edit: meta.as_ref().and_then(|meta| meta.pushed_edit.clone()),
                    }],
                    remove_pending: vec![conflict.server_id.clone()],
                    remove_conflicts: vec![conflict.id.clone()],
                    ..Commit::default()
                };
                self.apply_record(previous.as_ref(), &restored, &values, commit)
                    .await?;
            }
            McpSyncResolution::KeepBoth { name } => {
                let name = names::normalise_server_name(&name);
                names::validate_server_name(&name)?;
                if self.hub.registry().get(&name).await?.is_some() {
                    return Err(HubError::Conflict(name));
                }
                let id = format!("srv_{}", uuid::Uuid::now_v7());
                let copy = ServerRecord {
                    name,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    ..rekeyed(kept, &id, None)
                };
                // A copy of the kept version is as much the account's as the
                // version was (rule 1): written with its row, which says so,
                // in one transaction.
                let commit = Commit {
                    metas: vec![Meta {
                        server_id: id,
                        revision: 0,
                        version: String::new(),
                        edit_id: String::new(),
                        deleted: false,
                        changed: 1,
                        local_edit: Some(new_edit()),
                        held: false,
                        from_device: None,
                        downloaded: conflict.downloaded,
                        yield_to: None,
                        pushed_edit: None,
                    }],
                    remove_conflicts: vec![conflict.id.clone()],
                    ..Commit::default()
                };
                self.apply_record(None, &copy, &values, commit).await?;
            }
        }
        for secret in kept.transport.secrets() {
            secrets.delete(&secret.secret_id)?;
        }
        Ok(())
    }
}

#[async_trait]
impl SyncHook for McpSync {
    async fn local_change(&self, server_id: &str) {
        let removed = !self
            .hub
            .registry()
            .list()
            .await
            .map(|records| records.iter().any(|record| record.id == server_id))
            .unwrap_or(true);
        if let Err(error) = self.store.mark_changed(server_id, removed).await {
            tracing::warn!(%error, "could not record an MCP change for sync");
        }
        self.wake.notify_one();
    }

    async fn annotate(&self, views: &mut Vec<McpServerView>) {
        let (Ok(metas), Ok(pending)) = (self.store.metas().await, self.store.pending().await)
        else {
            return;
        };
        let names = self
            .names
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let held_back = self
            .held_back
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let me = self
            .me
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let server_waits = self
            .server_waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let from = |device: Option<&String>| {
            device
                .filter(|device| me.as_ref() != Some(*device))
                .and_then(|device| names.get(device).cloned())
        };
        for view in views.iter_mut() {
            let meta = metas.get(&view.id);
            let waiting = pending.get(&view.id).is_some_and(|entry| !entry.deleted);
            let held = held_back.get(&view.id);
            if meta.is_none() && !waiting && held.is_none() {
                continue;
            }
            view.sync = Some(McpServerSync {
                from_machine: from(meta.and_then(|meta| meta.from_device.as_ref())),
                waiting,
                held_back: held.is_some(),
                held_reason: held.copied().flatten(),
                wait: waiting
                    .then(|| server_waits.get(&view.id).cloned())
                    .flatten(),
            });
        }
        for (server_id, entry) in &pending {
            let Some(definition) = &entry.definition else {
                continue;
            };
            if views
                .iter()
                .any(|view| view.id == *server_id || view.name == definition.name)
            {
                continue;
            }
            views.push(McpServerView {
                id: server_id.clone(),
                name: definition.name.clone(),
                transport: definition.transport.clone(),
                tags: definition.tags.clone(),
                enabled: definition.enabled.clone(),
                status: McpServerStatusKind::Waiting,
                tool_count: 0,
                last_error: None,
                runs_on: None,
                shared_to: Vec::new(),
                imported_from: None,
                updated_at: entry.updated_at,
                sync: Some(McpServerSync {
                    from_machine: from(entry.updated_by.as_ref()),
                    waiting: true,
                    held_back: false,
                    held_reason: None,
                    wait: server_waits.get(server_id).cloned(),
                }),
                apps_enabled: true,
                revision: None,
                sign_in: None,
            });
        }
    }

    async fn status(&self) -> McpSyncStatus {
        let mut status = self.sync_status();
        if let Ok(conflicts) = self.conflict_views().await {
            status.conflicts = conflicts;
        }
        self.decorate(status)
    }

    async fn confirm(
        &self,
        device_id: &str,
        fingerprint: &str,
        send: bool,
    ) -> Result<(), HubError> {
        self.confirm_machine(device_id, fingerprint, send).await?;
        self.republish().await;
        Ok(())
    }

    async fn resolve(
        &self,
        conflict_id: &str,
        resolution: McpSyncResolution,
    ) -> Result<(), HubError> {
        {
            let _edit = self.hub.edit_lock().await;
            let conflict = self
                .store
                .conflicts()
                .await?
                .into_iter()
                .find(|conflict| conflict.id == conflict_id)
                .ok_or_else(|| HubError::NotFound(conflict_id.to_owned()))?;
            match conflict.kind {
                McpSyncConflictKind::SameName => {
                    self.resolve_same_name(&conflict, resolution).await?;
                }
                McpSyncConflictKind::ChangedElsewhere => {
                    self.resolve_changed(&conflict, resolution).await?;
                }
            }
            self.store.remove_conflict(conflict_id).await?;
        }
        self.republish().await;
        self.wake.notify_one();
        Ok(())
    }
}

/// Step 2, without any lock: only the network. The pushes go out one after
/// another while there is something to send, then the pull, each only while
/// the switch has not moved since the read. A push that fails stops the
/// rest; what rein-connect took before it is still recorded.
async fn exchange(
    api: &dyn McpSyncApi,
    session: &str,
    prepared: &Prepared,
    revision: Option<i64>,
    still_on: &(dyn Fn() -> bool + Sync),
) -> Result<Exchanged, SyncError> {
    let go = || {
        if still_on() {
            Ok(())
        } else {
            Err(SyncError::Off)
        }
    };
    let mut pushes = Vec::new();
    let mut stopped = None;
    // Definitions rein-connect refused: their packets in a later push would
    // only be dropped there (review round 6).
    let mut refused: BTreeSet<(String, i64, String)> = BTreeSet::new();
    for (index, batch) in prepared.batches.iter().enumerate() {
        let mut push = batch.push.clone();
        push.packets.retain(|packet| {
            !refused.contains(&(
                packet.server_id.clone(),
                packet.revision,
                packet.edit_id.clone(),
            ))
        });
        if push.entries.is_empty() && push.packets.is_empty() && push.confirmations.is_empty() {
            continue;
        }
        let pushed = match go() {
            Ok(()) => api.push(session, push, revision).await,
            Err(error) => Err(error),
        };
        match pushed {
            Ok(answer) => {
                refused.extend(
                    answer
                        .acks
                        .iter()
                        .filter(|ack| !ack.accepted)
                        .map(|ack| (ack.server_id.clone(), ack.revision, ack.edit_id.clone())),
                );
                pushes.push((index, answer));
            }
            Err(error) => {
                stopped = Some(error);
                break;
            }
        }
    }
    let pull = match (stopped, go()) {
        (Some(stopped), _) | (None, Err(stopped)) => Err(stopped),
        (None, Ok(())) => {
            api.pull(
                session,
                McpSyncPull {
                    since: prepared.cursor.clone(),
                    waiting: prepared.waiting.clone(),
                    edits: prepared.asked.clone(),
                    opens_from: Some(prepared.peers.trust.trusted.iter().cloned().collect()),
                },
            )
            .await
        }
    };
    match pull {
        Ok(pull) => Ok(Exchanged {
            pushes,
            pull: Some(pull),
            pull_stopped: None,
        }),
        // The relay took some of the push: that is still recorded.
        Err(stopped) if !pushes.is_empty() => Ok(Exchanged {
            pushes,
            pull: None,
            pull_stopped: Some(stopped),
        }),
        Err(stopped) => Err(stopped),
    }
}

/// Whom this machine trusts, as [`derive_trust`] works it out, by device id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrustView {
    /// Confirmed here, with the key it shows: sealed to, and its packets and
    /// removals opened.
    pub(crate) trusted: BTreeSet<String>,
    /// Declined here, whatever key it shows.
    pub(crate) declined: BTreeSet<String>,
    /// Confirmed here with another key than the one it shows now: neither
    /// sealed to nor heard from until the person confirms the new key.
    pub(crate) rekeyed: BTreeSet<String>,
    /// Said it confirmed this machine's own key, with the key it shows, and
    /// not declined here.
    pub(crate) confirmed_me: BTreeSet<String>,
}

/// Whom this machine trusts (ADR-136's trust rule), for the machines
/// rein-connect lists now. Trust is local and has no exception (review round
/// 7, the person's decision: "confirm on both sides"): it comes only from
/// what the person decided here (`trusts`), each decision for one key.
///
/// - A machine confirmed here is sealed to and heard from while rein-connect
///   lists it with the key that was confirmed. Listed with another key, it
///   is neither; the person decides about the new key here.
/// - A machine the person declined here is neither, whatever key it shows.
/// - What a machine says (`confirmers`, "I confirmed you") grants nothing:
///   it only makes this machine ask the person about it.
pub(crate) fn derive_trust(
    me: &str,
    my_key: &str,
    listed: &BTreeMap<String, SyncDevice>,
    trusts: &BTreeMap<String, Trust>,
    confirmers: &[Confirmer],
) -> TrustView {
    let key_of = |device: &str| {
        listed
            .get(device)
            .map(|device| URL_SAFE_NO_PAD.encode(device.noise_public))
    };
    let mut view = TrustView::default();
    for (device, trust) in trusts {
        if device == me {
            continue;
        }
        match (trust.level, key_of(device)) {
            (TrustLevel::Declined, _) => {
                view.declined.insert(device.clone());
            }
            (TrustLevel::Confirmed, Some(key)) if key == trust.key => {
                view.trusted.insert(device.clone());
            }
            (TrustLevel::Confirmed, Some(_)) => {
                tracing::warn!(
                    device = %device,
                    "a machine's key is not the one confirmed for it; MCP secrets are not exchanged with it"
                );
                view.rekeyed.insert(device.clone());
            }
            (TrustLevel::Confirmed, None) => {}
        }
    }
    for confirmer in confirmers {
        if confirmer.device_id != me
            && !view.declined.contains(&confirmer.device_id)
            && key_of(&confirmer.device_id).as_deref() == Some(confirmer.key.as_str())
            && confirmer.named == my_key
        {
            view.confirmed_me.insert(confirmer.device_id.clone());
        }
    }
    view
}

/// What a machine's waiting servers wait on, by the names rein-connect lists
/// ([`Waits`]).
fn waits_of(peers: &Peers) -> Waits {
    let trust = &peers.trust;
    let names = |ids: &mut dyn Iterator<Item = &String>| -> Vec<String> {
        ids.filter_map(|id| peers.listed.get(id).map(|device| device.name.clone()))
            .collect()
    };
    Waits {
        awaiting: trust.confirmed_me.is_empty(),
        waiting_on: names(&mut trust.confirmed_me.intersection(&trust.trusted)),
        accept_here: names(
            &mut trust
                .confirmed_me
                .iter()
                .filter(|device| !peers.decided(device)),
        ),
        confirm_on: names(&mut trust.trusted.difference(&trust.confirmed_me)),
    }
}

/// What each server waiting here waits on, for the revision it waits for
/// (review round 8): the account's other computers that hold that revision
/// (rein-connect lists no need of theirs for it: they made it, or have a
/// packet for it they open), each by what is missing before it sends it
/// here. A computer declined here helps nothing and is left out; a server
/// no known computer holds gets no entry, and the page says only that it
/// waits.
fn server_waits_of(
    me: &str,
    peers: &Peers,
    pending: &BTreeMap<String, McpSyncEntry>,
    needs: &[McpPacketNeed],
) -> BTreeMap<String, McpServerWait> {
    let trust = &peers.trust;
    let mut out = BTreeMap::new();
    for (server_id, entry) in pending {
        if entry.deleted {
            continue;
        }
        let mut wait = McpServerWait::default();
        for (device_id, device) in &peers.listed {
            if device_id == me || trust.declined.contains(device_id) {
                continue;
            }
            // Only the computer that wrote the revision is known to hold its
            // values (review round 9): another one with a packet for it may
            // not have applied it (a name clash there), so it may not pass
            // it on, and naming it would point at the wrong step.
            if entry.updated_by.as_deref() != Some(device_id.as_str()) {
                continue;
            }
            let lacks = needs.iter().any(|need| {
                need.server_id == *server_id
                    && need.revision == entry.revision
                    && need.edit_id == entry.edit_id
                    && need.recipient_device_id == *device_id
            });
            if lacks {
                continue;
            }
            let confirmed_me = trust.confirmed_me.contains(device_id);
            let list = if confirmed_me && trust.trusted.contains(device_id) {
                &mut wait.waiting_on
            } else if confirmed_me {
                &mut wait.accept_here
            } else {
                &mut wait.confirm_on
            };
            list.push(device.name.clone());
        }
        if wait != McpServerWait::default() {
            out.insert(server_id.clone(), wait);
        }
    }
    out
}

/// The most one push element may weigh: a push with nothing else in it
/// ([`MAX_PUSH_BYTES`] less the empty push's body).
fn push_budget() -> Result<usize, SyncError> {
    Ok(MAX_PUSH_BYTES - serde_json::to_vec(&McpSyncPush::default())?.len())
}

/// The unanswered edits one pull asks about (review round 4): at most
/// [`MAX_EDIT_QUERIES`], starting after the server `after` the previous pull
/// ended at and wrapping round, so with more than a pull may ask every edit
/// is asked about in turn and none waits for good. `queries` are in server
/// order, one per server; the window keeps the order it was taken in, so
/// its last is where the next one starts after.
fn ask_window(mut queries: Vec<McpEditQuery>, after: Option<&str>) -> Vec<McpEditQuery> {
    if let Some(after) = after {
        let start = queries.partition_point(|query| query.server_id.as_str() <= after);
        queries.rotate_left(start);
    }
    queries.truncate(MAX_EDIT_QUERIES);
    queries
}

/// Whether `values` for `entry` fit one packet ([`seal::MAX_PLAINTEXT`]).
fn fits_a_packet(
    entry: &McpSyncEntry,
    values: &BTreeMap<String, String>,
) -> Result<bool, SyncError> {
    let body = serde_json::to_vec(&PacketBody {
        version: entry.version.clone(),
        edit_id: entry.edit_id.clone(),
        values: values.clone(),
    })?;
    Ok(body.len() <= seal::MAX_PLAINTEXT)
}

/// The associated data of `sender`'s confirmation statement to `recipient`.
fn statement_context<'a>(user_id: &'a str, sender: &'a str, recipient: &'a str) -> SealContext<'a> {
    SealContext {
        purpose: Purpose::Confirmation,
        user_id,
        server_id: recipient,
        revision: 0,
        version: "",
        edit_id: "",
        sender_device_id: sender,
        recipient_device_id: recipient,
    }
}

/// How many synced servers wait for their secrets: pending definitions, not
/// pending removals.
fn waiting_count(pending: &BTreeMap<String, McpSyncEntry>) -> u32 {
    pending.values().filter(|entry| !entry.deleted).count() as u32
}

fn off(before: &McpSyncStatus) -> McpSyncStatus {
    McpSyncStatus {
        state: McpSyncState::Off,
        message: None,
        ..before.clone()
    }
}

fn signed_out(before: &McpSyncStatus) -> McpSyncStatus {
    McpSyncStatus {
        state: McpSyncState::SignedOut,
        message: None,
        ..before.clone()
    }
}

fn failed(before: &McpSyncStatus, error: &SyncError) -> McpSyncStatus {
    McpSyncStatus {
        // A rein-connect without the MCP routes is not offline: it needs the
        // update, and the page says so (ADR-136).
        state: if matches!(error, SyncError::Unsupported) {
            McpSyncState::NeedsUpdate
        } else {
            McpSyncState::Offline
        },
        message: Some(error.to_string()),
        ..before.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, key: u8) -> SyncDevice {
        SyncDevice {
            device_id: id.into(),
            name: id.into(),
            noise_public: [key; seal::KEY_LEN],
        }
    }

    fn key_of(key: u8) -> String {
        URL_SAFE_NO_PAD.encode([key; seal::KEY_LEN])
    }

    fn listed(devices: &[(&str, u8)]) -> BTreeMap<String, SyncDevice> {
        devices
            .iter()
            .map(|(id, key)| ((*id).to_owned(), device(id, *key)))
            .collect()
    }

    fn decided(id: &str, key: u8, level: TrustLevel) -> (String, Trust) {
        (
            id.to_owned(),
            Trust {
                device_id: id.into(),
                key: key_of(key),
                level,
                told: None,
            },
        )
    }

    fn confirmer(id: &str, key: u8, named: u8) -> Confirmer {
        Confirmer {
            device_id: id.into(),
            key: key_of(key),
            named: key_of(named),
        }
    }

    /// Review round 4: with more unanswered edits than one pull may ask
    /// about, successive pulls move on and wrap round, so every edit is
    /// asked about; none is left out for good.
    /// Review round 6 (GPT P1 sync.rs:469): every push fits, however many
    /// machines one server is sealed to and however many statements go out:
    /// the definition goes first, its packets in the pushes after it.
    #[test]
    fn every_push_fits_however_many_machines_a_server_is_sealed_to() {
        let entry = McpSyncEntry {
            server_id: "srv".into(),
            name: String::new(),
            revision: 2,
            version: version_of("srv", None),
            edit_id: "edit".into(),
            definition: None,
            deleted: true,
            updated_at: Utc::now(),
            updated_by: None,
        };
        let sealed = "A".repeat(seal::MAX_PLAINTEXT + 4096);
        let packets: Vec<McpSealedPacket> = (0..100)
            .map(|n| McpSealedPacket {
                server_id: "srv".into(),
                revision: 2,
                version: entry.version.clone(),
                edit_id: "edit".into(),
                recipient_device_id: format!("dev-{n:03}"),
                recipient_key: None,
                sender_device_id: String::new(),
                sender_key: None,
                sealed: sealed.clone(),
            })
            .collect();
        let statements = rein_protocol::mcp_sync::MAX_CONFIRMATIONS + 500;
        let confirmations: Vec<McpSealedConfirmation> = (0..statements)
            .map(|n| McpSealedConfirmation {
                recipient_device_id: format!("dev-{n:04}"),
                sender_device_id: String::new(),
                sealed: "B".repeat(200),
            })
            .collect();
        let told: Vec<(String, String)> = (0..statements)
            .map(|n| (format!("dev-{n:04}"), "key".to_owned()))
            .collect();
        let out = batches(
            std::slice::from_ref(&entry),
            packets,
            &BTreeSet::new(),
            confirmations,
            told,
        )
        .unwrap();
        assert!(out.len() > 2, "{} pushes", out.len());
        for batch in &out {
            let body = serde_json::to_vec(&batch.push).unwrap().len();
            assert!(body <= MAX_PUSH_BYTES, "a push of {body} bytes");
            assert!(batch.push.confirmations.len() <= rein_protocol::mcp_sync::MAX_CONFIRMATIONS);
            let said: Vec<&str> = batch
                .push
                .confirmations
                .iter()
                .map(|confirmation| confirmation.recipient_device_id.as_str())
                .collect();
            let marked: Vec<&str> = batch
                .told
                .iter()
                .map(|(device, _)| device.as_str())
                .collect();
            assert_eq!(said, marked, "told with the push that carries it");
        }
        let with_entry = out
            .iter()
            .position(|batch| !batch.push.entries.is_empty())
            .unwrap();
        let first_packet = out
            .iter()
            .position(|batch| !batch.push.packets.is_empty())
            .unwrap();
        assert!(with_entry <= first_packet, "the definition goes first");
        let count = |of: fn(&Batch) -> usize| out.iter().map(of).sum::<usize>();
        assert_eq!(count(|batch| batch.push.packets.len()), 100);
        assert_eq!(count(|batch| batch.push.entries.len()), 1);
        assert_eq!(count(|batch| batch.push.confirmations.len()), statements);
    }

    #[test]
    fn every_unanswered_edit_is_asked_about_in_turn() {
        let all: Vec<McpEditQuery> = (0..3 * MAX_EDIT_QUERIES + 500)
            .map(|n| McpEditQuery {
                server_id: format!("srv_{n:05}"),
                edit_id: format!("edit_{n}"),
            })
            .collect();
        let mut after: Option<String> = None;
        let mut asked = BTreeSet::new();
        for _ in 0..4 {
            let window = ask_window(all.clone(), after.as_deref());
            assert_eq!(window.len(), MAX_EDIT_QUERIES);
            after = window.last().map(|query| query.server_id.clone());
            asked.extend(window);
        }
        assert_eq!(asked.len(), all.len(), "every edit asked within four pulls");
        // Few enough: all of them, every time.
        let few = all[..3].to_vec();
        let mut window = ask_window(few.clone(), Some("srv_00001"));
        window.sort();
        assert_eq!(window, few);
    }

    #[test]
    fn a_relay_without_mcp_sync_needs_the_update_rather_than_being_offline() {
        let before = McpSyncStatus::idle();
        assert_eq!(
            failed(&before, &SyncError::Unsupported).state,
            McpSyncState::NeedsUpdate
        );
        assert_eq!(
            failed(&before, &SyncError::Failed("timed out".into())).state,
            McpSyncState::Offline
        );
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    /// ADR-136, trust rule (review round 7): nothing is trusted that the
    /// person did not confirm here. A machine saying it confirmed this one,
    /// first or not, on a new machine or an old one, is recorded and asked
    /// about, and trusted in no way.
    #[test]
    fn only_what_was_confirmed_here_is_trusted() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3)]);
        let view = derive_trust("me", &key_of(1), &listed, &BTreeMap::new(), &[]);
        assert_eq!(view, TrustView::default());
        // A said it confirmed this brand-new machine, and was the first to:
        // known to have confirmed it, neither sent to nor heard from.
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed,
            &BTreeMap::new(),
            &[confirmer("a", 2, 1)],
        );
        assert_eq!(view.confirmed_me, set(&["a"]));
        assert!(view.trusted.is_empty());
        // Confirmed here: sent to and heard from.
        let trusts: BTreeMap<_, _> = [decided("b", 3, TrustLevel::Confirmed)]
            .into_iter()
            .collect();
        let view = derive_trust("me", &key_of(1), &listed, &trusts, &[]);
        assert_eq!(view.trusted, set(&["b"]));
        assert!(
            view.confirmed_me.is_empty(),
            "confirming B is not B confirming this one"
        );
        // Both sides.
        let view = derive_trust("me", &key_of(1), &listed, &trusts, &[confirmer("b", 3, 1)]);
        assert_eq!(view.trusted, set(&["b"]));
        assert_eq!(view.confirmed_me, set(&["b"]));
    }

    #[test]
    fn a_changed_key_or_a_decline_here_blocks_the_device() {
        let trusts: BTreeMap<_, _> = [
            decided("a", 2, TrustLevel::Confirmed),
            decided("b", 3, TrustLevel::Declined),
        ]
        .into_iter()
        .collect();
        // rein-connect now lists another key for A, and A says it confirmed
        // this machine with it: asked about again, trusted in no way. B is
        // declined whatever key it shows, and not asked about.
        let swapped = listed(&[("me", 1), ("a", 7), ("b", 8)]);
        let view = derive_trust(
            "me",
            &key_of(1),
            &swapped,
            &trusts,
            &[confirmer("a", 7, 1), confirmer("b", 8, 1)],
        );
        assert!(view.trusted.is_empty());
        assert_eq!(view.rekeyed, set(&["a"]));
        assert_eq!(view.confirmed_me, set(&["a"]));
        assert_eq!(view.declined, set(&["b"]));
        // A statement made with a key rein-connect no longer lists, or about
        // a key this machine no longer has, says nothing.
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed(&[("me", 1), ("c", 9), ("d", 5)]),
            &BTreeMap::new(),
            &[confirmer("c", 4, 1), confirmer("d", 5, 6)],
        );
        assert!(view.confirmed_me.is_empty());
    }

    /// What waiting servers wait on names the action that helps (review
    /// round 7, DeepSeek P2): accept a machine here, a machine to come
    /// online, or this computer to be accepted on another.
    #[test]
    fn a_wait_names_what_helps() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3), ("c", 4)]);
        let trusts: BTreeMap<_, _> = [
            decided("a", 2, TrustLevel::Confirmed),
            decided("c", 4, TrustLevel::Confirmed),
        ]
        .into();
        let peers = Peers {
            trust: derive_trust(
                "me",
                &key_of(1),
                &listed,
                &trusts,
                &[confirmer("a", 2, 1), confirmer("b", 3, 1)],
            ),
            listed,
        };
        let waits = waits_of(&peers);
        assert!(!waits.awaiting);
        assert_eq!(waits.waiting_on, vec!["a".to_owned()]);
        assert_eq!(waits.accept_here, vec!["b".to_owned()]);
        assert_eq!(waits.confirm_on, vec!["c".to_owned()]);
        let peers = Peers {
            trust: TrustView::default(),
            listed: peers.listed,
        };
        assert!(waits_of(&peers).awaiting);
    }

    /// Review round 8 (GPT P2 McpSync.tsx:278): a waiting server names the
    /// computers that hold the very revision it waits for, by what each
    /// lacks, not the account's machines at large. Here A is confirmed both
    /// ways but lacks revision 2; B holds it and has not confirmed this
    /// computer: what helps is accepting this computer on B.
    #[test]
    fn a_waiting_server_names_who_holds_its_revision() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3), ("c", 4), ("x", 5)]);
        let trusts: BTreeMap<_, _> = [
            decided("a", 2, TrustLevel::Confirmed),
            decided("b", 3, TrustLevel::Confirmed),
            decided("x", 5, TrustLevel::Declined),
        ]
        .into();
        let peers = Peers {
            trust: derive_trust(
                "me",
                &key_of(1),
                &listed,
                &trusts,
                &[confirmer("a", 2, 1), confirmer("c", 4, 1)],
            ),
            listed,
        };
        let entry = |server: &str, revision| McpSyncEntry {
            server_id: server.into(),
            name: server.into(),
            revision,
            version: "v".into(),
            edit_id: format!("edit-{revision}"),
            definition: None,
            deleted: false,
            updated_at: Utc::now(),
            updated_by: Some("b".into()),
        };
        let need = |server: &str, revision, recipient: &str| McpPacketNeed {
            server_id: server.into(),
            revision,
            version: "v".into(),
            edit_id: format!("edit-{revision}"),
            recipient_device_id: recipient.into(),
            opens_yours: true,
        };
        let pending: BTreeMap<_, _> = [
            ("s".to_owned(), entry("s", 2)),
            ("t".to_owned(), entry("t", 1)),
        ]
        .into();
        let needs = [
            need("s", 2, "me"),
            need("s", 2, "a"),
            need("s", 2, "c"),
            // A holds revision 1 of t, which is not what s waits for.
            need("t", 1, "me"),
            need("t", 1, "a"),
            need("t", 1, "b"),
            need("t", 1, "c"),
            need("t", 1, "x"),
        ];
        let waits = server_waits_of("me", &peers, &pending, &needs);
        assert_eq!(
            waits.get("s"),
            Some(&McpServerWait {
                accept_here: Vec::new(),
                confirm_on: vec!["b".to_owned()],
                waiting_on: Vec::new(),
            }),
            "B holds it; x (declined) is left out"
        );
        assert_eq!(waits.get("t"), None, "nobody holds it");
        // A and C have a packet for revision 2 too, but only its writer B
        // is known to hold it applied: they are not named (review round 9).
        let waits = server_waits_of("me", &peers, &pending, &needs[..1]);
        assert_eq!(
            waits.get("s"),
            Some(&McpServerWait {
                accept_here: Vec::new(),
                confirm_on: vec!["b".to_owned()],
                waiting_on: Vec::new(),
            })
        );
    }

    #[test]
    fn a_device_waiting_for_approval_is_not_a_machine_to_sync_with() {
        let device = |id: &str, kind| rein_protocol::ConnectDevice {
            id: id.into(),
            kind,
            name: id.into(),
            machine_id: None,
            proof_public_key: String::new(),
            noise_static_public_key: Some(key_of(5)),
            platform: None,
            created_at: Utc::now(),
            last_seen: None,
            revoked_at: None,
            scopes: Vec::new(),
            account_trusted: false,
            link_expires_at: None,
            host_machine_id: None,
        };
        let me = rein_protocol::ConnectMeResponse {
            user: rein_protocol::ConnectUser {
                id: "user".into(),
                email: None,
                display_name: None,
                avatar_url: None,
            },
            devices: vec![
                device("approved", rein_protocol::ConnectDeviceKind::Daemon),
                device("waiting", rein_protocol::ConnectDeviceKind::Daemon),
                device("phone", rein_protocol::ConnectDeviceKind::Mobile),
            ],
            waiting: Vec::new(),
            pending_approval: vec!["waiting".into()],
            require_device_approval: true,
            library_sync: Some(true),
            library_sync_revision: Some(1),
        };
        let ids: Vec<String> = sync_devices(me)
            .into_iter()
            .map(|device| device.device_id)
            .collect();
        assert_eq!(ids, vec!["approved".to_owned()]);
    }
}
