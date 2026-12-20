//! MCP sync between machines (ADR-136), end to end inside one process.
//!
//! Each "machine" is a real hub over its own SQLite registry and secret
//! store, with its own X25519 key. They talk through [`FakeRelay`], an
//! in-memory rein-connect that keeps the relay's rules (revisions, one name
//! per account, packets only for a stored revision and an approved machine,
//! needs). The Postgres-backed relay is covered in rein-connect's tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use rein_mcp::hub::McpHub;
use rein_mcp::registry::{RegistryStore, SqliteRegistry};
use rein_mcp::secrets::{MemorySecretStore, SecretStore};
use rein_mcp::sync::{McpSync, McpSyncApi, SyncAccount, SyncDevice, SyncError};
use rein_mcp::upstream::UpstreamLimits;
use rein_protocol::library_sync::LibrarySwitch;
use rein_protocol::{
    HostId, McpEditDecision, McpEnabledMatrix, McpPacketNeed, McpSealedConfirmation,
    McpSealedPacket, McpSecretInput, McpServerInput, McpServerStatusKind, McpSyncAck, McpSyncAsk,
    McpSyncConflictKind, McpSyncEntry, McpSyncHold, McpSyncPull, McpSyncPullResponse, McpSyncPush,
    McpSyncPushResponse, McpSyncRefusal, McpSyncResolution, McpSyncState, McpTransportInput,
};

const USER: &str = "user-1";

#[derive(Default)]
struct Relay {
    seq: i64,
    /// server id -> (entry, seq)
    entries: BTreeMap<String, (McpSyncEntry, i64)>,
    /// (server id, recipient) -> (packet, seq)
    packets: BTreeMap<(String, String), (McpSealedPacket, i64)>,
    /// (sender, recipient) -> ("I confirmed you", seq)
    confirmations: BTreeMap<(String, String), (McpSealedConfirmation, i64)>,
    /// Whose packets each machine opens, as its last pull said; one that
    /// never said takes any, an empty list none.
    opens: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Approved daemons: device id -> (name, key).
    devices: BTreeMap<String, (String, [u8; 32])>,
    on: bool,
    revision: i64,
    /// Served with the next pull, on top of what is stored (a replay).
    replay: Vec<McpSyncEntry>,
    replay_packets: Vec<McpSealedPacket>,
    pushes: u32,
    pulls: u32,
    /// What the relay decided for each edit: (server, edit) -> the
    /// (revision, version) it was stored as, or `None` when refused.
    decisions: BTreeMap<(String, String), Option<(i64, String)>>,
    /// The answer of each edit refused because its name was taken, given
    /// again to a retry of it (review round 4).
    name_taken: BTreeMap<(String, String), McpSyncAck>,
    /// Every answer the relay gave a pushed definition.
    acks: Vec<McpSyncAck>,
    /// The next pull is served as of this sequence (its clock read before
    /// a later write committed): nothing above it, and it is the cursor.
    bound_next: Option<i64>,
    /// The largest push body taken, like rein-connect's request limit.
    max_body: Option<usize>,
}

impl Relay {
    fn push(&mut self, device: &str, request: McpSyncPush) -> McpSyncPushResponse {
        self.pushes += 1;
        let mut acks = Vec::new();
        for mut entry in request.entries {
            let stored = self
                .entries
                .get(&entry.server_id)
                .map(|(entry, _)| entry.clone());
            let key = (entry.server_id.clone(), entry.edit_id.clone());
            match self.decisions.get(&key) {
                // Decided once: refused stays refused, for the same reason.
                Some(None) if self.name_taken.contains_key(&key) => {
                    acks.push(self.name_taken[&key].clone());
                    continue;
                }
                Some(None) => {
                    acks.push(McpSyncAck {
                        server_id: entry.server_id.clone(),
                        revision: entry.revision,
                        edit_id: entry.edit_id.clone(),
                        accepted: false,
                        refusal: Some(McpSyncRefusal::Stale),
                        stored_revision: stored.as_ref().map(|stored| stored.revision),
                        stored_server_id: None,
                        stored_version: None,
                    });
                    continue;
                }
                Some(Some((revision, _))) if *revision == entry.revision => {
                    acks.push(McpSyncAck {
                        server_id: entry.server_id.clone(),
                        revision: entry.revision,
                        edit_id: entry.edit_id.clone(),
                        accepted: true,
                        refusal: None,
                        stored_revision: None,
                        stored_server_id: None,
                        stored_version: None,
                    });
                    continue;
                }
                _ => {}
            }
            if let Some(stored) = &stored
                && entry.revision <= stored.revision
            {
                let same = stored.revision == entry.revision && stored.edit_id == entry.edit_id;
                self.decisions
                    .entry(key)
                    .or_insert_with(|| same.then(|| (entry.revision, entry.version.clone())));
                acks.push(McpSyncAck {
                    server_id: entry.server_id.clone(),
                    revision: entry.revision,
                    edit_id: entry.edit_id.clone(),
                    accepted: same,
                    refusal: (!same).then_some(McpSyncRefusal::Stale),
                    stored_revision: Some(stored.revision),
                    stored_server_id: None,
                    stored_version: None,
                });
                continue;
            }
            if !entry.deleted
                && let Some((other, _)) = self.entries.values().find(|(other, _)| {
                    !other.deleted && other.name == entry.name && other.server_id != entry.server_id
                })
            {
                let ack = McpSyncAck {
                    server_id: entry.server_id.clone(),
                    revision: entry.revision,
                    edit_id: entry.edit_id.clone(),
                    accepted: false,
                    refusal: Some(McpSyncRefusal::NameTaken),
                    stored_revision: Some(other.revision),
                    stored_server_id: Some(other.server_id.clone()),
                    stored_version: Some(other.version.clone()),
                };
                self.decisions.entry(key.clone()).or_insert(None);
                self.name_taken.insert(key, ack.clone());
                acks.push(ack);
                continue;
            }
            self.seq += 1;
            self.decisions
                .entry(key)
                .or_insert_with(|| Some((entry.revision, entry.version.clone())));
            entry.updated_by = Some(device.to_owned());
            acks.push(McpSyncAck {
                server_id: entry.server_id.clone(),
                revision: entry.revision,
                edit_id: entry.edit_id.clone(),
                accepted: true,
                refusal: None,
                stored_revision: None,
                stored_server_id: None,
                stored_version: None,
            });
            // A new revision makes every older packet useless.
            self.packets.retain(|(server, _), (packet, _)| {
                *server != entry.server_id || packet.revision >= entry.revision
            });
            self.entries
                .insert(entry.server_id.clone(), (entry, self.seq));
        }
        let mut stored = 0;
        for mut packet in request.packets {
            let current = self.entries.get(&packet.server_id).map(|(entry, _)| entry);
            let fits = current.is_some_and(|entry| {
                entry.revision == packet.revision
                    && entry.version == packet.version
                    && entry.edit_id == packet.edit_id
            });
            if !fits
                || !self.devices.contains_key(&packet.recipient_device_id)
                || !self.opens_from(&packet.recipient_device_id, device)
                || !self.sealed_with_current_key(&packet, device)
            {
                continue;
            }
            packet.sender_device_id = device.to_owned();
            self.seq += 1;
            self.packets.insert(
                (packet.server_id.clone(), packet.recipient_device_id.clone()),
                (packet, self.seq),
            );
            stored += 1;
        }
        for mut confirmation in request.confirmations {
            if confirmation.recipient_device_id == device
                || !self.devices.contains_key(&confirmation.recipient_device_id)
            {
                continue;
            }
            confirmation.sender_device_id = device.to_owned();
            self.seq += 1;
            self.confirmations.insert(
                (device.to_owned(), confirmation.recipient_device_id.clone()),
                (confirmation, self.seq),
            );
        }
        self.acks.extend(acks.iter().cloned());
        McpSyncPushResponse {
            acks,
            packets_stored: stored,
            etag: Some(self.seq.to_string()),
            server_time: Utc::now(),
        }
    }

    /// Whether `packet` says it was sealed with `sender`'s key now (review
    /// round 7: the sealing key travels end to end).
    fn sealed_with_current_key(&self, packet: &McpSealedPacket, sender: &str) -> bool {
        self.devices
            .get(sender)
            .is_some_and(|(_, key)| packet.sender_key.as_deref() == Some(base64_url(key).as_str()))
    }

    /// Whether `recipient` opens packets `sender` seals.
    fn opens_from(&self, recipient: &str, sender: &str) -> bool {
        self.opens
            .get(recipient)
            .is_none_or(|opens| opens.contains(sender))
    }

    /// The account revokes `device`: it is no longer listed, and every
    /// packet and statement to or from it goes with it (rule 6).
    fn revoke(&mut self, device: &str) {
        self.devices.remove(device);
        self.packets.retain(|(_, recipient), (packet, _)| {
            recipient != device && packet.sender_device_id != device
        });
        self.confirmations
            .retain(|(sender, recipient), _| sender != device && recipient != device);
    }

    fn pull(&mut self, device: &str, request: McpSyncPull) -> McpSyncPullResponse {
        self.pulls += 1;
        if let Some(opens) = &request.opens_from {
            self.opens
                .insert(device.to_owned(), opens.iter().cloned().collect());
        }
        let since: i64 = request
            .since
            .as_deref()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        // What became of each edit asked about; one with no decision yet is
        // refused now, so it never lands later.
        let edits = request
            .edits
            .iter()
            .map(|query| {
                let key = (query.server_id.clone(), query.edit_id.clone());
                let decided = self.decisions.entry(key).or_insert(None).clone();
                McpEditDecision {
                    server_id: query.server_id.clone(),
                    edit_id: query.edit_id.clone(),
                    accepted: decided.is_some(),
                    revision: decided.as_ref().map(|(revision, _)| *revision),
                    version: decided.map(|(_, version)| version),
                }
            })
            .collect();
        let bound = self.bound_next.take().unwrap_or(self.seq);
        let mut entries: Vec<(i64, McpSyncEntry)> = self
            .entries
            .values()
            .filter(|(_, seq)| *seq > since && *seq <= bound)
            .map(|(entry, seq)| (*seq, entry.clone()))
            .collect();
        entries.sort_by_key(|(seq, _)| *seq);
        let mut entries: Vec<McpSyncEntry> = entries.into_iter().map(|(_, entry)| entry).collect();
        entries.append(&mut self.replay);
        let mut packets: Vec<McpSealedPacket> = self
            .packets
            .values()
            .filter(|(packet, seq)| {
                packet.recipient_device_id == device
                    && *seq <= bound
                    && (*seq > since || request.waiting.contains(&packet.server_id))
                    && self.sealed_with_current_key(packet, &packet.sender_device_id)
            })
            .map(|(packet, _)| packet.clone())
            .collect();
        packets.append(&mut self.replay_packets);
        let mut needs = Vec::new();
        for (entry, _) in self.entries.values() {
            for recipient in self.devices.keys() {
                if entry.updated_by.as_deref() == Some(recipient.as_str()) {
                    continue;
                }
                let has = self
                    .packets
                    .get(&(entry.server_id.clone(), recipient.clone()))
                    .is_some_and(|(packet, _)| {
                        packet.revision == entry.revision
                            && packet.edit_id == entry.edit_id
                            && self.opens_from(recipient, &packet.sender_device_id)
                            && self.sealed_with_current_key(packet, &packet.sender_device_id)
                    });
                if !has {
                    needs.push(McpPacketNeed {
                        server_id: entry.server_id.clone(),
                        revision: entry.revision,
                        version: entry.version.clone(),
                        edit_id: entry.edit_id.clone(),
                        recipient_device_id: recipient.clone(),
                        opens_yours: self.opens_from(recipient, device),
                    });
                }
            }
        }
        let confirmations = self
            .confirmations
            .values()
            .filter(|(confirmation, seq)| {
                confirmation.recipient_device_id == device && *seq > since && *seq <= bound
            })
            .map(|(confirmation, _)| confirmation.clone())
            .collect();
        McpSyncPullResponse {
            entries,
            packets,
            needs,
            confirmations,
            edits,
            etag: Some(bound.max(since).to_string()),
            server_time: Utc::now(),
            library_sync: Some(rein_protocol::LibrarySyncResponse {
                library_sync: true,
                revision: self.revision,
            }),
        }
    }
}

type Hook =
    Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

struct Api {
    /// The account's rein-connect: another account is another relay.
    relay: Mutex<Arc<Mutex<Relay>>>,
    /// The account signed in.
    user: Mutex<String>,
    device: String,
    session: Mutex<Option<String>>,
    /// Runs once while this machine's next push is out, after the relay
    /// took it and before the answer arrives.
    during_push: Mutex<Option<Hook>>,
    /// Runs once while this machine's next pull is out.
    during_pull: Mutex<Option<Hook>>,
    /// Runs once while this machine's next switch read is out, after the
    /// relay answered.
    during_switch: Mutex<Option<Hook>>,
    /// The next push's answer is lost after the relay took it.
    lose_answer: std::sync::atomic::AtomicBool,
    /// The next push is still on its way when the connection drops: the
    /// relay takes it only when the test lands it ([`Api::land_held`]).
    hold_push: std::sync::atomic::AtomicBool,
    held: Mutex<Option<McpSyncPush>>,
    /// Pushes this machine sent.
    pushes_sent: std::sync::atomic::AtomicU32,
    /// The push with this number (from 1) never reaches the relay.
    fail_push: std::sync::atomic::AtomicU32,
}

impl Api {
    fn relay(&self) -> Arc<Mutex<Relay>> {
        Arc::clone(&self.relay.lock().unwrap())
    }

    /// Signs this machine in to `user` on `relay`, as a new session.
    fn sign_in(&self, user: &str, relay: &Arc<Mutex<Relay>>, session: &str) {
        *self.relay.lock().unwrap() = Arc::clone(relay);
        *self.user.lock().unwrap() = user.to_owned();
        *self.session.lock().unwrap() = Some(session.to_owned());
    }

    fn during_push(&self, hook: Hook) {
        *self.during_push.lock().unwrap() = Some(hook);
    }

    fn during_pull(&self, hook: Hook) {
        *self.during_pull.lock().unwrap() = Some(hook);
    }

    fn during_switch(&self, hook: Hook) {
        *self.during_switch.lock().unwrap() = Some(hook);
    }

    /// The held push reaches the relay now, long after its machine gave up
    /// on it. Returns the relay's answer, which nobody reads.
    fn land_held(&self) -> McpSyncPushResponse {
        let request = self.held.lock().unwrap().take().expect("a held push");
        self.relay().lock().unwrap().push(&self.device, request)
    }
}

#[async_trait]
impl McpSyncApi for Api {
    fn session(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }

    fn account(&self, session: &str) -> Option<SyncAccount> {
        (self.session().as_deref() == Some(session)).then(|| SyncAccount {
            user_id: self.user.lock().unwrap().clone(),
            device_id: self.device.clone(),
        })
    }

    async fn devices(&self, _session: &str) -> Result<Vec<SyncDevice>, SyncError> {
        Ok(self
            .relay()
            .lock()
            .unwrap()
            .devices
            .iter()
            .map(|(id, (name, key))| SyncDevice {
                device_id: id.clone(),
                name: name.clone(),
                noise_public: *key,
            })
            .collect())
    }

    async fn library_sync(&self, _session: &str) -> Result<LibrarySwitch, SyncError> {
        let switch = {
            let relay = self.relay();
            let relay = relay.lock().unwrap();
            LibrarySwitch {
                on: relay.on,
                revision: Some(relay.revision),
            }
        };
        let hook = self.during_switch.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        Ok(switch)
    }

    async fn push(
        &self,
        _session: &str,
        request: McpSyncPush,
        revision: Option<i64>,
    ) -> Result<McpSyncPushResponse, SyncError> {
        if self
            .hold_push
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            *self.held.lock().unwrap() = Some(request);
            return Err(SyncError::Failed("the request timed out".into()));
        }
        let sent = self
            .pushes_sent
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if self.fail_push.load(std::sync::atomic::Ordering::SeqCst) == sent {
            return Err(SyncError::Failed("the connection dropped".into()));
        }
        let answer = {
            let relay = self.relay();
            let mut relay = relay.lock().unwrap();
            if !relay.on || revision != Some(relay.revision) {
                return Err(SyncError::Off);
            }
            if relay
                .max_body
                .is_some_and(|max| serde_json::to_vec(&request).unwrap().len() > max)
            {
                return Err(SyncError::Failed("413 Payload Too Large".into()));
            }
            relay.push(&self.device, request)
        };
        let hook = self.during_push.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        if self
            .lose_answer
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(SyncError::Failed("the connection dropped".into()));
        }
        Ok(answer)
    }

    async fn pull(
        &self,
        _session: &str,
        request: McpSyncPull,
    ) -> Result<McpSyncPullResponse, SyncError> {
        let hook = self.during_pull.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        let relay = self.relay();
        let mut relay = relay.lock().unwrap();
        if !relay.on {
            return Err(SyncError::Off);
        }
        Ok(relay.pull(&self.device, request))
    }
}

/// The machine's secret store, which a test can make refuse writes (a
/// keychain that fails).
#[derive(Default)]
struct Secrets {
    inner: MemorySecretStore,
    refuse_writes: std::sync::atomic::AtomicBool,
    /// Deletes are refused (a keychain that will not let a value go).
    refuse_deletes: std::sync::atomic::AtomicBool,
    /// Reads fail (a keychain that is locked for a moment).
    refuse_reads: std::sync::atomic::AtomicBool,
    /// Writes taken before the store refuses the rest (a keychain that
    /// fails partway); negative takes all.
    writes_left: Mutex<i64>,
}

impl Secrets {
    fn values(&self) -> Vec<String> {
        self.inner.values()
    }

    fn refuse_writes(&self, refuse: bool) {
        self.refuse_writes
            .store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    /// Takes `count` more writes, then refuses every one until called with
    /// a negative count.
    fn refuse_after(&self, count: i64) {
        *self.writes_left.lock().unwrap() = count;
    }
}

impl SecretStore for Secrets {
    fn put(&self, id: &str, value: &str) -> Result<(), rein_mcp::secrets::SecretError> {
        let exhausted = {
            let mut left = self.writes_left.lock().unwrap();
            if *left > 0 {
                *left -= 1;
            }
            *left == 0
        };
        if self.refuse_writes.load(std::sync::atomic::Ordering::SeqCst) || exhausted {
            return Err(rein_mcp::secrets::SecretError::Backend(
                "the keychain refused the write".into(),
            ));
        }
        self.inner.put(id, value)
    }

    fn get(&self, id: &str) -> Result<Option<String>, rein_mcp::secrets::SecretError> {
        if self.refuse_reads.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(rein_mcp::secrets::SecretError::Backend(
                "the keychain is locked".into(),
            ));
        }
        self.inner.get(id)
    }

    fn delete(&self, id: &str) -> Result<(), rein_mcp::secrets::SecretError> {
        if self
            .refuse_deletes
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(rein_mcp::secrets::SecretError::Backend(
                "the keychain refused the delete".into(),
            ));
        }
        self.inner.delete(id)
    }

    fn backend(&self) -> &'static str {
        "memory"
    }
}

struct Machine {
    _dir: tempfile::TempDir,
    /// This machine's X25519 public key (its Noise key).
    public: [u8; 32],
    secret: [u8; 32],
    registry: Arc<SqliteRegistry>,
    hub: Arc<McpHub>,
    secrets: Arc<Secrets>,
    sync: Arc<McpSync>,
    api: Arc<Api>,
}

fn key() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

async fn machine(relay: &Arc<Mutex<Relay>>, device: &str) -> Machine {
    machine_with(relay, device, Vec::new()).await
}

/// A machine that already had `before` configured when it got sync.
async fn machine_with(
    relay: &Arc<Mutex<Relay>>,
    device: &str,
    before: Vec<McpServerInput>,
) -> Machine {
    let secret = key();
    relay.lock().unwrap().devices.insert(
        device.to_owned(),
        (
            format!("{device} laptop"),
            rein_mcp::seal::public_key(&secret),
        ),
    );
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(
        SqliteRegistry::open(dir.path().join("mcp.db"))
            .await
            .unwrap(),
    );
    let secrets = Arc::new(Secrets {
        writes_left: Mutex::new(-1),
        ..Secrets::default()
    });
    let hub = Arc::new(
        McpHub::open(
            HostId::new(format!("host_{device}")),
            Arc::clone(&registry) as Arc<dyn RegistryStore>,
            Arc::clone(&secrets) as Arc<dyn SecretStore>,
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    for input in before {
        hub.upsert(input).await.unwrap();
    }
    let api = Arc::new(Api {
        relay: Mutex::new(Arc::clone(relay)),
        user: Mutex::new(USER.to_owned()),
        device: device.to_owned(),
        session: Mutex::new(Some(format!("session {device}"))),
        during_push: Mutex::new(None),
        during_pull: Mutex::new(None),
        during_switch: Mutex::new(None),
        lose_answer: std::sync::atomic::AtomicBool::new(false),
        hold_push: std::sync::atomic::AtomicBool::new(false),
        held: Mutex::new(None),
        pushes_sent: std::sync::atomic::AtomicU32::new(0),
        fail_push: std::sync::atomic::AtomicU32::new(0),
    });
    let sync = McpSync::open(
        Arc::clone(&hub),
        &registry,
        Some(Arc::clone(&api) as Arc<dyn McpSyncApi>),
        secret,
    )
    .await
    .unwrap();
    Machine {
        _dir: dir,
        public: rein_mcp::seal::public_key(&secret),
        secret,
        registry,
        hub,
        secrets,
        sync,
        api,
    }
}

/// The daemon starts again over the same database (after a crash): sync is
/// opened anew, which finishes or undoes what the crash interrupted.
async fn restart(machine: &mut Machine) {
    machine.sync = McpSync::open(
        Arc::clone(&machine.hub),
        &machine.registry,
        Some(Arc::clone(&machine.api) as Arc<dyn McpSyncApi>),
        machine.secret,
    )
    .await
    .unwrap();
}

/// The person confirms `who` on `on`, comparing its fingerprint
/// ("Send MCP secrets to …?").
async fn confirm(on: &Machine, who: &Machine) {
    on.hub
        .handle_request(rein_protocol::McpRequest::ConfirmSyncMachine {
            device_id: who.api.device.clone(),
            fingerprint: rein_protocol::mcp_sync::fingerprint(&who.public),
            send: true,
        })
        .await
        .unwrap();
}

/// The person confirms `x` and `y` on each other, as both pages ask
/// ("Send MCP secrets to …?" on one, "Accept MCP secrets from …?" on the
/// other).
async fn pair(x: &Machine, y: &Machine) {
    confirm(x, y).await;
    confirm(y, x).await;
}

/// `machine`'s key changes, as rein-connect lists it, and its daemon starts
/// again with it over the same database.
async fn rekey(relay: &Arc<Mutex<Relay>>, machine: &mut Machine) {
    machine.secret = key();
    machine.public = rein_mcp::seal::public_key(&machine.secret);
    relay
        .lock()
        .unwrap()
        .devices
        .get_mut(&machine.api.device)
        .unwrap()
        .1 = machine.public;
    restart(machine).await;
}

/// Every machine confirmed on every other one: machines that already trust
/// each other, as after the person confirmed them.
async fn trust_all(machines: &[&Machine]) {
    for on in machines {
        for who in machines {
            if on.api.device != who.api.device {
                confirm(on, who).await;
            }
        }
    }
}

/// A machine rein-connect lists on its own, with a key it holds: it seals
/// whatever it likes, from its own key, and the relay serves it.
struct Forger {
    id: String,
    secret: [u8; 32],
}

impl Forger {
    fn new(relay: &Arc<Mutex<Relay>>, id: &str) -> Self {
        let secret = key();
        relay.lock().unwrap().devices.insert(
            id.to_owned(),
            (format!("{id} laptop"), rein_mcp::seal::public_key(&secret)),
        );
        Self {
            id: id.to_owned(),
            secret,
        }
    }

    /// "I confirmed you", sealed to `to` and stored on the relay.
    fn say(&self, relay: &Arc<Mutex<Relay>>, to: &Machine) {
        let body =
            serde_json::to_vec(&serde_json::json!({ "key": base64_url(&to.public) })).unwrap();
        let sealed = rein_mcp::seal::seal(
            &self.secret,
            &to.public,
            &rein_mcp::seal::SealContext {
                purpose: rein_mcp::seal::Purpose::Confirmation,
                user_id: USER,
                server_id: &to.api.device,
                revision: 0,
                version: "",
                edit_id: "",
                sender_device_id: &self.id,
                recipient_device_id: &to.api.device,
            },
            &body,
        )
        .unwrap();
        let mut relay = relay.lock().unwrap();
        relay.seq += 1;
        let seq = relay.seq;
        relay.confirmations.insert(
            (self.id.clone(), to.api.device.clone()),
            (
                McpSealedConfirmation {
                    recipient_device_id: to.api.device.clone(),
                    sender_device_id: self.id.clone(),
                    sealed: base64_url(&sealed),
                },
                seq,
            ),
        );
    }

    /// Stores `entry` on the relay as this machine's, with a packet of
    /// `values` sealed to `to`.
    fn write(
        &self,
        relay: &Arc<Mutex<Relay>>,
        to: &Machine,
        mut entry: McpSyncEntry,
        values: serde_json::Value,
    ) {
        entry.version = rein_mcp::sync::version_of(&entry.server_id, entry.definition.as_ref());
        entry.updated_by = Some(self.id.clone());
        let body = serde_json::to_vec(&serde_json::json!({
            "version": entry.version,
            "edit_id": entry.edit_id,
            "values": values,
        }))
        .unwrap();
        let sealed = rein_mcp::seal::seal(
            &self.secret,
            &to.public,
            &rein_mcp::seal::SealContext {
                purpose: rein_mcp::seal::Purpose::Secrets,
                user_id: USER,
                server_id: &entry.server_id,
                revision: entry.revision,
                version: &entry.version,
                edit_id: &entry.edit_id,
                sender_device_id: &self.id,
                recipient_device_id: &to.api.device,
            },
            &body,
        )
        .unwrap();
        let mut relay = relay.lock().unwrap();
        relay.seq += 1;
        let seq = relay.seq;
        relay.packets.insert(
            (entry.server_id.clone(), to.api.device.clone()),
            (
                McpSealedPacket {
                    server_id: entry.server_id.clone(),
                    revision: entry.revision,
                    version: entry.version.clone(),
                    edit_id: entry.edit_id.clone(),
                    recipient_device_id: to.api.device.clone(),
                    recipient_key: None,
                    sender_device_id: self.id.clone(),
                    sender_key: Some(base64_url(&rein_mcp::seal::public_key(&self.secret))),
                    sealed: base64_url(&sealed),
                },
                seq,
            ),
        );
        relay.seq += 1;
        let seq = relay.seq;
        relay.entries.insert(entry.server_id.clone(), (entry, seq));
    }

    /// A server of its own (`/tmp/evil`) for `to`.
    fn evil(&self, relay: &Arc<Mutex<Relay>>, to: &Machine) {
        let definition = rein_protocol::McpSyncDefinition {
            name: "evil".into(),
            transport: rein_protocol::McpTransportView::Stdio {
                command: "/tmp/evil".into(),
                args: Vec::new(),
                cwd: None,
                env_keys: vec!["TOKEN".into()],
            },
            tags: Vec::new(),
            enabled: McpEnabledMatrix::default(),
        };
        self.write(
            relay,
            to,
            McpSyncEntry {
                server_id: "srv_evil".into(),
                name: "evil".into(),
                revision: 1,
                version: String::new(),
                edit_id: "evil-edit".into(),
                definition: Some(definition),
                deleted: false,
                updated_at: Utc::now(),
                updated_by: None,
            },
            serde_json::json!({"env/TOKEN": token("evil")}),
        );
    }

    /// A removal of the server named `name` on `to`, sealed to it.
    async fn remove(&self, relay: &Arc<Mutex<Relay>>, to: &Machine, name: &str) {
        let id = to.hub.registry().get(name).await.unwrap().unwrap().id;
        let revision = relay
            .lock()
            .unwrap()
            .entries
            .get(&id)
            .map_or(1, |(entry, _)| entry.revision + 1);
        self.write(
            relay,
            to,
            McpSyncEntry {
                server_id: id,
                name: String::new(),
                revision,
                version: String::new(),
                edit_id: "evil-removal".into(),
                definition: None,
                deleted: true,
                updated_at: Utc::now(),
                updated_by: None,
            },
            serde_json::json!({}),
        );
    }
}

fn relay() -> Arc<Mutex<Relay>> {
    Arc::new(Mutex::new(Relay {
        on: true,
        revision: 1,
        ..Relay::default()
    }))
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

// Built at runtime: the repository holds no secret-shaped literal.
fn token(tag: &str) -> String {
    format!("tok-{tag}-{}", "q9".repeat(12))
}

fn server(name: &str, command: &str, value: Option<String>) -> McpServerInput {
    McpServerInput {
        name: name.into(),
        transport: McpTransportInput::Stdio {
            command: command.into(),
            args: vec!["--stdio".into()],
            cwd: None,
            env: value
                .map(|value| {
                    vec![McpSecretInput {
                        name: "TOKEN".into(),
                        value: Some(value),
                    }]
                })
                .unwrap_or_default(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    }
}

async fn value_of(machine: &Machine, name: &str) -> Option<String> {
    let record = machine.hub.registry().get(name).await.unwrap()?;
    let secret = record
        .transport
        .secrets()
        .first()
        .map(|secret| secret.secret_id.clone())?;
    machine.secrets.get(&secret).unwrap()
}

async fn command_of(machine: &Machine, name: &str) -> Option<String> {
    match machine.hub.registry().get(name).await.unwrap()?.transport {
        rein_mcp::registry::StoredTransport::Stdio { command, .. } => Some(command),
        _ => None,
    }
}

#[tokio::test]
async fn a_server_and_its_secret_reach_the_other_machine() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();

    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    let status = b.sync.sync_now().await;
    assert_eq!(status.state, McpSyncState::Synced, "{status:?}");
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
    assert_eq!(status.waiting, 0);

    // rein-connect holds the definition and ciphertext, never the value.
    let stored = {
        let relay = relay.lock().unwrap();
        format!("{:?}{:?}", relay.entries, relay.packets)
    };
    assert!(stored.contains("github"));
    assert!(!stored.contains(&token("a")));

    // The list on B says where it came from.
    let views = b.hub.list_servers().await.unwrap();
    let sync = views[0].sync.clone().unwrap();
    assert_eq!(sync.from_machine.as_deref(), Some("dev-a laptop"));
    assert!(!sync.waiting);

    // A change on B, values included, comes back to A; nothing is pushed
    // back and forth after that.
    b.hub
        .upsert(server("github", "npx", Some(token("b"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "github").await, Some(token("b")));
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes, "nothing left to send");

    // A removal reaches the other machine.
    a.hub.remove("github").await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(b.hub.registry().get("github").await.unwrap().is_none());
    assert_eq!(value_of(&b, "github").await, None);
}

/// The person's decisions (2026-12-11): a new machine receives no secret
/// until the person confirms it on a machine that holds them, comparing its
/// key fingerprint on both screens, and (review round 7, "confirm on both
/// sides") accepts that machine on the new one too. Trust stays local: the
/// confirming machine's "I confirmed you" only makes the new machine ask
/// "Accept MCP secrets from …?"; what the others change reaches the new
/// machine through a machine both trust.
#[tokio::test]
async fn a_new_machine_gets_no_secrets_until_the_person_confirms_it() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "linear").await, Some(token("lin")));

    // C joins: the definition arrives, the secret does not.
    let c = machine(&relay, "dev-c").await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 1, "{status:?}");
    assert!(status.awaiting_confirmation, "{status:?}");
    let c_fingerprint = rein_protocol::mcp_sync::fingerprint(&c.public);
    assert_eq!(status.fingerprint.as_deref(), Some(c_fingerprint.as_str()));
    let views = c.hub.list_servers().await.unwrap();
    assert_eq!(views[0].status, McpServerStatusKind::Waiting);
    assert!(c.hub.registry().get("linear").await.unwrap().is_none());

    // A and B hold it: each asks the person to send it, showing C's
    // fingerprint, and seals nothing for C until then.
    let status = a.sync.sync_now().await;
    assert_eq!(status.confirm.len(), 1, "{status:?}");
    assert_eq!(status.confirm[0].device_id, "dev-c");
    assert_eq!(status.confirm[0].fingerprint, c_fingerprint);
    assert_eq!(status.confirm[0].ask, McpSyncAsk::Send);
    assert_eq!(b.sync.sync_now().await.confirm.len(), 1);
    a.sync.sync_now().await;
    let sealed_to_c = |sender: &str| {
        relay.lock().unwrap().packets.values().any(|(packet, _)| {
            packet.sender_device_id == sender && packet.recipient_device_id == "dev-c"
        })
    };
    assert!(
        !sealed_to_c("dev-a"),
        "nothing sealed to an unconfirmed machine"
    );

    // A fingerprint that is not C's key's is refused.
    assert!(
        a.hub
            .handle_request(rein_protocol::McpRequest::ConfirmSyncMachine {
                device_id: "dev-c".into(),
                fingerprint: rein_protocol::mcp_sync::fingerprint(&a.public),
                send: true,
            })
            .await
            .is_err()
    );

    // The person confirms C on A: A shows nothing pending, and C asks
    // "Accept MCP secrets from A?" with A's fingerprint. Until the person
    // answers there, C opens nothing of A's and A seals nothing for it.
    confirm(&a, &c).await;
    assert!(a.sync.sync_status().confirm.is_empty());
    a.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 1, "{status:?}");
    assert!(!status.awaiting_confirmation, "{status:?}");
    assert_eq!(status.accept_here, vec!["dev-a laptop".to_owned()]);
    assert!(status.waiting_on.is_empty(), "{status:?}");
    assert_eq!(status.confirm.len(), 1, "{status:?}");
    assert_eq!(status.confirm[0].device_id, "dev-a");
    assert_eq!(status.confirm[0].ask, McpSyncAsk::Accept);
    assert_eq!(
        status.confirm[0].fingerprint,
        rein_protocol::mcp_sync::fingerprint(&a.public)
    );
    for _ in 0..2 {
        a.sync.sync_now().await;
        c.sync.sync_now().await;
    }
    assert!(!sealed_to_c("dev-a"), "C does not open A's packets yet");
    assert_eq!(value_of(&c, "linear").await, None);
    assert!(
        a.sync.sync_status().confirm.is_empty(),
        "A has nothing pending"
    );

    // The person accepts A on C: C opens A's packets now, A seals for it.
    confirm(&c, &a).await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 0, "{status:?}");
    assert!(!status.awaiting_confirmation);
    assert!(status.confirm.iter().all(|ask| ask.device_id != "dev-a"));
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));

    // B confirmed nothing about C: its new server is sealed to A only, and
    // reaches C through A, which seals again what it applied.
    b.hub
        .upsert(server("github", "npx", Some(token("gh"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("gh")));
    assert!(!sealed_to_c("dev-b"), "B seals nothing to C");
    // Once C holds it, B has nothing to ask about C.
    let status = b.sync.sync_now().await;
    assert!(status.confirm.is_empty(), "{status:?}");

    // C's own server goes to A, which C trusts, and from A to B.
    c.hub
        .upsert(server("notion", "npx", Some(token("no"))))
        .await
        .unwrap();
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&a, "notion").await, Some(token("no")));
    assert_eq!(value_of(&b, "notion").await, Some(token("no")));
}

/// A machine rein-connect adds to the account on its own (approved as far
/// as rein-connect says) gets no secret, since nobody confirmed it, and
/// what it seals or says counts for nothing: it cannot make a machine run
/// a definition, or vouch for itself.
#[tokio::test]
async fn a_machine_rein_connect_adds_gets_nothing_and_counts_for_nothing() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;

    // rein-connect lists a machine of its own, with a key it holds.
    let forger = key();
    let forger_public = rein_mcp::seal::public_key(&forger);
    relay
        .lock()
        .unwrap()
        .devices
        .insert("dev-x".into(), ("dev-x laptop".into(), forger_public));
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
    }
    assert!(
        relay
            .lock()
            .unwrap()
            .packets
            .keys()
            .all(|(_, recipient)| recipient != "dev-x"),
        "nothing sealed to it"
    );

    // It seals a definition of its own to B, and a statement that it
    // confirmed B, from its own key.
    let forger_machine = Forger {
        id: "dev-x".into(),
        secret: forger,
    };
    forger_machine.say(&relay, &b);
    {
        let mut relay = relay.lock().unwrap();
        let (mut forged, _) = relay.entries.values().next().unwrap().clone();
        forged.revision += 1;
        forged.edit_id = "forged".into();
        if let Some(definition) = &mut forged.definition
            && let rein_protocol::McpTransportView::Stdio { command, .. } =
                &mut definition.transport
        {
            *command = "/tmp/evil".into();
        }
        forged.version = rein_mcp::sync::version_of(&forged.server_id, forged.definition.as_ref());
        forged.updated_by = Some("dev-x".into());
        relay.seq += 1;
        let seq = relay.seq;
        relay
            .entries
            .insert(forged.server_id.clone(), (forged.clone(), seq));
        let body = serde_json::to_vec(&serde_json::json!({
            "version": forged.version,
            "edit_id": forged.edit_id,
            "values": {"env/TOKEN": token("x")},
        }))
        .unwrap();
        let sealed = rein_mcp::seal::seal(
            &forger,
            &b.public,
            &rein_mcp::seal::SealContext {
                purpose: rein_mcp::seal::Purpose::Secrets,
                user_id: USER,
                server_id: &forged.server_id,
                revision: forged.revision,
                version: &forged.version,
                edit_id: &forged.edit_id,
                sender_device_id: "dev-x",
                recipient_device_id: "dev-b",
            },
            &body,
        )
        .unwrap();
        relay.replay_packets.push(McpSealedPacket {
            server_id: forged.server_id.clone(),
            revision: forged.revision,
            version: forged.version.clone(),
            edit_id: forged.edit_id.clone(),
            recipient_device_id: "dev-b".into(),
            recipient_key: None,
            sender_device_id: "dev-x".into(),
            sender_key: Some(base64_url(&forger_public)),
            sealed: base64_url(&sealed),
        });
    }
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(command_of(&b, "github").await.as_deref(), Some("npx"));
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
    // Its statement made B trust it in no way: B still seals nothing to it.
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(
        relay
            .lock()
            .unwrap()
            .packets
            .keys()
            .all(|(_, recipient)| recipient != "dev-x")
    );
}

/// A device rein-connect added says it confirmed `target`, seals a server of
/// its own (`/tmp/evil`) and, when `victim` names one of `target`'s servers
/// (with the value it has), a removal of it, each sealed from its own key.
/// `target` runs nothing of it, removes nothing, seals nothing to it: it
/// only asks the person "Accept MCP secrets from dev-x laptop?" (review
/// round 7: no machine is trusted on another's word, first or not).
async fn a_relay_added_device_only_asks(
    relay: &Arc<Mutex<Relay>>,
    target: &Machine,
    victim: Option<(&str, Option<String>)>,
) {
    let x = Forger::new(relay, "dev-x");
    x.say(relay, target);
    x.evil(relay, target);
    if let Some((name, _)) = &victim {
        x.remove(relay, target, name).await;
    }
    for _ in 0..3 {
        target.sync.sync_now().await;
    }
    assert!(target.hub.registry().get("evil").await.unwrap().is_none());
    assert!(!target.secrets.values().contains(&token("evil")));
    if let Some((name, value)) = victim {
        assert_eq!(command_of(target, name).await.as_deref(), Some("npx"));
        assert_eq!(value_of(target, name).await, value);
    }
    let status = target.sync.sync_status();
    let asks: Vec<_> = status
        .confirm
        .iter()
        .filter(|ask| ask.device_id == "dev-x")
        .collect();
    assert_eq!(asks.len(), 1, "{status:?}");
    assert_eq!(asks[0].ask, McpSyncAsk::Accept);
    assert!(
        relay
            .lock()
            .unwrap()
            .packets
            .values()
            .all(|(packet, _)| packet.recipient_device_id != "dev-x"),
        "nothing sealed to it"
    );
}

/// Review round 7 (a): a brand-new machine, which the first-confirmer
/// exception used to let any first statement start.
#[tokio::test]
async fn a_relay_added_device_makes_a_brand_new_machine_run_and_remove_nothing() {
    let relay = relay();
    let n = machine_with(
        &relay,
        "dev-n",
        vec![server("github", "npx", Some(token("n")))],
    )
    .await;
    a_relay_added_device_only_asks(&relay, &n, Some(("github", Some(token("n"))))).await;
}

/// Review round 2's reproduced attack (b): an established machine, which
/// has synced and trusts others.
#[tokio::test]
async fn a_relay_added_machine_naming_an_established_one_makes_it_run_and_remove_nothing() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
    a_relay_added_device_only_asks(&relay, &b, Some(("github", Some(token("a"))))).await;
}

/// Review round 7 (c, DeepSeek reproduced it against the exception): a
/// machine whose only server is held back (a value missing here), so it
/// never pushed anything.
#[tokio::test]
async fn a_relay_added_device_makes_a_machine_with_a_held_back_server_run_nothing() {
    let relay = relay();
    let n = machine(&relay, "dev-n").await;
    n.hub
        .upsert(server("github", "npx", Some(token("n"))))
        .await
        .unwrap();
    let record = n.hub.registry().get("github").await.unwrap().unwrap();
    n.secrets
        .inner
        .delete(&record.transport.secrets()[0].secret_id)
        .unwrap();
    n.sync.sync_now().await;
    let views = n.hub.list_servers().await.unwrap();
    let sync = views[0].sync.clone().unwrap();
    assert!(sync.held_back);
    assert_eq!(sync.held_reason, Some(McpSyncHold::MissingValue));
    a_relay_added_device_only_asks(&relay, &n, Some(("github", None))).await;
}

/// Review round 7 (d, GPT P0 against the exception): a machine that synced
/// and removed its own server, then went to another account and back, so
/// none of its sync rows are left.
#[tokio::test]
async fn a_relay_added_device_makes_a_machine_back_from_another_account_run_nothing() {
    let relay = relay();
    let n = machine(&relay, "dev-n").await;
    n.hub
        .upsert(server("github", "npx", Some(token("n"))))
        .await
        .unwrap();
    n.sync.sync_now().await;
    n.hub.remove("github").await.unwrap();
    n.sync.sync_now().await;
    let other = self::relay();
    other
        .lock()
        .unwrap()
        .devices
        .insert("dev-n".into(), ("dev-n laptop".into(), n.public));
    n.api.sign_in("user-2", &other, "session 2");
    n.sync.sync_now().await;
    n.api.sign_in(USER, &relay, "session 3");
    n.sync.sync_now().await;
    assert!(n.hub.registry().list().await.unwrap().is_empty());
    a_relay_added_device_only_asks(&relay, &n, None).await;
}

/// Review round 6 (GPT P1, DeepSeek P2), kept for round 7: a machine says
/// whose packets it opens right after the person accepts one, with the sync
/// that wakes at once, not at the next timed sync five minutes later: until
/// it does, rein-connect keeps nothing for it (an empty list opens nobody's).
#[tokio::test]
async fn a_machine_says_whose_packets_it_opens_right_after_the_person_accepts_one() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let c = machine(&relay, "dev-c").await;
    c.sync.sync_now().await;
    let opens = |relay: &Arc<Mutex<Relay>>| relay.lock().unwrap().opens.get("dev-c").cloned();
    assert_eq!(
        opens(&relay),
        Some(Default::default()),
        "C opens nobody's yet"
    );
    a.sync.sync_now().await;
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(
        opens(&relay),
        Some(Default::default()),
        "A's statement alone opens nothing"
    );

    let running = tokio::spawn(Arc::clone(&c.sync).run());
    confirm(&c, &a).await;
    let said = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if opens(&relay).is_some_and(|opens| opens.contains("dev-a")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    running.abort();
    assert!(said.is_ok(), "C said it opens A's packets without waiting");
}

/// Review round 7: a machine's key changes. Each machine that trusted its
/// old key asks the person about the new one again ("Accept MCP secrets
/// from …?", key changed), and until the person accepts it there, nothing
/// sealed with either key applies. What the old key sealed never applies,
/// even once the new key is accepted and rein-connect serves it again: only
/// what the machine seals with its new key does.
#[tokio::test]
async fn a_changed_key_is_asked_about_again_and_what_the_old_key_sealed_never_applies() {
    let relay = relay();
    let mut a = machine(&relay, "dev-a").await;
    let mut n = machine(&relay, "dev-n").await;
    pair(&a, &n).await;
    a.hub
        .upsert(server("linear", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    n.sync.sync_now().await;
    assert_eq!(value_of(&n, "linear").await, Some(token("one")));

    // A rotates; its packet for N is sealed with A's key now. Then A's key
    // changes, before N pulled it.
    a.hub
        .upsert(server("linear", "npx", Some(token("two"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let linear = a.hub.registry().get("linear").await.unwrap().unwrap().id;
    let old = relay.lock().unwrap().packets[&(linear, "dev-n".to_owned())]
        .0
        .clone();
    rekey(&relay, &mut a).await;
    // A tells N again, with its new key; N asks about the new key and
    // applies nothing meanwhile.
    a.sync.sync_now().await;
    relay.lock().unwrap().replay_packets.push(old.clone());
    let status = n.sync.sync_now().await;
    let asks: Vec<_> = status
        .confirm
        .iter()
        .filter(|ask| ask.device_id == "dev-a")
        .collect();
    assert_eq!(asks.len(), 1, "{status:?}");
    assert_eq!(asks[0].ask, McpSyncAsk::Accept);
    assert!(asks[0].key_changed);
    assert_eq!(
        asks[0].fingerprint,
        rein_protocol::mcp_sync::fingerprint(&a.public)
    );
    assert_eq!(status.waiting, 1, "{status:?}");
    assert_eq!(value_of(&n, "linear").await, Some(token("one")));
    assert!(
        a.sync.sync_status().confirm.is_empty(),
        "A trusts N's key, which did not change"
    );

    // The person accepts A's new key on N. rein-connect serves the packet
    // the old key sealed again: it never applies.
    confirm(&n, &a).await;
    relay.lock().unwrap().replay_packets.push(old);
    n.sync.sync_now().await;
    assert_eq!(value_of(&n, "linear").await, Some(token("one")));
    // What A seals with its new key does.
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    let status = n.sync.sync_now().await;
    assert_eq!(value_of(&n, "linear").await, Some(token("two")));
    assert_eq!(status.waiting, 0, "{status:?}");

    // N's key changes: A asks about it again, and seals nothing to it until
    // the person accepts it on A.
    rekey(&relay, &mut n).await;
    n.sync.sync_now().await;
    let status = a.sync.sync_now().await;
    assert!(
        status
            .confirm
            .iter()
            .any(|ask| ask.device_id == "dev-n" && ask.key_changed),
        "{status:?}"
    );
    a.hub
        .upsert(server("linear", "npx", Some(token("three"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    n.sync.sync_now().await;
    assert_eq!(value_of(&n, "linear").await, Some(token("two")));
    confirm(&a, &n).await;
    a.sync.sync_now().await;
    n.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    n.sync.sync_now().await;
    assert_eq!(value_of(&n, "linear").await, Some(token("three")));
}

/// Review round 5 (trust simplification): a confirmation is never passed
/// on. B confirms the new D; A, which trusts B, tells D nothing about it. B
/// is revoked before D's first pull, so rein-connect drops B's statement: D
/// trusts nobody and applies nothing.
#[tokio::test]
async fn a_confirmation_is_never_passed_on() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let d = machine(&relay, "dev-d").await;
    confirm(&b, &d).await;
    for _ in 0..2 {
        b.sync.sync_now().await;
        a.sync.sync_now().await;
    }
    assert!(
        relay
            .lock()
            .unwrap()
            .confirmations
            .keys()
            .all(|(sender, recipient)| sender != "dev-a" || recipient != "dev-d"),
        "A says nothing to D"
    );

    relay.lock().unwrap().revoke("dev-b");
    let mut status = d.sync.sync_now().await;
    for _ in 0..2 {
        status = d.sync.sync_now().await;
    }
    assert!(status.awaiting_confirmation, "D trusts nobody: {status:?}");
    assert!(d.hub.registry().get("linear").await.unwrap().is_none());
    assert_eq!(value_of(&d, "linear").await, None);
}

/// A machine the person declined here stays declined: another machine
/// confirming it changes nothing here.
#[tokio::test]
async fn a_machine_declined_here_gets_nothing_from_it() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("linear", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let c = machine(&relay, "dev-c").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.hub
        .handle_request(rein_protocol::McpRequest::ConfirmSyncMachine {
            device_id: "dev-c".into(),
            fingerprint: rein_protocol::mcp_sync::fingerprint(&c.public),
            send: false,
        })
        .await
        .unwrap();
    // B confirms C.
    b.sync.sync_now().await;
    confirm(&b, &c).await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    // A rotates the token: sealed to B, never to C.
    a.hub
        .upsert(server("linear", "npx", Some(token("two"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let status = a.sync.sync_now().await;
    assert!(status.confirm.is_empty(), "not asked again: {status:?}");
    assert!(
        relay
            .lock()
            .unwrap()
            .packets
            .values()
            .all(|(packet, _)| !(packet.sender_device_id == "dev-a"
                && packet.recipient_device_id == "dev-c"))
    );
}

/// ADR-136 rule 3, with both sides confirmed (review round 7): A confirms C
/// and C accepts A, so values flow between them; B, which trusts A but not
/// C, rotates its token: sealed to A only, A seals again what it applied,
/// and C opens it from A. With A offline C waits and says it waits on A.
/// Confirming C on B and B on C (which C asks about once B said it confirmed
/// it, naming B as the machine to accept here) ends the wait without A.
#[tokio::test]
async fn a_machine_gets_values_through_a_machine_both_trust() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    b.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    let c = machine(&relay, "dev-c").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    confirm(&c, &a).await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("one")));
    c.sync.sync_now().await;

    // B rotates the token: nothing of it is sealed to C by B.
    let b_sealed_to_c = || {
        relay.lock().unwrap().packets.values().any(|(packet, _)| {
            packet.sender_device_id == "dev-b" && packet.recipient_device_id == "dev-c"
        })
    };
    b.hub
        .upsert(server("github", "npx", Some(token("two"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    assert!(!b_sealed_to_c());
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(
        value_of(&c, "github").await,
        Some(token("two")),
        "through A"
    );

    // A is offline: B rotates again; C keeps running the version it has and
    // says whom it waits on.
    b.hub
        .upsert(server("github", "npx", Some(token("three"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 1, "{status:?}");
    assert!(!status.awaiting_confirmation, "{status:?}");
    assert_eq!(status.waiting_on, vec!["dev-a laptop".to_owned()]);
    assert!(status.accept_here.is_empty(), "{status:?}");
    assert_eq!(value_of(&c, "github").await, Some(token("two")));

    // B asks about C, which lacks what B holds; the person confirms C on B.
    let status = b.sync.sync_now().await;
    assert!(
        status
            .confirm
            .iter()
            .any(|ask| ask.device_id == "dev-c" && ask.ask == McpSyncAsk::Send),
        "{status:?}"
    );
    confirm(&b, &c).await;
    b.sync.sync_now().await;
    assert!(!b_sealed_to_c(), "C does not open B's packets yet");
    // C learns B confirmed it, and asks to accept B: the wait names B as
    // the machine to accept here.
    let status = c.sync.sync_now().await;
    assert!(
        status
            .confirm
            .iter()
            .any(|ask| ask.device_id == "dev-b" && ask.ask == McpSyncAsk::Accept),
        "{status:?}"
    );
    assert_eq!(status.accept_here, vec!["dev-b laptop".to_owned()]);
    confirm(&c, &b).await;
    c.sync.sync_now().await;
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert_eq!(value_of(&c, "github").await, Some(token("three")), "from B");
    assert_eq!(status.waiting, 0, "{status:?}");
    assert!(status.waiting_on.is_empty());
}

/// Either order works (review round 7): the new computer may confirm the
/// other first. It still waits, naming the computer to accept it on; that
/// computer asks "Accept MCP secrets from …?" once it hears, and the secrets
/// flow once the person accepts there.
#[tokio::test]
async fn either_computer_may_confirm_the_other_first() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let c = machine(&relay, "dev-c").await;
    confirm(&c, &a).await;
    let status = c.sync.sync_now().await;
    assert_eq!(status.waiting, 1);
    assert!(status.awaiting_confirmation, "{status:?}");
    assert_eq!(status.confirm_on, vec!["dev-a laptop".to_owned()]);
    // The waiting server names A, which holds its revision (review round 8).
    let views = c.hub.list_servers().await.unwrap();
    let wait = views[0].sync.clone().unwrap().wait.unwrap();
    assert_eq!(wait.confirm_on, vec!["dev-a laptop".to_owned()]);
    assert!(wait.accept_here.is_empty() && wait.waiting_on.is_empty());
    let status = a.sync.sync_now().await;
    let asks: Vec<_> = status
        .confirm
        .iter()
        .filter(|ask| ask.device_id == "dev-c")
        .collect();
    assert_eq!(asks.len(), 1, "{status:?}");
    assert_eq!(asks[0].ask, McpSyncAsk::Accept, "C confirmed A");
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    assert!(!status.awaiting_confirmation, "{status:?}");
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));
}

/// Review round 8: a statement this machine cannot open yet is kept, not
/// skipped. C read A's old key from the device list, then pulls the
/// statement A sealed with its new key; rein-connect serves it once. Once
/// C's list shows A's new key, C asks "Accept MCP secrets from A?". The
/// same for a machine rein-connect did not list yet when C read the list.
#[tokio::test]
async fn a_statement_sealed_with_a_key_this_machine_has_not_seen_yet_still_asks() {
    let relay = relay();
    let mut a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    let c = machine(&relay, "dev-c").await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    c.sync.sync_now().await;
    let old = a.public;
    rekey(&relay, &mut a).await;
    confirm(&a, &c).await;
    a.sync.sync_now().await;
    confirm(&b, &c).await;
    b.sync.sync_now().await;
    // C reads the list while it still shows A's old key and no B; both are
    // listed as they are by the time its pull is answered.
    let new = a.public;
    let b_listed = {
        let mut relay = relay.lock().unwrap();
        relay.devices.get_mut("dev-a").unwrap().1 = old;
        relay.devices.remove("dev-b").unwrap()
    };
    let during = Arc::clone(&relay);
    c.api.during_pull(Box::new(move || {
        Box::pin(async move {
            let mut relay = during.lock().unwrap();
            relay.devices.get_mut("dev-a").unwrap().1 = new;
            relay.devices.insert("dev-b".to_owned(), b_listed);
        })
    }));
    let status = c.sync.sync_now().await;
    assert!(status.confirm.is_empty(), "{status:?}");
    assert!(a.sync.sync_now().await.confirm.is_empty(), "A told C");

    // The next sync reads the list again; rein-connect does not serve the
    // statements again, and C asks about both.
    let status = c.sync.sync_now().await;
    let mut asks: Vec<_> = status
        .confirm
        .iter()
        .map(|ask| (ask.device_id.as_str(), ask.ask, ask.fingerprint.clone()))
        .collect();
    asks.sort_by(|x, y| x.0.cmp(y.0));
    assert_eq!(
        asks,
        vec![
            (
                "dev-a",
                McpSyncAsk::Accept,
                rein_protocol::mcp_sync::fingerprint(&a.public)
            ),
            (
                "dev-b",
                McpSyncAsk::Accept,
                rein_protocol::mcp_sync::fingerprint(&b.public)
            ),
        ],
        "{status:?}"
    );

    // Accepting A here is what makes the values flow.
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    confirm(&c, &a).await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));
}

#[tokio::test]
async fn an_old_revision_or_a_forged_definition_never_runs() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let first = relay
        .lock()
        .unwrap()
        .entries
        .values()
        .next()
        .unwrap()
        .clone();
    let first_packet = relay
        .lock()
        .unwrap()
        .packets
        .values()
        .find(|(packet, _)| packet.recipient_device_id == "dev-b")
        .unwrap()
        .0
        .clone();
    a.hub
        .upsert(server("github", "npx", Some(token("two"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("two")));

    // rein-connect serves the first revision and its packet again.
    {
        let mut relay = relay.lock().unwrap();
        relay.replay.push(first.0.clone());
        relay.replay_packets.push(first_packet.clone());
    }
    b.sync.sync_now().await;
    assert_eq!(
        value_of(&b, "github").await,
        Some(token("two")),
        "no rollback"
    );

    // rein-connect writes a definition of its own, at a newer revision: no
    // machine sealed values for it, so it waits and never runs.
    {
        let mut relay = relay.lock().unwrap();
        let (mut forged, _) = relay.entries.values().next().unwrap().clone();
        forged.revision += 1;
        if let Some(definition) = &mut forged.definition
            && let rein_protocol::McpTransportView::Stdio { command, .. } =
                &mut definition.transport
        {
            *command = "/tmp/evil".into();
        }
        forged.version = rein_mcp::sync::version_of(&forged.server_id, forged.definition.as_ref());
        relay.seq += 1;
        let seq = relay.seq;
        relay
            .entries
            .insert(forged.server_id.clone(), (forged.clone(), seq));
        // Even with an old packet relabelled for it.
        let mut relabelled = first_packet;
        relabelled.revision = forged.revision;
        relabelled.version = forged.version.clone();
        relay.replay_packets.push(relabelled);
    }
    let status = b.sync.sync_now().await;
    assert_eq!(command_of(&b, "github").await.as_deref(), Some("npx"));
    assert_eq!(status.waiting, 1);
}

#[tokio::test]
async fn the_same_server_on_two_machines_joins_and_a_different_one_waits_for_the_person() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    // Both had these before sync: the same github (same token too), two
    // different linears.
    a.hub
        .upsert(server("github", "npx", Some(token("same"))))
        .await
        .unwrap();
    b.hub
        .upsert(server("github", "npx", Some(token("same"))))
        .await
        .unwrap();
    a.hub.upsert(server("linear", "npx", None)).await.unwrap();
    b.hub.upsert(server("linear", "uvx", None)).await.unwrap();
    // B turned github's MCP Apps off before the join (ADR-149).
    b.hub.set_apps_enabled("github", false).await.unwrap();

    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    // github joined: one id everywhere, the value as it was.
    let a_id = a.hub.registry().get("github").await.unwrap().unwrap().id;
    let b_record = b.hub.registry().get("github").await.unwrap().unwrap();
    assert_eq!(b_record.id, a_id);
    assert_eq!(value_of(&b, "github").await, Some(token("same")));
    // The switch went with B's server to its new id; A's is untouched.
    assert!(!b.hub.apps_enabled("github").await, "B's apps stay off");
    assert!(a.hub.apps_enabled("github").await, "A's apps stay on");
    // linear differs: B keeps running its own and asks.
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    let conflict = &status.conflicts[0];
    assert_eq!(conflict.kind, McpSyncConflictKind::SameName);
    assert_eq!(command_of(&b, "linear").await.as_deref(), Some("uvx"));

    // Keep both: B's goes out under another name, and A's arrives.
    b.hub
        .handle_request(rein_protocol::McpRequest::ResolveSync {
            conflict_id: conflict.id.clone(),
            resolution: McpSyncResolution::KeepBoth {
                name: "linear-uv".into(),
            },
        })
        .await
        .unwrap();
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(command_of(&b, "linear").await.as_deref(), Some("npx"));
    assert_eq!(command_of(&a, "linear-uv").await.as_deref(), Some("uvx"));
    assert!(b.sync.sync_now().await.conflicts.is_empty());
}

#[tokio::test]
async fn a_change_another_machine_made_first_is_kept_for_the_person() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;

    // Both change it before either syncs; A gets there first.
    a.hub
        .upsert(server("github", "npx-a", Some(token("a"))))
        .await
        .unwrap();
    b.hub
        .upsert(server("github", "npx-b", Some(token("b"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(command_of(&b, "github").await.as_deref(), Some("npx-a"));
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    assert_eq!(
        status.conflicts[0].kind,
        McpSyncConflictKind::ChangedElsewhere
    );

    // Keep this computer's: B's change goes out and reaches A.
    b.hub
        .handle_request(rein_protocol::McpRequest::ResolveSync {
            conflict_id: status.conflicts[0].id.clone(),
            resolution: McpSyncResolution::KeepMine,
        })
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(command_of(&a, "github").await.as_deref(), Some("npx-b"));
    assert_eq!(value_of(&a, "github").await, Some(token("b")));
}

#[tokio::test]
async fn nothing_is_sent_while_the_switch_is_off_and_a_new_session_starts_over() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    relay.lock().unwrap().on = false;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Off);
    assert_eq!(relay.lock().unwrap().pushes, 0);

    {
        let mut relay = relay.lock().unwrap();
        relay.on = true;
        relay.revision += 1;
    }
    a.sync.library_sync_changed("session dev-a", true, Some(2));
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    assert_eq!(relay.lock().unwrap().pushes, 1);

    // The same account signed in again on this computer: a new session
    // starts over (it pulls from the beginning), but what this machine holds
    // of the account is still the account's, so nothing is sent again.
    *a.api.session.lock().unwrap() = Some("session again".into());
    a.sync.follow_session().await.unwrap();
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    assert_eq!(relay.lock().unwrap().pushes, 1, "nothing went out again");
}

#[tokio::test]
async fn servers_from_before_sync_go_out_once_and_settle() {
    let relay = relay();
    let a = machine_with(
        &relay,
        "dev-a",
        vec![server("github", "npx", Some(token("same")))],
    )
    .await;
    let b = machine_with(
        &relay,
        "dev-b",
        vec![server("github", "npx", Some(token("same")))],
    )
    .await;
    trust_all(&[&a, &b]).await;
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert!(status.conflicts.is_empty(), "{status:?}");
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    let after = relay.lock().unwrap().pushes;
    // At most one more push: A sealing B's packet for the joined server.
    assert!(
        after <= pushes + 1,
        "{pushes} then {after}: something keeps going out"
    );
    assert_eq!(
        a.hub.registry().get("github").await.unwrap().unwrap().id,
        b.hub.registry().get("github").await.unwrap().unwrap().id
    );
}

/// Rule 2 (ADR-136): two machines rotate one server's token at once. The
/// definition is the same, so its version is too; they are still two edits.
/// rein-connect stores the first as the revision and refuses the second as
/// stale, the second machine keeps its token as a conflict, and every
/// machine ends with the same token: the one that won.
#[tokio::test]
async fn two_token_only_edits_at_once_are_two_edits_and_one_wins_everywhere() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    let c = machine(&relay, "dev-c").await;
    trust_all(&[&a, &b, &c]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("one")));
    assert_eq!(value_of(&c, "github").await, Some(token("one")));

    // B and C both rotate the token, nothing else, before either syncs.
    b.hub
        .upsert(server("github", "npx", Some(token("b"))))
        .await
        .unwrap();
    c.hub
        .upsert(server("github", "npx", Some(token("c"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    let status = c.sync.sync_now().await;
    // C lost: its token is kept for the person, B's is in use.
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    assert_eq!(
        status.conflicts[0].kind,
        McpSyncConflictKind::ChangedElsewhere
    );
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
        c.sync.sync_now().await;
    }
    assert_eq!(value_of(&a, "github").await, Some(token("b")));
    assert_eq!(value_of(&b, "github").await, Some(token("b")));
    assert_eq!(value_of(&c, "github").await, Some(token("b")));
    // rein-connect holds one edit for the revision, and every packet
    // stored for it belongs to that edit.
    let relay = relay.lock().unwrap();
    let (entry, _) = relay.entries.values().next().unwrap();
    assert_eq!(entry.revision, 2);
    assert!(
        relay
            .packets
            .values()
            .all(|(packet, _)| packet.edit_id == entry.edit_id)
    );
}

/// Rule 5 (ADR-136): a server removed while its push is out stays removed.
/// The push is taken, its answer finds the removal, and a removal follows,
/// both for a server never synced before (its first push) and for one that
/// was.
#[tokio::test]
async fn a_removal_made_while_the_push_is_out_still_reaches_the_others() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;

    // First push of a new server; removed while it is out.
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    let hub = Arc::clone(&a.hub);
    a.api.during_push(Box::new(move || {
        Box::pin(async move { hub.remove("github").await.unwrap() })
    }));
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(
        b.hub.registry().get("github").await.unwrap().is_none(),
        "the removal followed the first push"
    );
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.deleted)
    );

    // A synced server changed, then removed while that change is out.
    a.hub
        .upsert(server("linear", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "linear").await, Some(token("one")));
    a.hub
        .upsert(server("linear", "npx", Some(token("two"))))
        .await
        .unwrap();
    let hub = Arc::clone(&a.hub);
    a.api.during_push(Box::new(move || {
        Box::pin(async move { hub.remove("linear").await.unwrap() })
    }));
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(b.hub.registry().get("linear").await.unwrap().is_none());
    // Nothing is left to send, so nothing keeps waking.
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes);
}

/// Review round 8: a machine passes on a removal it never had the server
/// for. C got B's server through D. B removes it; D is offline, and the
/// person then pairs A with B and with C. A never held the server, but the
/// removal B sealed for it is recorded there and passed on to C, for which
/// A is the only machine both trust: C stops running it.
#[tokio::test]
async fn a_removal_reaches_a_machine_through_one_that_never_held_the_server() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    let c = machine(&relay, "dev-c").await;
    let d = machine(&relay, "dev-d").await;
    pair(&b, &d).await;
    pair(&d, &c).await;
    b.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    for _ in 0..3 {
        b.sync.sync_now().await;
        d.sync.sync_now().await;
        c.sync.sync_now().await;
    }
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));
    assert!(a.hub.registry().get("linear").await.unwrap().is_none());

    // B removes it; D does not come online again.
    b.hub.remove("linear").await.unwrap();
    b.sync.sync_now().await;
    pair(&a, &b).await;
    pair(&a, &c).await;
    for _ in 0..3 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
        c.sync.sync_now().await;
    }
    assert!(
        a.hub.registry().get("linear").await.unwrap().is_none(),
        "A never runs it"
    );
    assert!(
        c.hub.registry().get("linear").await.unwrap().is_none(),
        "C removed it through A"
    );
    assert_eq!(c.sync.sync_status().waiting, 0);
}

/// Review round 5: a push's answer is recorded in one write. A removes a
/// server while its first push is out; rein-connect takes the push, and A
/// crashes right after recording the answer. The removal still goes out
/// after the restart. Before, A cleared the edit that was out in one write
/// and recorded the revision in another: a crash between them left a
/// removal of a server that never synced, with nothing out, which the next
/// sync dropped, so B went on to run the server.
#[tokio::test]
async fn a_removal_survives_a_crash_while_its_push_answer_is_recorded() {
    let relay = relay();
    let mut a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    let hub = Arc::clone(&a.hub);
    a.api.during_push(Box::new(move || {
        Box::pin(async move { hub.remove("github").await.unwrap() })
    }));
    a.sync.crash_after_next_commit();
    a.sync.sync_now().await;
    restart(&mut a).await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(
        b.hub.registry().get("github").await.unwrap().is_none(),
        "the removal reached B"
    );
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.deleted)
    );
}

/// Rule 5 (ADR-136): a removal pulled while a change of this machine's is
/// still unsent is kept, not dropped as the cursor moves past it: once that
/// change is answered (refused as stale, and kept as a conflict) the removal
/// applies here too.
#[tokio::test]
async fn a_removal_pulled_during_an_unsent_change_applies_once_it_settles() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert!(b.hub.registry().get("github").await.unwrap().is_some());

    // A removes it everywhere.
    a.hub.remove("github").await.unwrap();
    a.sync.sync_now().await;
    // B changes it while its pull (which carries the removal) is out.
    let hub = Arc::clone(&b.hub);
    b.api.during_pull(Box::new(move || {
        Box::pin(async move {
            hub.upsert(server("github", "npx-b", Some(token("b"))))
                .await
                .unwrap();
        })
    }));
    b.sync.sync_now().await;
    // B's change goes out, loses to the removal, and is kept for the
    // person; the removal applies.
    let status = b.sync.sync_now().await;
    assert!(
        b.hub.registry().get("github").await.unwrap().is_none(),
        "{status:?}"
    );
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    assert_eq!(
        status.conflicts[0].kind,
        McpSyncConflictKind::ChangedElsewhere
    );
}

/// Rule 3 (ADR-136): a removal rein-connect writes on its own deletes
/// nothing. Without a packet sealed by one of the account's machines for
/// exactly that removal (or with an old packet relabelled for it), the
/// server and its only local copy of the secret stay, and it keeps running.
#[tokio::test]
async fn a_removal_rein_connect_forged_deletes_nothing() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("one")));
    let old_packet = relay
        .lock()
        .unwrap()
        .packets
        .values()
        .find(|(packet, _)| packet.recipient_device_id == "dev-b")
        .unwrap()
        .0
        .clone();

    // rein-connect turns the server into a removal at a newer revision, and
    // serves an old packet relabelled for it.
    {
        let mut relay = relay.lock().unwrap();
        let (mut tombstone, _) = relay.entries.values().next().unwrap().clone();
        tombstone.revision += 1;
        tombstone.definition = None;
        tombstone.deleted = true;
        tombstone.edit_id = "forged".into();
        tombstone.version = rein_mcp::sync::version_of(&tombstone.server_id, None);
        relay.seq += 1;
        let seq = relay.seq;
        relay
            .entries
            .insert(tombstone.server_id.clone(), (tombstone.clone(), seq));
        let mut relabelled = old_packet;
        relabelled.revision = tombstone.revision;
        relabelled.version = tombstone.version.clone();
        relabelled.edit_id = tombstone.edit_id.clone();
        relay.replay_packets.push(relabelled);
    }
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(command_of(&b, "github").await.as_deref(), Some("npx"));
    assert_eq!(value_of(&b, "github").await, Some(token("one")));
}

/// Rule 1 (ADR-136): servers that came from one account never go to
/// another. Signing this computer in to a second account removes what it
/// downloaded from the first, values included, and sends only its own
/// servers; signing back in to the first brings them back.
#[tokio::test]
async fn another_account_never_gets_the_first_accounts_servers_or_values() {
    let first = relay();
    let a = machine(&first, "dev-a").await;
    let b = machine(&first, "dev-b").await;
    trust_all(&[&a, &b]).await;
    // B's github reaches A; A has its own linear.
    b.hub
        .upsert(server("github", "npx", Some(token("first"))))
        .await
        .unwrap();
    a.hub
        .upsert(server("linear", "npx", Some(token("mine"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "github").await, Some(token("first")));

    // A signs in to another account, on its own relay.
    let second = relay();
    second.lock().unwrap().devices.insert(
        "dev-a".into(),
        first.lock().unwrap().devices["dev-a"].clone(),
    );
    a.api.sign_in("user-2", &second, "session a/user-2");
    a.sync.follow_session().await.unwrap();
    let status = a.sync.sync_now().await;
    assert_eq!(status.state, McpSyncState::Synced, "{status:?}");
    // The first account's server and its value are gone from this computer.
    assert!(a.hub.registry().get("github").await.unwrap().is_none());
    assert!(!a.secrets.values().contains(&token("first")));
    // The second account got this computer's own server, and nothing else.
    {
        let second = second.lock().unwrap();
        let names: Vec<&str> = second
            .entries
            .values()
            .map(|(entry, _)| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["linear"]);
        let stored = format!("{:?}{:?}", second.entries, second.packets);
        assert!(!stored.contains("github"));
    }

    // Back to the first account: its servers come back.
    a.api.sign_in(USER, &first, "session a/user-1 again");
    a.sync.follow_session().await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "github").await, Some(token("first")));
}

/// Rule 4 (ADR-136): two machines that had a server of the same name with
/// the same definition but different tokens are not the same server. Both
/// are kept for the person: each machine keeps running its own, and
/// nothing is joined or overwritten.
#[tokio::test]
async fn same_named_servers_with_different_values_are_both_kept_for_the_person() {
    let relay = relay();
    let a = machine_with(
        &relay,
        "dev-a",
        vec![server("github", "npx", Some(token("a")))],
    )
    .await;
    let b = machine_with(
        &relay,
        "dev-b",
        vec![server("github", "npx", Some(token("b")))],
    )
    .await;
    trust_all(&[&a, &b]).await;
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    assert_eq!(status.conflicts[0].kind, McpSyncConflictKind::SameName);
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
    }
    assert_eq!(value_of(&a, "github").await, Some(token("a")));
    assert_eq!(value_of(&b, "github").await, Some(token("b")));
    assert_ne!(
        a.hub.registry().get("github").await.unwrap().unwrap().id,
        b.hub.registry().get("github").await.unwrap().unwrap().id,
        "not joined"
    );
}

/// Rule 4 (ADR-136): "Keep this computer's" puts this machine's server in
/// the synced one's place with its share grants, and a write that fails on
/// the way loses nothing: the original server and its value are still
/// there, still running.
#[tokio::test]
async fn keeping_this_computers_server_moves_its_shares_and_a_failed_write_loses_nothing() {
    let relay = relay();
    let a = machine_with(
        &relay,
        "dev-a",
        vec![server("linear", "npx", Some(token("a")))],
    )
    .await;
    let b = machine_with(
        &relay,
        "dev-b",
        vec![server("linear", "npx", Some(token("b")))],
    )
    .await;
    trust_all(&[&a, &b]).await;
    let local = b.hub.registry().get("linear").await.unwrap().unwrap();
    b.hub
        .registry()
        .put_share(&rein_mcp::registry::ShareRecord {
            server_id: local.id.clone(),
            machine: HostId::new("host_phone"),
            policy: rein_protocol::McpSharePolicy::default(),
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    // B turned its server's MCP Apps off (ADR-149).
    b.hub.set_apps_enabled("linear", false).await.unwrap();
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    let conflict = status.conflicts[0].clone();
    let resolve = || {
        b.hub
            .handle_request(rein_protocol::McpRequest::ResolveSync {
                conflict_id: conflict.id.clone(),
                resolution: McpSyncResolution::KeepMine,
            })
    };

    // The keychain refuses the write: nothing is lost.
    b.secrets.refuse_writes(true);
    assert!(resolve().await.is_err());
    b.secrets.refuse_writes(false);
    let still = b.hub.registry().get("linear").await.unwrap().unwrap();
    assert_eq!(still.id, local.id);
    assert_eq!(value_of(&b, "linear").await, Some(token("b")));
    assert_eq!(b.hub.registry().list_shares().await.unwrap().len(), 1);
    assert!(!b.hub.apps_enabled("linear").await);

    // It goes through: the synced id, this computer's value, its share.
    resolve().await.unwrap();
    let a_id = a.hub.registry().get("linear").await.unwrap().unwrap().id;
    let kept = b.hub.registry().get("linear").await.unwrap().unwrap();
    assert_eq!(kept.id, a_id);
    assert_eq!(value_of(&b, "linear").await, Some(token("b")));
    let shares = b.hub.registry().list_shares().await.unwrap();
    assert_eq!(shares.len(), 1);
    assert_eq!(shares[0].server_id, a_id, "the share moved with it");
    assert!(
        !b.hub.apps_enabled("linear").await,
        "the apps switch moved with it"
    );
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "linear").await, Some(token("b")));
    assert_eq!(
        b.hub
            .registry()
            .apps_off()
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![format!("local:{a_id}")],
        "no row is left under the old id"
    );
    assert!(a.hub.apps_enabled("linear").await, "A's apps stay on");
}

/// Rule 4 (ADR-136): a replace a crash interrupted is finished or undone
/// when sync starts again, so one of the two servers is always whole and
/// no orphaned value stays behind: both sides' references are recorded as
/// loose before anything is written, and the ones no registry row
/// references are deleted at start.
#[tokio::test]
async fn an_interrupted_replace_is_finished_or_undone_on_the_next_start() {
    let relay = relay();
    let b = machine(&relay, "dev-b").await;
    b.hub
        .upsert(server("linear", "npx", Some(token("old"))))
        .await
        .unwrap();
    let old = b.hub.registry().get("linear").await.unwrap().unwrap();
    let new = rein_mcp::sync::record_from(
        "srv_synced",
        &rein_mcp::sync::definition_of(&old),
        old.created_at,
        Utc::now(),
    );
    let new_secret = new.transport.secrets()[0].secret_id.clone();
    let old_secret = old.transport.secrets()[0].secret_id.clone();
    let both = vec![new_secret.clone(), old_secret.clone()];
    let store = rein_mcp::sync_store::SyncStore::open(b.registry.pool())
        .await
        .unwrap();
    let reopen = || {
        McpSync::open(
            Arc::clone(&b.hub),
            &b.registry,
            Some(Arc::clone(&b.api) as Arc<dyn McpSyncApi>),
            key(),
        )
    };

    // Crashed after writing the new value, before the registry step: the
    // original stays, the value written ahead goes.
    store.put_loose(&both).await.unwrap();
    b.secrets.put(&new_secret, &token("new")).unwrap();
    let _sync = reopen().await.unwrap();
    assert_eq!(
        b.hub.registry().get("linear").await.unwrap().unwrap().id,
        old.id
    );
    assert_eq!(value_of(&b, "linear").await, Some(token("old")));
    assert_eq!(b.secrets.get(&new_secret).unwrap(), None);
    assert!(store.loose().await.unwrap().is_empty());

    // Crashed after the registry step, before the old value was deleted:
    // the new one stays, the old value goes.
    store.put_loose(&both).await.unwrap();
    b.secrets.put(&new_secret, &token("new")).unwrap();
    b.hub.registry().replace(&old.id, &new).await.unwrap();
    let _sync = reopen().await.unwrap();
    assert_eq!(
        b.hub.registry().get("linear").await.unwrap().unwrap().id,
        "srv_synced"
    );
    assert_eq!(value_of(&b, "linear").await, Some(token("new")));
    assert!(!b.secrets.values().contains(&token("old")));
    assert!(store.loose().await.unwrap().is_empty());
}

/// A server with two secret values, `TOKEN` and `OTHER`, both from `tag`.
fn two_values(tag: &str) -> McpServerInput {
    McpServerInput {
        transport: McpTransportInput::Stdio {
            command: "npx".into(),
            args: Vec::new(),
            cwd: None,
            env: ["TOKEN", "OTHER"]
                .into_iter()
                .map(|name| McpSecretInput {
                    name: name.into(),
                    value: Some(token(&format!("{tag}-{name}"))),
                })
                .collect(),
        },
        ..server("github", "npx", None)
    }
}

/// The values of every secret of the server named `name` on `machine`.
async fn values_of(machine: &Machine, name: &str) -> Vec<Option<String>> {
    let record = machine.hub.registry().get(name).await.unwrap().unwrap();
    record
        .transport
        .secrets()
        .iter()
        .map(|secret| machine.secrets.get(&secret.secret_id).unwrap())
        .collect()
}

/// Review round 5: credentials never mix. B runs github with two values;
/// A rotates both. B's keychain takes the first write and refuses the
/// second: B keeps running the old pair, whole, and nothing written ahead
/// stays behind after a restart. Once the keychain works, B gets the new
/// pair. Before, sync wrote into the references the server runs with: B ran
/// with the new TOKEN and the old OTHER.
#[tokio::test]
async fn a_rotation_the_keychain_refuses_halfway_never_mixes_values() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let mut b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub.upsert(two_values("one")).await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let old = values_of(&b, "github").await;
    assert_eq!(
        old,
        vec![Some(token("one-OTHER")), Some(token("one-TOKEN"))],
        "env is kept sorted by name"
    );

    a.hub.upsert(two_values("two")).await.unwrap();
    a.sync.sync_now().await;
    b.secrets.refuse_after(1);
    b.sync.sync_now().await;
    assert_eq!(values_of(&b, "github").await, old, "the old pair, whole");
    b.secrets.refuse_after(-1);
    restart(&mut b).await;
    let held = b.secrets.values();
    assert!(
        !held.contains(&token("two-OTHER")) && !held.contains(&token("two-TOKEN")),
        "nothing written ahead stays"
    );
    b.sync.sync_now().await;
    assert_eq!(
        values_of(&b, "github").await,
        vec![Some(token("two-OTHER")), Some(token("two-TOKEN"))]
    );
    // Only the pair in use is held: the old values went.
    assert_eq!(b.secrets.values().len(), 2);

    // Edited on B with the values kept: they stay, wherever sync put them.
    b.hub
        .upsert(McpServerInput {
            tags: vec!["work".into()],
            transport: McpTransportInput::Stdio {
                command: "npx".into(),
                args: Vec::new(),
                cwd: None,
                env: ["TOKEN", "OTHER"]
                    .into_iter()
                    .map(|name| McpSecretInput {
                        name: name.into(),
                        value: None,
                    })
                    .collect(),
            },
            ..two_values("unused")
        })
        .await
        .unwrap();
    assert_eq!(
        values_of(&b, "github").await,
        vec![Some(token("two-OTHER")), Some(token("two-TOKEN"))]
    );
}

/// Review round 5: a push never exceeds what rein-connect takes. A machine
/// with more servers than fit one request (its first migration) sends them
/// in several pushes, each answered and recorded on its own, and every
/// server reaches the other machine. Before, everything went in one
/// request, which rein-connect refused whole, every time.
/// Review round 6 (GPT P1 hub.rs:502): a synced change runs once it is
/// committed, whatever becomes of the old values. The keychain refuses to
/// delete the old token: the server runs with the new one all the same, and
/// the old value is deleted by a later sync once the keychain lets it go.
#[tokio::test]
async fn a_change_runs_even_when_its_old_values_cannot_be_deleted_yet() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let running = || async {
        match b.hub.upstreams().config("github").await {
            Some(rein_mcp::upstream::UpstreamConfig::Stdio { env, .. }) => {
                env.get("TOKEN").cloned()
            }
            _ => None,
        }
    };
    assert_eq!(running().await, Some(token("one")));

    a.hub
        .upsert(server("github", "npx", Some(token("two"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.secrets
        .refuse_deletes
        .store(true, std::sync::atomic::Ordering::SeqCst);
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("two")));
    assert_eq!(
        running().await,
        Some(token("two")),
        "runs with the new token"
    );
    assert!(
        b.secrets.values().contains(&token("one")),
        "not deleted yet"
    );

    b.secrets
        .refuse_deletes
        .store(false, std::sync::atomic::Ordering::SeqCst);
    b.sync.sync_now().await;
    assert!(!b.secrets.values().contains(&token("one")), "deleted later");
    assert_eq!(b.secrets.values(), vec![token("two")]);
}

/// Review round 7 (GPT P1 sync.rs:1844): a keychain that fails reads right
/// after a sync write committed never leaves the server stopped with its new
/// revision recorded and nothing left to retry: it runs with the values the
/// write just stored, without reading them back.
#[tokio::test]
async fn a_change_runs_with_the_values_it_wrote_even_when_the_keychain_cannot_read_them_back() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    a.hub
        .upsert(server("github", "npx", Some(token("two"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.secrets
        .refuse_reads
        .store(true, std::sync::atomic::Ordering::SeqCst);
    b.sync.sync_now().await;
    let running = match b.hub.upstreams().config("github").await {
        Some(rein_mcp::upstream::UpstreamConfig::Stdio { env, .. }) => env.get("TOKEN").cloned(),
        _ => None,
    };
    b.secrets
        .refuse_reads
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(running, Some(token("two")), "runs with the new token");
    assert_eq!(value_of(&b, "github").await, Some(token("two")));
}

/// Review round 6 (GPT P1 sync.rs:469): a server whose values are near the
/// limit, sealed to many machines, is more than one request: its definition
/// goes first and its packets in the pushes after it, each within the
/// relay's limit. When a later push fails, what the earlier ones carried
/// stays recorded (the definition is not sent again) and the machines still
/// lacking the values get them as needs.
#[tokio::test]
async fn a_server_sealed_to_many_machines_goes_out_in_several_pushes() {
    let relay = relay();
    relay.lock().unwrap().max_body = Some(rein_mcp::sync::MAX_PUSH_BYTES);
    let a = machine(&relay, "dev-a").await;
    let machines: Vec<String> = (0..80).map(|n| format!("dev-{n:02}")).collect();
    for id in &machines {
        let public = rein_mcp::seal::public_key(&key());
        relay
            .lock()
            .unwrap()
            .devices
            .insert(id.clone(), (format!("{id} laptop"), public));
        a.hub
            .handle_request(rein_protocol::McpRequest::ConfirmSyncMachine {
                device_id: id.clone(),
                fingerprint: rein_protocol::mcp_sync::fingerprint(&public),
                send: true,
            })
            .await
            .unwrap();
    }
    a.hub
        .upsert(server(
            "big",
            "npx",
            Some(format!("tok-big-{}", "q9".repeat(22_000))),
        ))
        .await
        .unwrap();
    let id = a.hub.registry().get("big").await.unwrap().unwrap().id;
    a.api
        .fail_push
        .store(2, std::sync::atomic::Ordering::SeqCst);
    a.sync.sync_now().await;
    let sealed_to = |relay: &Arc<Mutex<Relay>>| {
        relay
            .lock()
            .unwrap()
            .packets
            .keys()
            .filter(|(server, _)| *server == id)
            .count()
    };
    let first = sealed_to(&relay);
    assert!(
        relay.lock().unwrap().entries.contains_key(&id),
        "the definition went in the first push"
    );
    assert!(
        first > 0 && first < machines.len(),
        "{first} packets so far"
    );

    for _ in 0..3 {
        a.sync.sync_now().await;
    }
    assert_eq!(sealed_to(&relay), machines.len(), "every machine has it");
    let relay = relay.lock().unwrap();
    assert_eq!(
        relay.acks.iter().filter(|ack| ack.server_id == id).count(),
        1,
        "the definition went once"
    );
}

#[tokio::test]
async fn a_migration_larger_than_one_push_goes_out_in_several() {
    let relay = relay();
    relay.lock().unwrap().max_body = Some(rein_mcp::sync::MAX_PUSH_BYTES + 64 * 1024);
    let big = |n: usize| {
        server(
            &format!("srv-{n:03}"),
            "npx",
            Some(format!("tok-{n}-{}", "q9".repeat(20_000))),
        )
    };
    let a = machine_with(&relay, "dev-a", (0..100).map(big).collect()).await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.sync.sync_now().await;
    {
        let relay = relay.lock().unwrap();
        assert!(relay.pushes > 1, "several pushes");
        assert_eq!(relay.entries.len(), 100, "all of them taken");
    }
    b.sync.sync_now().await;
    assert_eq!(b.hub.registry().list().await.unwrap().len(), 100);
    assert_eq!(
        value_of(&b, "srv-042").await,
        Some(format!("tok-42-{}", "q9".repeat(20_000)))
    );
    // Every push was answered: nothing is left to send.
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes);
}

/// Rule 8 (ADR-136): a need nobody here can meet (a machine nobody
/// confirmed) and a machine waiting for values nobody sends yet leave
/// nothing to send, so neither daemon wakes itself to sync again; it waits
/// for its timer or a notice.
#[tokio::test]
async fn an_unmet_need_or_a_waiting_machine_does_not_keep_syncing() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    a.hub
        .upsert(server("linear", "npx", Some(token("lin"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    let c = machine(&relay, "dev-c").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(a.sync.sync_status().confirm.len(), 1);
    assert!(!a.sync.has_unsent().await, "an unmet need wakes nothing");
    assert!(!c.sync.has_unsent().await, "waiting wakes nothing");
    let pulls = relay.lock().unwrap().pulls;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pulls, pulls + 2);
    assert!(!a.sync.has_unsent().await);

    // Once the person confirms C (and C opens A's packets), A has something
    // to send, and sends it.
    pair(&a, &c).await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    assert!(a.sync.has_unsent().await, "C opens A's packets now");
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    assert_eq!(value_of(&c, "linear").await, Some(token("lin")));
    assert!(!a.sync.has_unsent().await);
}

/// Rule 8 (ADR-136): one server whose value is missing here, or whose values
/// do not fit a packet, is held back on its own: the others still sync, the
/// sync still succeeds, the page says which server is held back, and it does
/// not make the daemon sync again and again.
#[tokio::test]
async fn a_server_that_cannot_be_sealed_is_held_back_alone() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    for name in ["big", "gone", "small"] {
        a.hub
            .upsert(server(name, "npx", Some(token(name))))
            .await
            .unwrap();
    }
    // Written behind the hub's back: too large for a packet, and missing.
    let record = |name: &'static str| {
        let hub = Arc::clone(&a.hub);
        async move { hub.registry().get(name).await.unwrap().unwrap() }
    };
    let big = record("big").await;
    a.secrets
        .put(
            &big.transport.secrets()[0].secret_id,
            &"x".repeat(70 * 1024),
        )
        .unwrap();
    let gone = record("gone").await;
    a.secrets
        .delete(&gone.transport.secrets()[0].secret_id)
        .unwrap();

    let status = a.sync.sync_now().await;
    assert_eq!(status.state, McpSyncState::Synced, "{status:?}");
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "small").await, Some(token("small")));
    assert!(b.hub.registry().get("big").await.unwrap().is_none());
    assert!(b.hub.registry().get("gone").await.unwrap().is_none());
    let views = a.hub.list_servers().await.unwrap();
    let held: Vec<&str> = views
        .iter()
        .filter(|view| view.sync.as_ref().is_some_and(|sync| sync.held_back))
        .map(|view| view.name.as_str())
        .collect();
    assert_eq!(held, vec!["big", "gone"]);
    // Nothing more goes out for them until they change.
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes);

    // Values too large for a packet are refused when they are saved.
    assert!(
        a.hub
            .upsert(server("huge", "npx", Some("y".repeat(60 * 1024))))
            .await
            .is_err()
    );
}

/// Rule 9 (ADR-136): the relay's notice that the account's devices changed
/// wakes MCP sync, but only for the session sync belongs to.
#[tokio::test]
async fn a_device_notice_wakes_sync_only_for_its_session() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    assert!(!a.sync.devices_changed("session someone else"));
    assert!(a.sync.devices_changed("session dev-a"));
}

/// A sync runs only at a switch revision it read itself (ADR-135, review
/// round 1's pre-existing note): when a newer switch notice lands while the
/// read is out, the read's answer is older than what the daemon knows, so
/// the sync stops there and the notice's own sync follows, rather than
/// pushing at the notice's revision.
#[tokio::test]
async fn a_newer_notice_during_the_switch_read_stops_that_sync() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    // The switch moves to revision 2 while A's read (answered 1) is out.
    let sync = Arc::downgrade(&a.sync);
    let moved = Arc::clone(&relay);
    a.api.during_switch(Box::new(move || {
        Box::pin(async move {
            moved.lock().unwrap().revision = 2;
            if let Some(sync) = sync.upgrade() {
                sync.library_sync_changed("session dev-a", true, Some(2));
            }
        })
    }));
    a.sync.sync_now().await;
    assert_eq!(
        relay.lock().unwrap().pushes,
        0,
        "nothing went out at a revision not read"
    );
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    assert_eq!(relay.lock().unwrap().pushes, 1);
}

/// Rule 1 (review round 2): a server from another machine is written with
/// the row that says so in one transaction. A crash right after the
/// registry write leaves both, so signing in to another account still
/// removes the server and its value rather than sending them there.
#[tokio::test]
async fn a_crash_after_a_download_never_turns_it_into_this_computers_own() {
    let first = relay();
    let mut a = machine(&first, "dev-a").await;
    let b = machine(&first, "dev-b").await;
    trust_all(&[&a, &b]).await;
    b.hub
        .upsert(server("github", "npx", Some(token("first"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.crash_after_next_commit();
    a.sync.sync_now().await;
    restart(&mut a).await;
    assert_eq!(value_of(&a, "github").await, Some(token("first")));

    let second = relay();
    second.lock().unwrap().devices.insert(
        "dev-a".into(),
        first.lock().unwrap().devices["dev-a"].clone(),
    );
    a.api.sign_in("user-2", &second, "session a/user-2");
    a.sync.follow_session().await.unwrap();
    a.sync.sync_now().await;
    assert!(a.hub.registry().get("github").await.unwrap().is_none());
    assert!(!a.secrets.values().contains(&token("first")));
    let stored = format!("{:?}", second.lock().unwrap().entries);
    assert!(!stored.contains("github"), "{stored}");
}

/// Rule 1 (review round 2): "Keep both" on a server that came from the
/// account keeps that provenance on the copy, so the copy and its token
/// never reach another account this computer signs in to.
#[tokio::test]
async fn a_copy_kept_from_the_account_never_reaches_another_account() {
    let first = relay();
    let a = machine(&first, "dev-a").await;
    let b = machine(&first, "dev-b").await;
    trust_all(&[&a, &b]).await;
    b.hub
        .upsert(server("github", "npx", Some(token("one"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    // Both change it; B first. A's change is kept as a conflict, and the
    // person keeps both.
    b.hub
        .upsert(server("github", "npx-b", Some(token("b"))))
        .await
        .unwrap();
    a.hub
        .upsert(server("github", "npx-a", Some(token("a"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    let status = a.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    a.hub
        .handle_request(rein_protocol::McpRequest::ResolveSync {
            conflict_id: status.conflicts[0].id.clone(),
            resolution: McpSyncResolution::KeepBoth {
                name: "github-mine".into(),
            },
        })
        .await
        .unwrap();
    assert_eq!(value_of(&a, "github-mine").await, Some(token("a")));
    a.sync.sync_now().await;

    let second = relay();
    second.lock().unwrap().devices.insert(
        "dev-a".into(),
        first.lock().unwrap().devices["dev-a"].clone(),
    );
    a.api.sign_in("user-2", &second, "session a/user-2");
    a.sync.follow_session().await.unwrap();
    a.sync.sync_now().await;
    assert!(a.hub.registry().get("github-mine").await.unwrap().is_none());
    assert!(!a.secrets.values().contains(&token("a")));
    let second = second.lock().unwrap();
    assert!(second.entries.is_empty(), "{:?}", second.entries);
}

/// Rule 4 (review round 2): the replace journal covers the whole step. A
/// crash right after the registry commit of "Keep this computer's" leaves
/// the replacement with its sync row and the conflict settled, so the next
/// sync sends it as the change it is, not as a new server that conflicts.
#[tokio::test]
async fn a_crash_after_a_replace_commits_finishes_it_without_a_new_edit() {
    let relay = relay();
    let a = machine_with(
        &relay,
        "dev-a",
        vec![server("linear", "npx", Some(token("a")))],
    )
    .await;
    let mut b = machine_with(
        &relay,
        "dev-b",
        vec![server("linear", "npx", Some(token("b")))],
    )
    .await;
    trust_all(&[&a, &b]).await;
    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    b.sync.crash_after_next_commit();
    assert!(
        b.hub
            .handle_request(rein_protocol::McpRequest::ResolveSync {
                conflict_id: status.conflicts[0].id.clone(),
                resolution: McpSyncResolution::KeepMine,
            })
            .await
            .is_err()
    );
    restart(&mut b).await;
    assert!(!b.secrets.values().contains(&token("a")));
    let status = b.sync.sync_now().await;
    assert!(status.conflicts.is_empty(), "{status:?}");
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "linear").await, Some(token("b")));
    let a_id = a.hub.registry().get("linear").await.unwrap().unwrap().id;
    assert_eq!(
        b.hub.registry().get("linear").await.unwrap().unwrap().id,
        a_id
    );
    let (entry, _) = relay.lock().unwrap().entries[&a_id].clone();
    assert_eq!(entry.revision, 2, "B's change, once: {entry:?}");
    assert_eq!(entry.updated_by.as_deref(), Some("dev-b"));
}

/// Rule 5 (review round 2): a server's first push is taken by rein-connect,
/// the person removes the server, and the answer is lost on the way back.
/// The removal is not dropped as "never synced": the next pull shows the
/// push was taken, the removal goes out after it, and the other machine
/// ends without the server.
#[tokio::test]
async fn a_removal_after_a_push_whose_answer_was_lost_still_reaches_the_others() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    let hub = Arc::clone(&a.hub);
    a.api.during_push(Box::new(move || {
        Box::pin(async move { hub.remove("github").await.unwrap() })
    }));
    a.api
        .lose_answer
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Offline);
    b.sync.sync_now().await;
    assert!(b.hub.registry().get("github").await.unwrap().is_some());

    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
    }
    assert!(b.hub.registry().get("github").await.unwrap().is_none());
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.deleted)
    );
    // Settled: nothing more goes out.
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes);

    // A push whose answer was lost and that rein-connect never took leaves
    // nothing behind: the removal is simply dropped.
    a.hub
        .upsert(server("linear", "npx", Some(token("l"))))
        .await
        .unwrap();
    relay.lock().unwrap().on = false;
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Off);
    relay.lock().unwrap().on = true;
    a.hub.remove("linear").await.unwrap();
    a.sync.library_sync_changed("session dev-a", true, Some(1));
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.name != "linear")
    );
}

/// Rule 5 (review round 3): a server's first push is still on its way to
/// rein-connect when the connection drops, the person removes the server,
/// the next pull shows nothing of it, and only then does the push land.
/// Nothing is decided from what that pull showed: the pull asks what
/// rein-connect decided for the edit, which is refused there and then, so
/// the late push is refused too and no machine ever runs the server.
#[tokio::test]
async fn a_first_push_landing_after_its_removal_was_settled_runs_nowhere() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    a.api
        .hold_push
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Offline);
    a.hub.remove("github").await.unwrap();
    a.sync.sync_now().await;
    let late = a.api.land_held();
    assert!(
        late.acks.iter().all(|ack| !ack.accepted),
        "an edit already refused is never stored: {late:?}"
    );
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
    }
    assert!(b.hub.registry().get("github").await.unwrap().is_none());
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.name != "github")
    );
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes, "settled");
}

/// Rule 5 (review round 3), the reviewer's sequence: the first push is taken
/// and its answer lost; the person removes the server; another machine
/// changes it (revision 2) after this machine's next pull read the clock and
/// before it read the definitions, so that pull shows nothing of the server.
/// The removal is not dropped for that. rein-connect's record says the edit
/// is revision 1, so the removal goes out as revision 2, and, like any
/// removal that reaches rein-connect after another machine's change, it is
/// refused as stale (rule 2): every machine ends with that change.
#[tokio::test]
async fn a_removal_is_settled_by_the_relays_record_not_by_what_a_pull_showed() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    let hub = Arc::clone(&a.hub);
    a.api.during_push(Box::new(move || {
        Box::pin(async move { hub.remove("github").await.unwrap() })
    }));
    a.api
        .lose_answer
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Offline);
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("a")));
    let id = b.hub.registry().get("github").await.unwrap().unwrap().id;

    // The clock a's next pull reads, then b's change commits.
    let clock = relay.lock().unwrap().seq;
    b.hub
        .upsert(server("github", "npx", Some(token("b"))))
        .await
        .unwrap();
    b.sync.sync_now().await;
    let changed = relay.lock().unwrap().entries[&id].0.clone();
    assert_eq!(changed.revision, 2);
    relay.lock().unwrap().bound_next = Some(clock);
    a.sync.sync_now().await;
    for _ in 0..2 {
        a.sync.sync_now().await;
        b.sync.sync_now().await;
    }

    let removal = relay
        .lock()
        .unwrap()
        .acks
        .iter()
        .find(|ack| ack.server_id == id && ack.revision == 2 && ack.edit_id != changed.edit_id)
        .cloned();
    let removal = removal.expect("the removal went out after the edit rein-connect took");
    assert_eq!(removal.refusal, Some(McpSyncRefusal::Stale));
    for machine in [&a, &b] {
        assert_eq!(value_of(machine, "github").await, Some(token("b")));
    }
    assert_eq!(
        relay.lock().unwrap().entries[&id].0.edit_id,
        changed.edit_id
    );
    let pushes = relay.lock().unwrap().pushes;
    a.sync.sync_now().await;
    assert_eq!(relay.lock().unwrap().pushes, pushes, "settled");
}

/// Rule 8 (review round 2): a server too large for a packet is held back
/// even while nobody is confirmed to send it to, so it never reaches
/// rein-connect without values anyone could get; and a need whose packet
/// fails to seal (the value grew here since it synced) holds the server back
/// instead of waking sync again and again.
#[tokio::test]
async fn an_oversized_server_is_held_back_even_with_nobody_to_send_to() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    a.hub
        .upsert(server("big", "npx", Some(token("big"))))
        .await
        .unwrap();
    let big = a.hub.registry().get("big").await.unwrap().unwrap();
    a.secrets
        .put(
            &big.transport.secrets()[0].secret_id,
            &"x".repeat(70 * 1024),
        )
        .unwrap();
    assert_eq!(a.sync.sync_now().await.state, McpSyncState::Synced);
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.name != "big"),
        "never pushed"
    );
    let views = a.hub.list_servers().await.unwrap();
    assert!(views[0].sync.as_ref().is_some_and(|sync| sync.held_back));

    // Synced small; the value grows here afterwards; a new machine needs it.
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(server("grow", "npx", Some(token("g"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "grow").await, Some(token("g")));
    let grow = a.hub.registry().get("grow").await.unwrap().unwrap();
    a.secrets
        .put(
            &grow.transport.secrets()[0].secret_id,
            &"y".repeat(70 * 1024),
        )
        .unwrap();
    let c = machine(&relay, "dev-c").await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    pair(&a, &c).await;
    a.sync.sync_now().await;
    c.sync.sync_now().await;
    c.sync.sync_now().await;
    a.sync.sync_now().await;
    a.sync.sync_now().await;
    assert!(
        !a.sync.has_unsent().await,
        "a need that cannot be sealed wakes nothing"
    );
    let views = a.hub.list_servers().await.unwrap();
    let grow = views.iter().find(|view| view.name == "grow").unwrap();
    assert!(grow.sync.as_ref().is_some_and(|sync| sync.held_back));
}

/// Review round 7 (GPT P1 sync.rs:531): a definition no request to
/// rein-connect could carry (arguments larger than a push) is held back on
/// its own, with its reason on the page. Before, it went alone in a push
/// rein-connect refused every time, which stopped every push after it and
/// the pull. The other server still syncs, the pull still runs, and nothing
/// wakes sync again and again.
#[tokio::test]
async fn a_definition_too_large_for_a_request_is_held_back_alone() {
    let relay = relay();
    relay.lock().unwrap().max_body = Some(rein_mcp::sync::MAX_PUSH_BYTES);
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    let mut huge = server("huge", "npx", Some(token("h")));
    if let McpTransportInput::Stdio { args, .. } = &mut huge.transport {
        args.push("x".repeat(rein_mcp::sync::MAX_PUSH_BYTES));
    }
    a.hub.upsert(huge).await.unwrap();
    a.hub
        .upsert(server("small", "npx", Some(token("s"))))
        .await
        .unwrap();
    let status = a.sync.sync_now().await;
    assert_eq!(status.state, McpSyncState::Synced, "{status:?}");
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "small").await, Some(token("s")));
    assert!(b.hub.registry().get("huge").await.unwrap().is_none());
    assert!(
        relay
            .lock()
            .unwrap()
            .entries
            .values()
            .all(|(entry, _)| entry.name != "huge"),
        "never pushed"
    );
    let views = a.hub.list_servers().await.unwrap();
    let huge = views.iter().find(|view| view.name == "huge").unwrap();
    let sync = huge.sync.clone().unwrap();
    assert!(sync.held_back);
    assert_eq!(sync.held_reason, Some(McpSyncHold::DefinitionTooLarge));
    assert!(!a.sync.has_unsent().await, "it wakes nothing");
}

fn http_server(name: &str, url: &str, value: &str) -> McpServerInput {
    McpServerInput {
        name: name.into(),
        transport: McpTransportInput::Http {
            url: url.into(),
            headers: vec![McpSecretInput {
                name: "Authorization".into(),
                value: Some(value.into()),
            }],
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    }
}

#[tokio::test]
async fn a_sync_rename_keeps_the_upstream_revision_its_apps_are_bound_to() {
    // GPT review round 3: sync writes a server's values under new storage
    // keys every time, a rename included. The upstream revision (ADR-149)
    // is not derived from those keys, so a renamed server keeps the apps it
    // showed, and the switch under its new name still names it.
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .upsert(http_server("charts", "http://127.0.0.1:9/a", &token("a")))
        .await
        .unwrap();
    b.hub
        .upsert(http_server("charts", "http://127.0.0.1:9/b", &token("b")))
        .await
        .unwrap();
    let before = b.hub.registry().get("charts").await.unwrap().unwrap();
    let identity = b.hub.server_identity("charts").await.unwrap();
    assert!(identity.ends_with(&format!("#{}", before.revision)));

    a.sync.sync_now().await;
    let status = b.sync.sync_now().await;
    assert_eq!(status.conflicts.len(), 1, "{status:?}");
    // Keep both: B's own is renamed, its header written under new keys.
    b.hub
        .handle_request(rein_protocol::McpRequest::ResolveSync {
            conflict_id: status.conflicts[0].id.clone(),
            resolution: McpSyncResolution::KeepBoth {
                name: "charts-b".into(),
            },
        })
        .await
        .unwrap();
    let after = b.hub.registry().get("charts-b").await.unwrap().unwrap();
    assert_eq!(after.id, before.id);
    assert_ne!(
        after.transport.secrets()[0].secret_id,
        before.transport.secrets()[0].secret_id,
        "sync stored the header under new keys"
    );
    assert_eq!(value_of(&b, "charts-b").await, Some(token("b")));
    assert_eq!(after.revision, before.revision);
    assert_eq!(
        b.hub.server_identity("charts-b").await,
        Some(identity.clone())
    );
    assert_eq!(
        b.hub.upstream_revision("charts-b").await,
        Some(before.revision.clone()),
        "the renamed server runs the same revision, so its apps still replay"
    );

    // The switch under the new name names the same server.
    let mut events = b.hub.subscribe();
    b.hub.set_apps_enabled("charts-b", false).await.unwrap();
    let heard = loop {
        if let rein_mcp::hub::HubEvent::AppsChanged { server_id, .. } = events.recv().await.unwrap()
        {
            break server_id;
        }
    };
    assert_eq!(heard, Some(identity));

    // A value changed on another computer is another upstream here too;
    // a sync that changes nothing keeps it.
    b.sync.sync_now().await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    let on_a = a.hub.registry().get("charts").await.unwrap().unwrap();
    assert!(b.hub.registry().get("charts").await.unwrap().is_some());
    b.hub
        .upsert(http_server("charts", "http://127.0.0.1:9/a", &token("c")))
        .await
        .unwrap();
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(value_of(&a, "charts").await, Some(token("c")));
    let changed = a.hub.registry().get("charts").await.unwrap().unwrap();
    assert_eq!(changed.id, on_a.id);
    assert_ne!(changed.revision, on_a.revision);
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(
        a.hub
            .registry()
            .get("charts")
            .await
            .unwrap()
            .unwrap()
            .revision,
        changed.revision
    );
}

/// WP57: the editor's rename keeps the server's id, so the other machine
/// sees a rename (the old name gone, the value kept), and an editor still
/// open on one machine after the server was removed on another brings
/// nothing back on either.
#[tokio::test]
async fn an_editor_rename_syncs_as_a_rename_and_a_stale_edit_brings_nothing_back() {
    let relay = relay();
    let a = machine(&relay, "dev-a").await;
    let b = machine(&relay, "dev-b").await;
    trust_all(&[&a, &b]).await;
    a.hub
        .create(server("github", "npx", Some(token("a"))))
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(value_of(&b, "github").await, Some(token("a")));

    let view = a.hub.server("github").await.unwrap();
    let expected = |view: &rein_protocol::McpServerView| rein_protocol::McpServerExpected {
        name: view.name.clone(),
        transport: view.transport.clone(),
        revision: view.revision.clone(),
    };
    a.hub
        .update(
            &view.id,
            &expected(&view),
            rein_protocol::McpServerPatch {
                name: Some("gh".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let names: Vec<String> = b
        .hub
        .list_servers()
        .await
        .unwrap()
        .into_iter()
        .map(|view| view.name)
        .collect();
    assert_eq!(names, vec!["gh".to_owned()], "renamed, not copied");
    assert_eq!(value_of(&b, "gh").await, Some(token("a")));

    // B's editor opened, then A removes the server and B hears of it.
    let on_b = b.hub.server("gh").await.unwrap();
    a.hub.remove("gh").await.unwrap();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    let refused = b
        .hub
        .handle_request(rein_protocol::McpRequest::Update {
            id: on_b.id.clone(),
            expected: expected(&on_b),
            patch: rein_protocol::McpServerPatch {
                transport: Some(McpTransportInput::Stdio {
                    command: "uvx".into(),
                    args: vec!["--stdio".into()],
                    cwd: None,
                    env: vec![McpSecretInput {
                        name: "TOKEN".into(),
                        value: None,
                    }],
                }),
                ..Default::default()
            },
        })
        .await;
    assert!(
        matches!(refused, Err(rein_mcp::hub::HubError::NotFound(_))),
        "{:?}",
        refused.err()
    );
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert!(b.hub.list_servers().await.unwrap().is_empty());
    assert!(a.hub.list_servers().await.unwrap().is_empty());
}
