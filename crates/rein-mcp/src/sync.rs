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
//! 4. A machine seals only to machines the person confirmed on it (comparing
//!    a key fingerprint) or that such a machine vouched for, and opens
//!    packets, removals and statements only from machines it hears from
//!    (`derive_trust`); never because rein-connect lists a key.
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
    McpServerStatusKind, McpServerSync, McpServerView, McpSyncConflict, McpSyncConflictKind,
    McpSyncDefinition, McpSyncEntry, McpSyncMachine, McpSyncPull, McpSyncPullResponse, McpSyncPush,
    McpSyncPushResponse, McpSyncRefusal, McpSyncResolution, McpSyncState, McpSyncStatus,
    McpTransportView,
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
    Commit, ConflictRow, Heard, Link, Meta, SyncStore, Trust, TrustLevel, new_edit,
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

/// The plaintext of a confirmation statement: "I confirmed `subject`'s
/// `key`", or with `receive_only`, "I hear from it" (it is my first
/// confirmer, or vouched for by one), which never makes it a machine to
/// send to.
///
/// It names the chain it rests on: the machines between the sender's own
/// decision and the subject, each with its key ([`Link`]). The recipient
/// counts it only while every one of them is still an approved machine with
/// that key that it has not declined (review round 3), so revoking a machine
/// ends every trust that came only through it, on every machine. With
/// `withdrawn` it takes back what the sender said about the subject before.
///
/// `seq` orders what one sender says about one subject (review round 4): it
/// is in the body and in the associated data, and a recipient keeps only the
/// newest per (sender, subject), so a statement rein-connect serves again
/// after a newer one (a vouch after its withdrawal) changes nothing.
#[derive(Serialize, Deserialize)]
struct StatementBody {
    #[serde(default)]
    seq: i64,
    subject: String,
    key: String,
    #[serde(default)]
    receive_only: bool,
    #[serde(default)]
    chain: Vec<Link>,
    #[serde(default)]
    withdrawn: bool,
}

/// What `mcp_sync_said` records for a statement taken back.
const WITHDRAWN: &str = "withdrawn";

/// The longest chain a statement carries: trust that passed through more
/// machines than this is not passed on.
const MAX_CHAIN: usize = 16;

/// The account's machines as this one sees them for one sync: each
/// approved daemon rein-connect lists, and how far this machine trusts the
/// key it is listed with (ADR-136).
#[derive(Clone, Default)]
struct Peers {
    listed: BTreeMap<String, SyncDevice>,
    trust: BTreeMap<String, TrustLevel>,
    /// The chain each trusted machine's trust rests on ([`TrustView`]).
    chains: BTreeMap<String, Vec<Link>>,
    /// A machine this one trusts confirmed this machine ([`TrustView`]).
    confirmed_me: bool,
}

impl Peers {
    fn level(&self, device_id: &str) -> Option<TrustLevel> {
        self.trust.get(device_id).copied()
    }

    /// Secrets may be sealed to it.
    fn sends(&self, device_id: &str) -> bool {
        self.level(device_id).is_some_and(TrustLevel::sends)
    }

    /// Its packets and statements are opened.
    fn receives(&self, device_id: &str) -> bool {
        self.level(device_id).is_some_and(TrustLevel::receives)
    }
}

/// What a sync read before it went to the network.
struct Prepared {
    account: SyncAccount,
    entries: Vec<McpSyncEntry>,
    packets: Vec<McpSealedPacket>,
    /// The needs this push seals for.
    sealed_needs: BTreeSet<NeedKey>,
    /// Statements for the others, recorded as said before the push; and
    /// each one's (recipient, subject, seq), marked landed when the push is
    /// answered.
    confirmations: Vec<McpSealedConfirmation>,
    said: Vec<(String, String, i64)>,
    /// The `changed` counter of every pushed server at the snapshot.
    changed: BTreeMap<String, i64>,
    cursor: Option<String>,
    waiting: Vec<String>,
    /// Edits pushed earlier whose answer never came, of servers changed or
    /// removed here since: the pull asks rein-connect what it decided.
    asked: Vec<McpEditQuery>,
    peers: Peers,
}

/// What came back.
struct Exchanged {
    push: Option<McpSyncPushResponse>,
    pull: Option<McpSyncPullResponse>,
    /// What stopped the pull after the relay took the push.
    pull_stopped: Option<SyncError>,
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
    /// Machines that need secrets this one holds and that the person has
    /// not confirmed here, as the last pull showed.
    asks: Mutex<Vec<McpSyncMachine>>,
    /// Servers here wait for secrets and no machine has confirmed this one.
    awaiting: std::sync::atomic::AtomicBool,
    /// Servers held back from the push because one of their values is
    /// missing here or they do not fit a packet: shown, never retried on
    /// their own (ADR-136 rule 8).
    held_back: Mutex<BTreeSet<String>>,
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
            awaiting: std::sync::atomic::AtomicBool::new(false),
            held_back: Mutex::new(BTreeSet::new()),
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
        if let Some(push) = &exchanged.push {
            self.record_push(&prepared, push).await?;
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
        let view = derive_trust(
            &account.device_id,
            &self.my_key(),
            &peers.listed,
            &self.store.trusts().await?,
            &self.store.heard().await?,
        );
        peers.trust = view.levels;
        peers.chains = view.chains;
        peers.confirmed_me = view.confirmed_me;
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

    /// Opens the confirmation statements addressed to this machine, keeps
    /// them, and works out again whom this machine trusts. A statement is
    /// kept whoever sealed it (a listed machine, opened with its listed
    /// key); it counts only while its sender is trusted with that key
    /// ([`derive_trust`]), so a statement that arrives before its sender is
    /// trusted counts from when it is.
    ///
    /// The one exception is the bootstrap: while this machine has no root
    /// at all (the person decided nothing here and no machine was taken as
    /// its first confirmer yet), the first direct statement naming this
    /// machine's own key (its sender confirmed it, no chain) makes its
    /// sender the bootstrap identity, heard from and never sent to. That is recorded once; any later machine naming this one
    /// counts for nothing unless the chain already trusts it.
    async fn take_statements(
        &self,
        prepared: &Prepared,
        statements: &[McpSealedConfirmation],
    ) -> Result<Peers, SyncError> {
        let me = &prepared.account.device_id;
        let my_key = self.my_key();
        for statement in statements {
            if statement.recipient_device_id != *me {
                continue;
            }
            let Some(sender) = prepared.peers.listed.get(&statement.sender_device_id) else {
                continue;
            };
            let Some((seq, sealed)) =
                URL_SAFE_NO_PAD
                    .decode(&statement.sealed)
                    .ok()
                    .and_then(|framed| {
                        let (seq, sealed) = framed.split_at_checked(8)?;
                        Some((i64::from_be_bytes(seq.try_into().ok()?), sealed.to_vec()))
                    })
            else {
                continue;
            };
            let context = statement_context(
                &prepared.account.user_id,
                &statement.subject_device_id,
                &statement.sender_device_id,
                me,
                seq,
            );
            let Ok(plaintext) =
                seal::open(&self.noise_secret, &sender.noise_public, &context, &sealed)
            else {
                tracing::warn!(sender = %statement.sender_device_id, "an MCP confirmation did not open");
                continue;
            };
            let Ok(body) = serde_json::from_slice::<StatementBody>(&plaintext) else {
                continue;
            };
            if body.subject != statement.subject_device_id || body.seq != seq {
                continue;
            }
            let sender_key = URL_SAFE_NO_PAD.encode(sender.noise_public);
            // Only the newest statement of this sender's about this subject
            // counts; an older one served again changes nothing, a
            // withdrawal included (review round 4).
            let newest = self
                .store
                .put_heard(
                    &Heard {
                        sender: statement.sender_device_id.clone(),
                        sender_key: sender_key.clone(),
                        subject: body.subject.clone(),
                        key: body.key.clone(),
                        receive_only: body.receive_only,
                        chain: body.chain.clone(),
                    },
                    seq,
                    body.withdrawn,
                )
                .await?;
            if !newest || body.withdrawn {
                continue;
            }
            // Only a direct confirmation (its sender confirmed this machine
            // itself, chain length 0) can be the bootstrap: a vouch passed on
            // rests on machines this one cannot check yet (review round 4).
            if body.subject == *me
                && body.key == my_key
                && !body.receive_only
                && body.chain.is_empty()
                && statement.sender_device_id != *me
                && self
                    .store
                    .put_bootstrap(&Trust {
                        device_id: statement.sender_device_id.clone(),
                        key: sender_key.clone(),
                        level: TrustLevel::Confirmer,
                        via: None,
                    })
                    .await?
            {
                tracing::info!(
                    sender = %statement.sender_device_id,
                    "this machine's first confirmer for MCP secrets"
                );
            }
        }
        let mut peers = prepared.peers.clone();
        let view = derive_trust(
            me,
            &my_key,
            &peers.listed,
            &self.store.trusts().await?,
            &self.store.heard().await?,
        );
        peers.trust = view.levels;
        peers.chains = view.chains;
        peers.confirmed_me = view.confirmed_me;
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
                    via: None,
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
        let mut held_back = BTreeSet::new();
        let mut sealed_needs = BTreeSet::new();
        // Sealed only to machines the person confirmed here, or that one of
        // those vouched for (ADR-136): never to a key rein-connect merely
        // lists.
        let recipients: Vec<&SyncDevice> = peers
            .listed
            .values()
            .filter(|device| {
                device.device_id != account.device_id && peers.sends(&device.device_id)
            })
            .collect();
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
                held_back.insert(record.id.clone());
                continue;
            };
            // Checked even when nobody is confirmed yet: a server that could
            // never be sealed must not go out now and strand every machine
            // confirmed later.
            if !fits_a_packet(&entry, &values)? {
                tracing::warn!(server = %record.name, "an MCP server's values are too large to seal; it does not sync");
                held_back.insert(record.id.clone());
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
                    held_back.insert(record.id.clone());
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
            if !peers.sends(&device.device_id) {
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
                    held_back.insert(need.server_id.clone());
                }
            }
        }
        *self
            .held_back
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = held_back;
        // Tell every machine this one trusts at all (sends to, or only hears
        // from) whom it sends to, the recipient itself included, once per
        // session and key. A statement carries no secret and grants its
        // recipient nothing from this machine; it lets a machine this one
        // only hears from (its first confirmer, say) learn whom this one
        // confirmed, and so confirmations travel along receive-only links
        // too. The recipient counts it only if it already trusts this
        // machine ([`derive_trust`]).
        let said = self.store.said().await?;
        let mut confirmations = Vec::new();
        let mut saying = Vec::new();
        let told: Vec<&SyncDevice> = peers
            .listed
            .values()
            .filter(|device| {
                device.device_id != account.device_id && peers.receives(&device.device_id)
            })
            .collect();
        let mut telling = BTreeSet::new();
        for recipient in &told {
            for subject in &told {
                // What this machine only hears from it passes on as such, and
                // only to machines it sends to: they get what it applied from
                // there anyway, re-sealed, so hearing from that source widens
                // nothing. Telling a machine this one hears from it says
                // nothing it needs.
                let receive_only = !peers.sends(&subject.device_id);
                if receive_only
                    && (subject.device_id == recipient.device_id
                        || !peers.sends(&recipient.device_id))
                {
                    continue;
                }
                // The chain this machine's trust in the subject rests on, as
                // the recipient must find it live (review round 3).
                let chain = peers
                    .chains
                    .get(&subject.device_id)
                    .cloned()
                    .unwrap_or_default();
                if chain.len() > MAX_CHAIN {
                    continue;
                }
                let pair = (recipient.device_id.clone(), subject.device_id.clone());
                telling.insert(pair.clone());
                let key = URL_SAFE_NO_PAD.encode(subject.noise_public);
                let said_as = serde_json::to_string(&(&key, receive_only, &chain))?;
                if said
                    .get(&pair)
                    .is_some_and(|said| said.said_as == said_as && said.landed)
                {
                    continue;
                }
                let seq = self.store.next_statement_seq().await?;
                confirmations.push(self.seal_statement(
                    &account,
                    recipient,
                    subject,
                    StatementBody {
                        seq,
                        subject: subject.device_id.clone(),
                        key,
                        receive_only,
                        chain,
                        withdrawn: false,
                    },
                )?);
                saying.push((pair.0, pair.1, said_as, seq));
            }
        }
        // What this machine said before and no longer stands behind (the
        // person declined the subject here, or the chain it came through
        // broke) is taken back from every machine it still tells. That
        // includes a statement whose push answer never came: it may have
        // landed. Taking back one that never did changes nothing there.
        for ((recipient, subject), said) in &said {
            let pair = (recipient.clone(), subject.clone());
            if telling.contains(&pair) || (said.said_as == WITHDRAWN && said.landed) {
                continue;
            }
            let (Some(recipient), Some(subject)) = (
                told.iter().find(|device| device.device_id == *recipient),
                peers.listed.get(subject),
            ) else {
                continue;
            };
            let seq = self.store.next_statement_seq().await?;
            confirmations.push(self.seal_statement(
                &account,
                recipient,
                subject,
                StatementBody {
                    seq,
                    subject: subject.device_id.clone(),
                    key: URL_SAFE_NO_PAD.encode(subject.noise_public),
                    receive_only: false,
                    chain: Vec::new(),
                    withdrawn: true,
                },
            )?);
            saying.push((pair.0, pair.1, WITHDRAWN.to_owned(), seq));
        }
        // Everything about to be said is recorded before it goes out, like
        // an edit (rule 5): if the answer is lost, this machine still knows
        // it may have said it, and takes it back when it no longer stands
        // behind it (review round 4).
        self.store.put_said(&saying).await?;
        let saying = saying
            .into_iter()
            .map(|(recipient, subject, _, seq)| (recipient, subject, seq))
            .collect();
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
        Ok(Prepared {
            account,
            entries,
            packets,
            sealed_needs,
            confirmations,
            said: saying,
            changed,
            cursor: self.store.cursor().await?,
            waiting: self.store.pending().await?.into_keys().collect(),
            asked,
            peers,
        })
    }

    /// A statement about `subject` ("I confirmed its key", "I hear from
    /// it", or "I take that back"), sealed to `recipient`: its sequence
    /// (8 bytes, big-endian, also in the associated data and the body), then
    /// the seal.
    fn seal_statement(
        &self,
        account: &SyncAccount,
        recipient: &SyncDevice,
        subject: &SyncDevice,
        body: StatementBody,
    ) -> Result<McpSealedConfirmation, SyncError> {
        let seq = body.seq;
        let body = serde_json::to_vec(&body)?;
        let context = statement_context(
            &account.user_id,
            &subject.device_id,
            &account.device_id,
            &recipient.device_id,
            seq,
        );
        let sealed = seal::seal(&self.noise_secret, &recipient.noise_public, &context, &body)
            .map_err(|error| SyncError::Local(error.to_string()))?;
        let mut framed = seq.to_be_bytes().to_vec();
        framed.extend_from_slice(&sealed);
        Ok(McpSealedConfirmation {
            subject_device_id: subject.device_id.clone(),
            recipient_device_id: recipient.device_id.clone(),
            sender_device_id: account.device_id.clone(),
            sealed: URL_SAFE_NO_PAD.encode(framed),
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
            sender_device_id: account.device_id.clone(),
            sealed: URL_SAFE_NO_PAD.encode(sealed),
        })
    }

    /// Records what rein-connect did with the push.
    async fn record_push(
        &self,
        prepared: &Prepared,
        push: &McpSyncPushResponse,
    ) -> Result<(), SyncError> {
        self.store.said_landed(&prepared.said).await?;
        self.sealed_needs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(prepared.sealed_needs.iter().cloned());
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
            // Answered: the push's outcome is known now.
            let meta = Meta {
                pushed_edit: None,
                ..meta
            };
            self.store.put_meta(&meta).await?;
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
                continue;
            }
            if moved_on {
                // Refused, and the person changed (or removed) it since: the
                // next push carries that, and is decided then. Nothing is
                // joined, held or kept as a conflict for a server that is no
                // longer what was pushed.
                continue;
            }
            match ack.refusal {
                Some(McpSyncRefusal::NameTaken) => self.name_taken(entry, ack, &meta).await?,
                // Another machine changed it first: theirs is in use, this
                // machine's change is kept for the person to restore.
                _ => {
                    if !entry.deleted {
                        self.keep_as_conflict(&entry.server_id).await?;
                    }
                    self.store
                        .put_meta(&Meta {
                            changed: 0,
                            local_edit: None,
                            deleted: false,
                            ..meta
                        })
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Keeps this machine's version of a server (and its values, under the
    /// conflict's own secret ids) for the person to restore.
    async fn keep_as_conflict(&self, server_id: &str) -> Result<(), SyncError> {
        let Some(record) = self
            .hub
            .registry()
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == server_id)
        else {
            return Ok(());
        };
        let downloaded = self
            .store
            .meta(server_id)
            .await?
            .is_some_and(|meta| meta.downloaded);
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
            .put_conflict(&ConflictRow {
                id,
                server_id: server_id.to_owned(),
                kind: McpSyncConflictKind::ChangedElsewhere,
                record: kept,
                other_server_id: None,
                created_at: Utc::now(),
                downloaded,
            })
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
            return Ok(());
        };
        self.store
            .put_meta(&Meta {
                held: true,
                ..meta.clone()
            })
            .await?;
        self.store
            .put_conflict(&ConflictRow {
                id: format!("name_{}", record.id),
                server_id: record.id.clone(),
                kind: McpSyncConflictKind::SameName,
                record,
                other_server_id: (!other.is_empty()).then_some(other),
                created_at: Utc::now(),
                downloaded: meta.downloaded,
            })
            .await?;
        Ok(())
    }

    /// Writes `record` with its `values`, as sync's every write of a server
    /// does (applying another machine's change, a join, a conflict settled):
    ///
    /// 1. the values go to the secret store;
    /// 2. one transaction writes the registry row (in place of
    ///    `commit.replaces`, moving its share grants) and every sync row
    ///    change that goes with it: provenance, revision and edit, the rows,
    ///    pending entries and conflicts it settles (ADR-136 rules 1 and 4);
    /// 3. the values `previous` named that `record` does not are deleted and
    ///    the server (re)starts.
    ///
    /// A replace is journalled before step 1, so a crash anywhere leaves one
    /// side whole: before the transaction the original stays and the values
    /// written ahead go, after it the new one stays with everything it
    /// settled and the old values go ([`Self::recover`]).
    async fn apply_record(
        &self,
        previous: Option<&ServerRecord>,
        record: &ServerRecord,
        values: &BTreeMap<String, String>,
        commit: Commit,
    ) -> Result<(), HubError> {
        let journalled = match (previous, commit.replaces.as_deref()) {
            (Some(old), Some(replaces)) if old.id == replaces => Some(old),
            _ => None,
        };
        if let Some(old) = journalled {
            self.store.put_replace(old, record).await?;
        }
        self.hub.stage_synced(record, values)?;
        self.store.commit_record(record, &commit).await?;
        if self
            .crash_after_commit
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(HubError::Invalid(
                "simulated crash after the registry commit".into(),
            ));
        }
        self.hub.synced_committed(previous, record).await?;
        if let Some(old) = journalled {
            self.store.remove_replace(&old.id).await?;
        }
        Ok(())
    }

    /// Tests: the next registry commit of a sync write is followed by a
    /// simulated crash, before anything after it runs. Reopening sync over
    /// the same database then plays the next start.
    #[doc(hidden)]
    pub fn crash_after_next_commit(&self) {
        self.crash_after_commit
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Finishes or undoes replaces a crash interrupted: when the new row is
    /// in the registry (its sync rows, provenance and settled conflicts
    /// committed with it) the old server's leftover values go; otherwise the
    /// new one's values written ahead go and the old server stays as it
    /// was. The caller holds the edit lock.
    async fn recover(&self) -> Result<(), SyncError> {
        let records = self.hub.registry().list().await?;
        for (old, new) in self.store.replaces().await? {
            if records.iter().any(|record| record.id == new.id) {
                self.hub.forget_values(&old, &new.transport)?;
            } else {
                self.hub.forget_values(&new, &old.transport)?;
            }
            self.store.remove_replace(&old.id).await?;
        }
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
            // Only from a machine this one hears from: one the person
            // confirmed here, one that confirmed this machine, or one such a
            // machine vouched for. A key rein-connect merely lists is not
            // enough to make this machine run anything.
            if !peers.receives(&packet.sender_device_id) {
                continue;
            }
            let Some(sender) = peers.listed.get(&packet.sender_device_id) else {
                continue;
            };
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
                    let here = records.iter().any(|record| record.id == server_id);
                    if !here && meta.is_none() {
                        // Nothing of it here: nothing to remove or record.
                        self.store.remove_pending(&server_id).await?;
                        continue;
                    }
                    // A removal deletes nothing until a machine of the
                    // account sealed it for this one (ADR-136 rule 3): one
                    // rein-connect wrote on its own stays pending, and the
                    // server keeps running.
                    let authentic = opened.get(&server_id).is_some_and(|packet| {
                        packet.revision == entry.revision
                            && packet.version == entry.version
                            && packet.edit_id == entry.edit_id
                    });
                    if !authentic || entry.version != version_of(&server_id, None) {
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
                || !peers.sends(&need.recipient_device_id)
                || held_back.contains(&need.server_id)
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

    /// Works out which machines to ask the person about: each that needs a
    /// server this machine holds (unchanged, values here) and that the
    /// person has neither confirmed nor declined here. Also whether this
    /// machine waits for a confirmation itself.
    async fn ask_about(
        &self,
        prepared: &Prepared,
        peers: &Peers,
        needs: &[McpPacketNeed],
    ) -> Result<(), SyncError> {
        let metas = self.store.metas().await?;
        let records = self.hub.registry().list().await?;
        let mut asks: BTreeMap<String, McpSyncMachine> = BTreeMap::new();
        for need in needs {
            if need.recipient_device_id == prepared.account.device_id
                || asks.contains_key(&need.recipient_device_id)
            {
                continue;
            }
            let Some(device) = peers.listed.get(&need.recipient_device_id) else {
                continue;
            };
            if peers.sends(&device.device_id)
                || peers.level(&device.device_id) == Some(TrustLevel::Declined)
            {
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
            asks.insert(
                device.device_id.clone(),
                McpSyncMachine {
                    device_id: device.device_id.clone(),
                    name: device.name.clone(),
                    fingerprint: rein_protocol::mcp_sync::fingerprint(&device.noise_public),
                },
            );
        }
        *self
            .asks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = asks.into_values().collect();
        // Only another machine saying it confirmed this one ends the wait: a
        // machine the person confirmed here sends nothing to this one for
        // that alone.
        let waiting = waiting_count(&self.store.pending().await?) > 0;
        self.awaiting.store(
            waiting && !peers.confirmed_me,
            std::sync::atomic::Ordering::SeqCst,
        );
        Ok(())
    }

    /// What sync holds in memory that the status shows: this machine's
    /// fingerprint, the machines to ask about, whether it waits to be
    /// confirmed.
    fn decorate(&self, mut status: McpSyncStatus) -> McpSyncStatus {
        status.fingerprint = Some(rein_protocol::mcp_sync::fingerprint(&seal::public_key(
            &self.noise_secret,
        )));
        status.confirm = self
            .asks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        status.awaiting_confirmation =
            status.waiting > 0 && self.awaiting.load(std::sync::atomic::Ordering::SeqCst);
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
                && !held_back.contains(&meta.server_id)
                && unanswered(meta).is_none()
        }) || records
            .iter()
            .any(|record| !metas.contains_key(&record.id) && !held_back.contains(&record.id))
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
        let from = |device: Option<&String>| {
            device
                .filter(|device| me.as_ref() != Some(*device))
                .and_then(|device| names.get(device).cloned())
        };
        for view in views.iter_mut() {
            let meta = metas.get(&view.id);
            let waiting = pending.get(&view.id).is_some_and(|entry| !entry.deleted);
            let held = held_back.contains(&view.id);
            if meta.is_none() && !waiting && !held {
                continue;
            }
            view.sync = Some(McpServerSync {
                from_machine: from(meta.and_then(|meta| meta.from_device.as_ref())),
                waiting,
                held_back: held,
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
                }),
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

/// Step 2, without any lock: only the network. The push goes out when there
/// is something to send, then the pull, each only while the switch has not
/// moved since the read.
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
    let push = if prepared.entries.is_empty()
        && prepared.packets.is_empty()
        && prepared.confirmations.is_empty()
    {
        None
    } else {
        let request = McpSyncPush {
            entries: prepared.entries.clone(),
            packets: prepared.packets.clone(),
            confirmations: prepared.confirmations.clone(),
        };
        go()?;
        Some(api.push(session, request, revision).await?)
    };
    let pull = match go() {
        Ok(()) => {
            api.pull(
                session,
                McpSyncPull {
                    since: prepared.cursor.clone(),
                    waiting: prepared.waiting.clone(),
                    edits: prepared.asked.clone(),
                },
            )
            .await
        }
        Err(stopped) => Err(stopped),
    };
    match pull {
        Ok(pull) => Ok(Exchanged {
            push,
            pull: Some(pull),
            pull_stopped: None,
        }),
        // The relay took the push: it is still recorded.
        Err(stopped) if push.is_some() => Ok(Exchanged {
            push,
            pull: None,
            pull_stopped: Some(stopped),
        }),
        Err(stopped) => Err(stopped),
    }
}

/// Whom this machine trusts, as [`derive_trust`] works it out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrustView {
    /// How far each machine is trusted, by device id.
    pub(crate) levels: BTreeMap<String, TrustLevel>,
    /// The machines each one's trust rests on, between this machine's own
    /// decision and it: empty for a decision made here.
    pub(crate) chains: BTreeMap<String, Vec<Link>>,
    /// A machine this one trusts said it confirmed this machine's own key:
    /// the only thing that ends "confirm this computer on one of your
    /// others".
    pub(crate) confirmed_me: bool,
}

/// Whom this machine trusts, and how far (ADR-136's trust rule), for the
/// machines rein-connect lists now. Trust is a chain from this machine's
/// own decisions (`roots`), never from what rein-connect lists or relays:
///
/// - A root is a decision made here: a machine the person confirmed
///   ([`TrustLevel::Confirmed`]) or declined ([`TrustLevel::Declined`]), or
///   the one bootstrap identity ([`TrustLevel::Confirmer`]), recorded when
///   this machine had no root yet ([`SyncStore::put_bootstrap`]).
/// - Every key must be the one listed. A machine declined here, or whose
///   listed key is not the key decided for it, is blocked by its device id:
///   no statement can bring it back; only the person, here, can.
/// - A statement counts only when it was sealed by a machine already trusted
///   here, with the key it is trusted with. What a machine this one sends to
///   confirmed is sent to and heard from ([`TrustLevel::Vouched`]); what a
///   machine it only hears from vouches for, and what any machine says it
///   only hears from (`receive_only`), is only heard from
///   ([`TrustLevel::VouchedReceive`]).
/// - A statement counts only while every machine of the chain it names
///   ([`Link`]) is listed with the key named and not blocked here; the
///   subject's chain here is the sender's chain, the sender, then the
///   statement's own. So trust that came through a machine ends everywhere
///   when that machine is revoked or changes key (review round 3).
/// - A statement naming this machine's own key adds no one: it only tells
///   this machine that it was confirmed (`confirmed_me`), when its sender is
///   trusted. Its sender becomes trusted only as the bootstrap identity,
///   before any root exists, and that is decided where statements are taken
///   ([`McpSync::take_statements`]), once.
pub(crate) fn derive_trust(
    me: &str,
    my_key: &str,
    listed: &BTreeMap<String, SyncDevice>,
    roots: &BTreeMap<String, Trust>,
    heard: &[Heard],
) -> TrustView {
    let key_of = |device: &str| {
        listed
            .get(device)
            .map(|device| URL_SAFE_NO_PAD.encode(device.noise_public))
    };
    let mut levels = BTreeMap::new();
    let mut chains: BTreeMap<String, Vec<Link>> = BTreeMap::new();
    let mut fixed = BTreeSet::new();
    // Declined here, or listed with another key than the one decided here.
    let mut blocked = BTreeSet::new();
    for (device, trust) in roots {
        if device == me {
            continue;
        }
        if trust.level == TrustLevel::Declined {
            // The person's "no" holds for the device, whatever key it shows.
            levels.insert(device.clone(), TrustLevel::Declined);
            fixed.insert(device.clone());
            blocked.insert(device.clone());
            continue;
        }
        match key_of(device) {
            Some(key) if key == trust.key => {
                levels.insert(device.clone(), trust.level);
                chains.insert(device.clone(), Vec::new());
                if trust.level == TrustLevel::Confirmed {
                    fixed.insert(device.clone());
                }
            }
            Some(_) => {
                tracing::warn!(
                    device = %device,
                    "a machine's key is not the one confirmed for it; MCP secrets are not exchanged with it"
                );
                fixed.insert(device.clone());
                blocked.insert(device.clone());
            }
            None => {}
        }
    }
    // A machine a chain passes through is live: this machine itself, or one
    // rein-connect lists now with that key and that is not blocked here.
    let live = |link: &Link| {
        if link.device == me {
            return link.key == my_key;
        }
        !blocked.contains(&link.device) && key_of(&link.device).as_deref() == Some(&link.key)
    };
    let trusted_sender = |levels: &BTreeMap<String, TrustLevel>, statement: &Heard| {
        let level = levels.get(&statement.sender).copied()?;
        (level.receives()
            && key_of(&statement.sender).as_deref() == Some(statement.sender_key.as_str())
            && statement.chain.iter().all(live))
        .then_some(level)
    };
    loop {
        let mut progress = false;
        for statement in heard {
            if statement.subject == me || statement.sender == me {
                continue;
            }
            let Some(sender) = trusted_sender(&levels, statement) else {
                continue;
            };
            if key_of(&statement.subject).as_deref() != Some(statement.key.as_str())
                || fixed.contains(&statement.subject)
                || statement
                    .chain
                    .iter()
                    .any(|link| link.device == statement.subject)
            {
                continue;
            }
            let level = if sender.sends() && !statement.receive_only {
                TrustLevel::Vouched
            } else {
                TrustLevel::VouchedReceive
            };
            let mut chain = chains.get(&statement.sender).cloned().unwrap_or_default();
            chain.push(Link {
                device: statement.sender.clone(),
                key: statement.sender_key.clone(),
            });
            chain.extend(statement.chain.iter().cloned());
            if chain.len() > MAX_CHAIN {
                continue;
            }
            let better = match levels.get(&statement.subject) {
                None => true,
                Some(held) if *held < level => true,
                Some(held) if *held == level => chains
                    .get(&statement.subject)
                    .is_some_and(|held| held.len() > chain.len()),
                Some(_) => false,
            };
            if better {
                levels.insert(statement.subject.clone(), level);
                chains.insert(statement.subject.clone(), chain);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    let confirmed_me = heard.iter().any(|statement| {
        statement.subject == me
            && statement.key == my_key
            && !statement.receive_only
            && trusted_sender(&levels, statement).is_some()
    });
    TrustView {
        levels,
        chains,
        confirmed_me,
    }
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

/// The associated data of a confirmation statement about `subject`, its
/// sender's `seq`-th.
fn statement_context<'a>(
    user_id: &'a str,
    subject: &'a str,
    sender: &'a str,
    recipient: &'a str,
    seq: i64,
) -> SealContext<'a> {
    SealContext {
        purpose: Purpose::Confirmation,
        user_id,
        server_id: subject,
        revision: seq,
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

    fn root(id: &str, key: u8, level: TrustLevel) -> (String, Trust) {
        (
            id.to_owned(),
            Trust {
                device_id: id.into(),
                key: key_of(key),
                level,
                via: None,
            },
        )
    }

    fn heard(sender: &str, sender_key: u8, subject: &str, key: u8) -> Heard {
        Heard {
            sender: sender.into(),
            sender_key: key_of(sender_key),
            subject: subject.into(),
            key: key_of(key),
            receive_only: false,
            chain: Vec::new(),
        }
    }

    /// Review round 4: with more unanswered edits than one pull may ask
    /// about, successive pulls move on and wrap round, so every edit is
    /// asked about; none is left out for good.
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

    fn levels(
        listed: &BTreeMap<String, SyncDevice>,
        roots: &BTreeMap<String, Trust>,
        heard: &[Heard],
    ) -> BTreeMap<String, TrustLevel> {
        derive_trust("me", &key_of(1), listed, roots, heard).levels
    }

    #[test]
    fn nothing_is_trusted_that_the_person_did_not_confirm_somewhere() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3)]);
        // Listed, but nobody confirmed anyone.
        assert!(levels(&listed, &BTreeMap::new(), &[]).is_empty());
        // A statement from a machine nobody trusts counts for nothing, nor
        // does one naming this machine: only the bootstrap row, recorded
        // once where statements are taken, makes its sender trusted.
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed,
            &BTreeMap::new(),
            &[heard("a", 2, "b", 3), heard("a", 2, "me", 1)],
        );
        assert!(view.levels.is_empty());
        assert!(!view.confirmed_me);
    }

    #[test]
    fn a_bootstrap_confirmer_is_heard_from_and_what_it_vouches_for_too_but_never_sent_to() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3)]);
        let roots: BTreeMap<_, _> = [root("a", 2, TrustLevel::Confirmer)].into_iter().collect();
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed,
            &roots,
            &[heard("a", 2, "me", 1), heard("a", 2, "b", 3)],
        );
        assert_eq!(view.levels.get("a"), Some(&TrustLevel::Confirmer));
        assert_eq!(view.levels.get("b"), Some(&TrustLevel::VouchedReceive));
        assert!(view.levels.values().all(|level| !level.sends()));
        assert!(view.confirmed_me);
        // A statement naming another key for this machine is not a
        // confirmation of it.
        let view = derive_trust("me", &key_of(1), &listed, &roots, &[heard("a", 2, "me", 9)]);
        assert!(!view.confirmed_me);
    }

    #[test]
    fn only_a_trusted_machine_saying_so_means_this_one_was_confirmed() {
        let listed = listed(&[("me", 1), ("a", 2), ("x", 5)]);
        // The person confirmed A here; that alone is not A confirming this
        // machine, and X (trusted by nobody) saying so counts for nothing.
        let roots: BTreeMap<_, _> = [root("a", 2, TrustLevel::Confirmed)].into_iter().collect();
        let view = derive_trust("me", &key_of(1), &listed, &roots, &[heard("x", 5, "me", 1)]);
        assert!(!view.confirmed_me);
        assert!(!view.levels.contains_key("x"));
        let view = derive_trust("me", &key_of(1), &listed, &roots, &[heard("a", 2, "me", 1)]);
        assert!(view.confirmed_me);
    }

    #[test]
    fn what_a_trusted_machine_only_hears_from_is_only_heard_from_here() {
        let listed = listed(&[("me", 1), ("a", 2), ("g", 3)]);
        let roots: BTreeMap<_, _> = [root("a", 2, TrustLevel::Confirmed)].into_iter().collect();
        let heard_only = |sender: &str, sender_key: u8, subject: &str, key: u8| Heard {
            receive_only: true,
            ..heard(sender, sender_key, subject, key)
        };
        // A, confirmed here, hears from G (its first confirmer): G is heard
        // from here too, never sent to.
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed,
            &roots,
            &[heard_only("a", 2, "g", 3), heard_only("a", 2, "me", 1)],
        );
        assert_eq!(view.levels.get("g"), Some(&TrustLevel::VouchedReceive));
        assert!(
            !view.confirmed_me,
            "hearing from this machine is not confirming it"
        );
    }

    #[test]
    fn confirming_one_machine_here_extends_to_what_it_vouches_for() {
        let listed = listed(&[("me", 1), ("a", 2), ("b", 3), ("c", 4)]);
        let roots: BTreeMap<_, _> = [root("a", 2, TrustLevel::Confirmed)].into_iter().collect();
        let levels = levels(
            &listed,
            &roots,
            &[heard("a", 2, "b", 3), heard("b", 3, "c", 4)],
        );
        assert_eq!(levels.get("a"), Some(&TrustLevel::Confirmed));
        assert_eq!(levels.get("b"), Some(&TrustLevel::Vouched));
        assert_eq!(
            levels.get("c"),
            Some(&TrustLevel::Vouched),
            "a chain counts"
        );
    }

    #[test]
    fn a_vouch_counts_only_while_every_machine_of_its_chain_is_live() {
        let link = |device: &str, key: u8| Link {
            device: device.into(),
            key: key_of(key),
        };
        let via = |chain: Vec<Link>, statement: Heard| Heard { chain, ..statement };
        let roots: BTreeMap<_, _> = [root("a", 2, TrustLevel::Confirmed)].into_iter().collect();
        // A, confirmed here, says it trusts C because B confirmed it.
        let through_b = [via(vec![link("b", 3)], heard("a", 2, "c", 4))];
        let view = derive_trust(
            "me",
            &key_of(1),
            &listed(&[("me", 1), ("a", 2), ("b", 3), ("c", 4)]),
            &roots,
            &through_b,
        );
        assert_eq!(view.levels.get("c"), Some(&TrustLevel::Vouched));
        assert_eq!(view.chains["c"], vec![link("a", 2), link("b", 3)]);
        // B revoked (no longer listed), rekeyed, or declined here: C is not
        // trusted through it.
        let revoked = listed(&[("me", 1), ("a", 2), ("c", 4)]);
        assert!(!levels(&revoked, &roots, &through_b).contains_key("c"));
        let rekeyed = listed(&[("me", 1), ("a", 2), ("b", 9), ("c", 4)]);
        assert!(!levels(&rekeyed, &roots, &through_b).contains_key("c"));
        let mut declined = roots.clone();
        declined.extend([root("b", 3, TrustLevel::Declined)]);
        let listed_all = listed(&[("me", 1), ("a", 2), ("b", 3), ("c", 4)]);
        assert!(!levels(&listed_all, &declined, &through_b).contains_key("c"));
        // Another live chain to C still counts, and the shorter one is kept.
        let both = [through_b[0].clone(), heard("a", 2, "c", 4)];
        let view = derive_trust("me", &key_of(1), &listed_all, &roots, &both);
        assert_eq!(view.chains["c"], vec![link("a", 2)]);
        let view = derive_trust("me", &key_of(1), &revoked, &roots, &both);
        assert_eq!(view.levels.get("c"), Some(&TrustLevel::Vouched));
    }

    #[test]
    fn a_changed_key_or_a_decline_here_blocks_the_device_against_any_statement() {
        let roots: BTreeMap<_, _> = [
            root("a", 2, TrustLevel::Confirmed),
            root("b", 3, TrustLevel::Declined),
            root("t", 6, TrustLevel::Confirmed),
        ]
        .into_iter()
        .collect();
        // rein-connect now lists other keys for A and C than were confirmed
        // or vouched for.
        let swapped = listed(&[("me", 1), ("a", 7), ("b", 3), ("c", 8), ("t", 6)]);
        let found = levels(&swapped, &roots, &[heard("a", 2, "c", 4)]);
        assert!(
            !found.contains_key("a"),
            "a key not confirmed is not trusted"
        );
        assert!(!found.contains_key("c"));
        // A trusted machine vouching for A's new key does not bring A back:
        // the person decided about A here, with another key.
        let found = levels(&swapped, &roots, &[heard("t", 6, "a", 7)]);
        assert!(
            !found.contains_key("a"),
            "a local mismatch blocks the device"
        );
        // A decline here holds against a vouch, whatever key B shows.
        let listed_now = listed(&[("me", 1), ("a", 2), ("b", 3), ("t", 6)]);
        let found = levels(&listed_now, &roots, &[heard("a", 2, "b", 3)]);
        assert_eq!(found.get("b"), Some(&TrustLevel::Declined));
        let rekeyed = listed(&[("me", 1), ("a", 2), ("b", 9), ("t", 6)]);
        let found = levels(&rekeyed, &roots, &[heard("a", 2, "b", 9)]);
        assert_eq!(found.get("b"), Some(&TrustLevel::Declined));
        // A declined machine's own statements count for nothing.
        let found = levels(&listed_now, &roots, &[heard("b", 3, "c", 4)]);
        assert!(!found.contains_key("c"));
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
