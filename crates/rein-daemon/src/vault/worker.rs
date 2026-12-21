//! The vault sync task (ADR-249, DESIGN §4.4).
//!
//! One task per daemon, one round at a time. A round:
//!
//! 1. reads the account's vault switch once (a pull answer served under
//!    another revision, or a refused push, ends the round);
//! 2. attaches `memory.db` to the signed-in `(relay, user)`: the first
//!    account seeds every eligible row; another account detaches them;
//! 3. keys: follows the relay's epoch list (a reset retires the keys held, a
//!    claim whose answer was lost is held), opens wraps from computers the
//!    person confirmed, claims the account's first key when there is none,
//!    rotates when rein-connect says a revoke asked for it (durable there,
//!    so no daemon needs to have seen the computer leave), and wraps every
//!    held epoch for confirmed computers that lack one from this computer;
//! 4. pulls pages and applies each in one transaction (open, secret check,
//!    merge, write, cursor); a record that does not open is set aside;
//! 5. seals and pushes the outbox; a stale answer pulls and merges again.
//!
//! Triggers: a local change (the outbox moved, checked every 2 s while sync
//! runs), a `SyncChanged{Vault}` notice, a sign-in, and every 5 minutes.
//! Offline, it backs off from 30 s to 10 minutes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_memory::MemoryStore;
use rein_memory::vault::{Acked, Attach, Incoming, Outgoing, PREPARE_LIMIT, Seed};
use rein_protocol::instructions::InstructionSecretKind;
use rein_protocol::vault_status::{
    VaultHoldReason, VaultItem, VaultItemKind, VaultNotice, VaultStatus, VaultSyncState,
    VaultTrustAsk,
};
use rein_protocol::vault_sync::{
    VAULT_MAX_PULL, VAULT_MAX_PUSH_BYTES, VAULT_MAX_PUSH_RECORDS, VaultKind, VaultPushOutcome,
    VaultRecord, VaultRefusal,
};
use rein_vault::client::{ClientError, VaultClient};
use rein_vault::keys::{self, ClaimOutcome, KeyError};
use rein_vault::{LocalMachine, VaultKeyRing};
use tokio::sync::Notify;

use super::trust::{ConfirmedPeers, TrustStore};
use super::{KeyStores, SessionTransport, VaultApi};

/// How long after a change the task waits, so a burst goes out once.
pub const DEBOUNCE: Duration = Duration::from_secs(2);
/// How often it syncs when nothing told it to.
pub const PERIOD: Duration = Duration::from_secs(5 * 60);
/// The first retry while rein-connect cannot be reached; doubles.
pub const FIRST_BACKOFF: Duration = Duration::from_secs(30);
/// The longest wait between retries.
pub const MAX_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// Pull-and-push passes per round (a stale push pulls and goes again).
const PASSES: usize = 6;
/// Decoded ciphertext per push, under rein-connect's limit.
const PUSH_BYTES: usize = VAULT_MAX_PUSH_BYTES - 256 * 1024;

/// Answers whether memory is on here now.
pub type MemorySwitch = Arc<dyn Fn() -> bool + Send + Sync>;
/// Runs after a pull changed layers or project records.
pub type ChangedHook = Arc<dyn Fn() + Send + Sync>;

/// How a round ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Round {
    Done,
    Off,
    SignedOut,
    NeedsUpdate,
    NoKey,
    /// rein-connect refused some records for an account limit.
    Limited(String),
    /// Every pass ran and changes still wait (a burst, or stale pushes):
    /// another round soon.
    Pending,
    Offline(String),
    Failed(String),
}

fn classify(error: ClientError) -> Round {
    match error {
        ClientError::Off => Round::Off,
        ClientError::Unreachable(message) => Round::Offline(message),
        ClientError::Refused { status, .. } if status == 404 || status == 405 => Round::NeedsUpdate,
        ClientError::Refused { message, .. } => Round::Failed(message),
        ClientError::Decode(message) => Round::Failed(message),
    }
}

fn key_failure(error: KeyError) -> Round {
    match error {
        KeyError::Client(error) => classify(error),
        other => Round::Failed(other.to_string()),
    }
}

fn local(error: rein_memory::MemoryError) -> Round {
    Round::Failed(error.to_string())
}

/// What the task last learned.
#[derive(Clone, Debug)]
struct Live {
    state: VaultSyncState,
    account_on: Option<bool>,
    error: Option<String>,
    last_synced_at: Option<DateTime<Utc>>,
    asks: Vec<VaultTrustAsk>,
    names: BTreeMap<String, String>,
    switch_revision: Option<i64>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            state: VaultSyncState::SignedOut,
            account_on: None,
            error: None,
            last_synced_at: None,
            asks: Vec::new(),
            names: BTreeMap::new(),
            switch_revision: None,
        }
    }
}

enum Pushed {
    Done,
    Again,
    NewEpoch,
    /// Refused for an account limit; the records stay queued.
    Limited(&'static str),
}

/// Vault sync for one daemon.
pub struct VaultService {
    store: MemoryStore,
    api: Arc<dyn VaultApi>,
    noise_secret: [u8; 32],
    keys: KeyStores,
    memory_on: MemorySwitch,
    trust_pool: Option<sqlx::SqlitePool>,
    trust: tokio::sync::OnceCell<Option<TrustStore>>,
    layers_changed: Mutex<Option<ChangedHook>>,
    live: Mutex<Live>,
    wake: Notify,
    gate: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for VaultService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VaultService")
            .finish_non_exhaustive()
    }
}

impl VaultService {
    /// Vault sync over `store` (memory.db), sealing key wraps with this
    /// daemon's Noise key, trusting what the person decided in MCP's store
    /// (`trust_pool`).
    pub fn new(
        store: MemoryStore,
        api: Arc<dyn VaultApi>,
        noise_secret: [u8; 32],
        keys: KeyStores,
        memory_on: MemorySwitch,
        trust_pool: Option<sqlx::SqlitePool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            api,
            noise_secret,
            keys,
            memory_on,
            trust_pool,
            trust: tokio::sync::OnceCell::new(),
            layers_changed: Mutex::new(None),
            live: Mutex::new(Live::default()),
            wake: Notify::new(),
            gate: tokio::sync::Mutex::new(()),
        })
    }

    /// Runs after a pull changed layers or project records (the instruction
    /// cache reloads).
    pub fn set_layers_changed(&self, hook: ChangedHook) {
        *self
            .layers_changed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts the task.
    pub fn start(self: &Arc<Self>) {
        tokio::spawn(Arc::clone(self).run());
    }

    /// Syncs soon (a sign-in, the person's "Sync now").
    pub fn sync_soon(&self) {
        self.wake.notify_one();
    }

    /// Another Connect session is signed in (or none): the next round
    /// follows it.
    pub fn session_moved(&self) {
        self.wake.notify_one();
    }

    /// rein-connect said the account's vault changed, or its switch moved.
    /// A switch notice older than the one known changes nothing.
    pub fn notice(&self, switch: Option<bool>, revision: Option<i64>) {
        if let (Some(on), Some(revision)) = (switch, revision) {
            let mut live = self.live();
            if live.switch_revision.is_none_or(|known| revision > known) {
                live.switch_revision = Some(revision);
                live.account_on = Some(on);
                if !on {
                    live.state = VaultSyncState::Off;
                }
            }
        }
        self.wake.notify_one();
    }

    async fn trust(&self) -> Option<&TrustStore> {
        self.trust
            .get_or_init(|| async {
                match &self.trust_pool {
                    Some(pool) => TrustStore::open(pool.clone()).await,
                    None => None,
                }
            })
            .await
            .as_ref()
    }

    /// The task: a round, then a wait until something changes.
    pub async fn run(self: Arc<Self>) {
        let mut backoff = FIRST_BACKOFF;
        let mut signature = self.store.vault_outbox_signature().await.ok();
        loop {
            let round = self.sync_once().await;
            let (wait, active) = self.settle(round, &mut backoff);
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                let next = if active {
                    (tokio::time::Instant::now() + DEBOUNCE).min(deadline)
                } else {
                    deadline
                };
                tokio::select! {
                    () = tokio::time::sleep_until(next) => {}
                    () = self.wake.notified() => {
                        tokio::time::sleep(DEBOUNCE).await;
                        break;
                    }
                }
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                // A local change: the outbox moved.
                let now = self.store.vault_outbox_signature().await.ok();
                if now != signature {
                    signature = now;
                    if now.is_some_and(|(count, _)| count > 0) {
                        tokio::time::sleep(DEBOUNCE).await;
                        break;
                    }
                }
            }
            signature = self.store.vault_outbox_signature().await.ok();
        }
    }

    /// Records how a round ended; returns how long to wait and whether to
    /// watch the outbox meanwhile.
    fn settle(&self, round: Round, backoff: &mut Duration) -> (Duration, bool) {
        let mut live = self.live();
        let (state, error, wait, active) = match round {
            Round::Done => {
                live.last_synced_at = Some(Utc::now());
                *backoff = FIRST_BACKOFF;
                (VaultSyncState::Synced, None, PERIOD, true)
            }
            Round::Off => (VaultSyncState::Off, None, PERIOD, false),
            Round::SignedOut => (VaultSyncState::SignedOut, None, PERIOD, false),
            Round::NeedsUpdate => (VaultSyncState::NeedsUpdate, None, PERIOD, false),
            Round::NoKey => (VaultSyncState::WaitingForKey, None, PERIOD, false),
            // Never "Up to date" while records wait on a limit or a burst
            // (final council C P1-16); the outbox is watched meanwhile.
            Round::Limited(message) => (VaultSyncState::Limited, Some(message), PERIOD, true),
            Round::Pending => {
                *backoff = FIRST_BACKOFF;
                (VaultSyncState::Syncing, None, FIRST_BACKOFF, true)
            }
            Round::Offline(message) => {
                let wait = *backoff;
                *backoff = (*backoff * 2).min(MAX_BACKOFF);
                (VaultSyncState::Offline, Some(message), wait, false)
            }
            Round::Failed(message) => {
                tracing::warn!(error = %message, "vault sync failed; retrying");
                let wait = *backoff;
                *backoff = (*backoff * 2).min(MAX_BACKOFF);
                (VaultSyncState::Failed, Some(message), wait, false)
            }
        };
        live.state = state;
        live.error = error;
        (wait, active)
    }

    async fn sync_once(&self) -> Round {
        let _gate = self.gate.lock().await;
        let Some(session) = self.api.session() else {
            return Round::SignedOut;
        };
        let Some(account) = self.api.account(&session) else {
            return Round::SignedOut;
        };
        let label = account.label();
        let client = VaultClient::new(SessionTransport {
            api: Arc::clone(&self.api),
            session: session.clone(),
        });
        let switch = match client.switch().await {
            Ok(switch) => switch,
            Err(error) => return classify(error),
        };
        {
            let mut live = self.live();
            live.account_on = Some(switch.vault_sync);
            live.switch_revision = Some(switch.revision);
            if switch.vault_sync {
                live.state = VaultSyncState::Syncing;
            }
        }
        if !switch.vault_sync {
            return Round::Off;
        }
        let memory_on = (self.memory_on)();
        let seed = if memory_on { Seed::All } else { Seed::Layers };
        match self.store.vault_attach(&label, seed).await {
            Ok(Attach::Switched { .. }) => {
                tracing::info!(
                    "another account is signed in: this computer's notes stay here until copied in"
                );
                // A layer parked for this account may be back in place
                // (final council round 2, C12): the daemon reads them again.
                self.layers_changed_now();
            }
            Ok(_) => {}
            Err(error) => return local(error),
        }
        // Memory turned on since a round ran with it off (remembered in
        // memory.db, so a restart in between loses nothing; final council C
        // P1-11): its notes go out, and the ones skipped while it was off
        // come in again. The store seeds, moves the cursor back and clears
        // the marker in one transaction (round 2, C11).
        if let Err(error) = self.store.vault_memory_seen(&label, memory_on).await {
            return local(error);
        }
        let listed = match self.api.devices(&session).await {
            Ok(listed) => listed,
            Err(message) => return Round::Offline(message),
        };
        self.remember_devices(&listed);
        let (peers, asks) = match self.trust().await {
            Some(trust) => (
                trust.peers(&account.device_id, &listed).await,
                trust.asks(&account.device_id, &listed).await,
            ),
            None => (ConfirmedPeers::default(), Vec::new()),
        };
        self.live().asks = asks;
        let keystore = (self.keys)(&label);
        let me = LocalMachine {
            user_id: &account.user_id,
            device_id: &account.device_id,
            secret: &self.noise_secret,
        };
        let ring = match self
            .keys(&client, keystore.as_ref(), &me, &peers, &label)
            .await
        {
            Ok(Some(ring)) => ring,
            Ok(None) => return Round::NoKey,
            Err(round) => return round,
        };
        let mut ring = ring;
        for _ in 0..PASSES {
            if let Err(round) = self
                .pull(
                    &client,
                    &account.user_id,
                    &label,
                    &ring,
                    switch.revision,
                    memory_on,
                )
                .await
            {
                return round;
            }
            match self
                .push(&client, &account, &label, &ring, switch.revision, memory_on)
                .await
            {
                Ok(Pushed::Done) => return Round::Done,
                Ok(Pushed::Again) => {}
                Ok(Pushed::Limited(words)) => return Round::Limited(words.to_owned()),
                Ok(Pushed::NewEpoch) => {
                    // Another computer moved to a newer key, or a revoke
                    // asked for one: take it (or make it) the same way a
                    // round does, so a key gained here replays what it now
                    // opens (final council C P1-11).
                    let next = match self
                        .keys(&client, keystore.as_ref(), &me, &peers, &label)
                        .await
                    {
                        Ok(Some(next)) => next,
                        Ok(None) => return Round::NoKey,
                        Err(round) => return round,
                    };
                    // No newer key reached this computer yet: it waits for
                    // a trusted computer to share it, never "Up to date"
                    // (final council C P2-6).
                    if next.current().map(rein_vault::VaultKey::epoch)
                        == ring.current().map(rein_vault::VaultKey::epoch)
                    {
                        return Round::NoKey;
                    }
                    ring = next;
                }
                Err(round) => return round,
            }
        }
        Round::Pending
    }

    /// Tells the daemon the stored layers or projects changed.
    fn layers_changed_now(&self) {
        let hook = self
            .layers_changed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Remembers the account's computers by name.
    fn remember_devices(&self, listed: &[rein_mcp::sync::SyncDevice]) {
        let mut live = self.live();
        for device in listed {
            live.names
                .insert(device.device_id.clone(), device.name.clone());
        }
    }

    /// Opens the wraps addressed here. Whether a key was gained is not
    /// decided here: [`Self::keys`] compares the whole ring with the keys
    /// memory.db last replayed with, so a key kept just before a crash
    /// still replays (final council round 2, C11).
    async fn take_keys(
        &self,
        client: &VaultClient<SessionTransport>,
        keystore: &dyn rein_vault::VaultKeyStore,
        me: &LocalMachine<'_>,
        peers: &ConfirmedPeers,
    ) -> Result<(), Round> {
        keys::receive_keys(client, keystore, me, peers)
            .await
            .map_err(key_failure)?;
        Ok(())
    }

    /// The key ring for this round, or `None` while no trusted computer has
    /// shared the key.
    async fn keys(
        &self,
        client: &VaultClient<SessionTransport>,
        keystore: &dyn rein_vault::VaultKeyStore,
        me: &LocalMachine<'_>,
        peers: &ConfirmedPeers,
        label: &str,
    ) -> Result<Option<VaultKeyRing>, Round> {
        // Also follows the epoch list: a reset retires the keys held, and a
        // claim stored whose answer was lost is held now (final council C
        // P0-2, P1-9), so neither leaves this computer waiting forever.
        self.take_keys(client, keystore, me, peers).await?;
        let listed = client.wraps().await.map_err(classify)?;
        let stored = keystore
            .load()
            .map_err(|error| Round::Failed(error.to_string()))?;
        if stored.keys.is_empty() {
            if !listed.keys.is_empty() {
                return Ok(None);
            }
            // The account has no key yet (or it was reset): this computer
            // makes it.
            match keys::claim_genesis(client, keystore)
                .await
                .map_err(key_failure)?
            {
                ClaimOutcome::Won(_) => {}
                ClaimOutcome::Lost(_) => return Ok(None),
            }
        } else if let Some(from) = listed.rekey_from {
            // A computer was revoked while `from` was current: until the
            // account moves past it, rein-connect refuses writes under it.
            // The first daemon to rotate wraps the new epoch for the rest;
            // old records keep their epoch (final council C P1-8).
            let current = listed.keys.iter().map(|key| key.epoch).max();
            if let Some(current) = current.filter(|current| *current <= from) {
                if stored.held(1).is_some() {
                    match keys::rotate(client, keystore, current).await {
                        Ok(_) => {}
                        Err(KeyError::Client(error)) => return Err(classify(error)),
                        Err(error) => tracing::warn!(%error, "could not move to a new vault key"),
                    }
                    self.take_keys(client, keystore, me, peers).await?;
                }
            }
        }
        if let Err(error) = keys::share_keys(client, keystore, me, peers).await {
            tracing::debug!(%error, "could not share the vault key this round");
        }
        let ring = VaultKeyRing::new(
            keystore
                .load()
                .map_err(|error| Round::Failed(error.to_string()))?
                .keys,
        );
        // Record ids use epoch 1's index key: without it nothing can sync.
        let Some(first) = ring.get(1) else {
            return Ok(None);
        };
        // Another epoch-1 key than before: the vault was reset on
        // rein-connect. Everything here is unsynced again and seeded.
        let seed = if (self.memory_on)() {
            Seed::All
        } else {
            Seed::Layers
        };
        if self
            .store
            .vault_key_seen(label, &first.key_id_b64(), seed)
            .await
            .map_err(local)?
        {
            tracing::info!("the vault was reset on rein-connect: syncing everything again");
        }
        // A key held now that the pulls were not replayed with (opened from
        // a wrap this round, or before a crash): records that did not open
        // may open now, so the pull starts over. The keys are recorded in
        // the transaction that moves the cursor back (round 2, C11).
        let key_ids: Vec<String> = ring.keys().map(rein_vault::VaultKey::key_id_b64).collect();
        self.store
            .vault_keys_seen(label, &key_ids)
            .await
            .map_err(local)?;
        Ok(Some(ring))
    }

    async fn pull(
        &self,
        client: &VaultClient<SessionTransport>,
        user_id: &str,
        label: &str,
        ring: &VaultKeyRing,
        revision: i64,
        memory_on: bool,
    ) -> Result<(), Round> {
        loop {
            let after = self.store.vault_cursor(label).await.map_err(local)?;
            let page = client
                .pull(after, Some(VAULT_MAX_PULL))
                .await
                .map_err(classify)?;
            // Served under another switch revision: the switch moved.
            if page.switch_revision != revision {
                return Err(Round::Off);
            }
            let incoming: Vec<Incoming> = page
                .records
                .iter()
                .map(|record| Incoming {
                    kind: record.kind,
                    rid: record.rid.clone(),
                    rev: record.rev,
                    deleted: record.deleted,
                    author_device: record.author_device.clone(),
                    opened: ring
                        .open_record(user_id, record)
                        .map_err(|error| error.to_string()),
                })
                .collect();
            // A cursor never goes back, whatever rein-connect says (F4).
            let next = page.next_seq.max(after);
            if page.next_seq < after {
                tracing::warn!(
                    after,
                    next = page.next_seq,
                    "rein-connect's vault went back"
                );
            }
            let applied = self
                .store
                .vault_apply(label, &incoming, next, memory_on)
                .await
                .map_err(local)?;
            if applied.prompts || applied.projects {
                self.layers_changed_now();
            }
            if !page.has_more || page.records.is_empty() {
                return Ok(());
            }
        }
    }

    async fn push(
        &self,
        client: &VaultClient<SessionTransport>,
        account: &super::VaultAccount,
        label: &str,
        ring: &VaultKeyRing,
        revision: i64,
        memory_on: bool,
    ) -> Result<Pushed, Round> {
        let out = self
            .store
            .vault_prepare(label, memory_on)
            .await
            .map_err(local)?;
        if out.is_empty() {
            return Ok(Pushed::Done);
        }
        let full = i64::try_from(out.len()).unwrap_or(i64::MAX) >= PREPARE_LIMIT;
        let index = ring
            .index_key()
            .map_err(|error| Round::Failed(error.to_string()))?;
        let mut sealed: Vec<(Outgoing, VaultRecord)> = Vec::with_capacity(out.len());
        for outgoing in out {
            let rid = index.rid(outgoing.kind, &outgoing.rid_logical);
            // The canonical spelling: the edit id is bound into the record's
            // associated data and rein-connect serves it back hyphenated
            // (final council C P0-1; rein-connect refuses any other).
            let edit = uuid::Uuid::now_v7().hyphenated().to_string();
            match ring.seal_record(
                &account.user_id,
                &account.device_id,
                outgoing.kind,
                &rid,
                outgoing.base_rev,
                &edit,
                outgoing.deleted,
                &outgoing.plaintext,
            ) {
                Ok(record) => sealed.push((outgoing, record)),
                Err(error) => tracing::warn!(%error, "a vault record could not be sealed"),
            }
        }
        let mut stale = false;
        let mut new_epoch = false;
        let mut limit = None;
        for chunk in chunks(&sealed) {
            let records: Vec<VaultRecord> =
                chunk.iter().map(|(_, record)| record.clone()).collect();
            let response = client.push(revision, records).await.map_err(classify)?;
            let mut acked = Vec::new();
            for (ack, (outgoing, record)) in response.acks.iter().zip(chunk) {
                match ack.outcome {
                    VaultPushOutcome::Accepted { rev, .. } => acked.push(Acked {
                        outgoing: outgoing.clone(),
                        rid: record.rid.clone(),
                        rev,
                    }),
                    VaultPushOutcome::Stale { .. } => stale = true,
                    VaultPushOutcome::Refused {
                        reason: VaultRefusal::OldEpoch,
                        ..
                    } => new_epoch = true,
                    VaultPushOutcome::Refused { reason, .. } => {
                        limit = Some(refusal_words(reason));
                    }
                }
            }
            self.store.vault_acked(label, &acked).await.map_err(local)?;
        }
        Ok(if new_epoch {
            Pushed::NewEpoch
        } else if let Some(words) = limit {
            Pushed::Limited(words)
        } else if stale || full {
            Pushed::Again
        } else {
            Pushed::Done
        })
    }

    /// Where sync stands, for Settings → Sync.
    pub async fn status(&self) -> VaultStatus {
        let live = self.live().clone();
        let label = self
            .api
            .session()
            .and_then(|session| self.api.account(&session))
            .map(|account| account.label());
        let memory_on = (self.memory_on)();
        let counts = self
            .store
            .vault_counts(label.as_deref(), memory_on)
            .await
            .unwrap_or_default();
        let notices = self.store.vault_notices().await.unwrap_or_default();
        let name = |device: &str| {
            live.names
                .get(device)
                .cloned()
                .unwrap_or_else(|| device.to_owned())
        };
        let item = |held: &rein_memory::vault::HeldItem| VaultItem {
            kind: match held.kind {
                VaultKind::Memory => VaultItemKind::Memory,
                VaultKind::Project => VaultItemKind::Project,
                VaultKind::Prompt => VaultItemKind::Prompt,
            },
            id: held.logical_id.clone(),
            title: held.title.clone(),
            reason: hold_reason(&held.reason),
            at: parse_time(&held.at),
        };
        let on = live.account_on == Some(true);
        VaultStatus {
            state: live.state,
            account_on: live.account_on,
            memory_on,
            waiting: if on { counts.waiting } else { 0 },
            last_synced_at: live.last_synced_at,
            error: live.error.clone(),
            held: counts.held.iter().map(item).collect(),
            quarantined: counts.quarantined.iter().map(item).collect(),
            unreadable: counts.bad,
            detached: counts.detached,
            trust: if on { live.asks.clone() } else { Vec::new() },
            this_fingerprint: Some(rein_protocol::mcp_sync::fingerprint(
                &rein_mcp::seal::public_key(&self.noise_secret),
            )),
            notices: notices
                .iter()
                .map(|notice| VaultNotice {
                    seq: notice.seq,
                    title: notice.title.clone(),
                    computer: name(&notice.computer),
                    at: parse_time(&notice.at),
                })
                .collect(),
        }
    }

    /// "Copy my memory into this account".
    pub async fn copy_into_account(&self) -> Result<u64, String> {
        let session = self.api.session().ok_or("this computer is not signed in")?;
        let account = self
            .api
            .account(&session)
            .ok_or("this computer is not signed in")?;
        let seed = if (self.memory_on)() {
            Seed::All
        } else {
            Seed::Layers
        };
        let copied = self
            .store
            .vault_copy_into(&account.label(), seed)
            .await
            .map_err(|error| error.to_string())?;
        self.wake.notify_one();
        Ok(copied)
    }

    /// The computer a draft's text came from, by name.
    pub fn computer_name(&self, device_id: &str) -> String {
        self.live()
            .names
            .get(device_id)
            .cloned()
            .unwrap_or_else(|| device_id.to_owned())
    }

    /// The store, for drafts and notices.
    pub fn store(&self) -> &MemoryStore {
        &self.store
    }
}

/// Splits sealed records into pushes rein-connect takes.
fn chunks(sealed: &[(Outgoing, VaultRecord)]) -> Vec<&[(Outgoing, VaultRecord)]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (index, (_, record)) in sealed.iter().enumerate() {
        let size = record.ciphertext.len() * 3 / 4;
        if index > start && (index - start >= VAULT_MAX_PUSH_RECORDS || bytes + size > PUSH_BYTES) {
            out.push(&sealed[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += size;
    }
    if start < sealed.len() {
        out.push(&sealed[start..]);
    }
    out
}

fn refusal_words(reason: VaultRefusal) -> &'static str {
    match reason {
        VaultRefusal::LiveLimit => "the account holds as many synced records as it may",
        VaultRefusal::DeletedLimit => "the account holds as many deleted records as it may",
        VaultRefusal::OldEpoch => "a newer vault key is in use",
        VaultRefusal::EditLimit => "the account made as many synced edits this month as it may",
    }
}

fn parse_time(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

/// A stored hold reason (`secret:<code>`, `too_large`) as the apps read it.
fn hold_reason(code: &str) -> VaultHoldReason {
    let secret = match code.strip_prefix("secret:") {
        Some(secret) => secret,
        None => return VaultHoldReason::TooLarge,
    };
    let secret = match secret {
        "api_key" => InstructionSecretKind::ApiKey,
        "authorization_header" => InstructionSecretKind::AuthorizationHeader,
        "private_key" => InstructionSecretKind::PrivateKey,
        "jwt" => InstructionSecretKind::Jwt,
        "secret_assignment" => InstructionSecretKind::SecretAssignment,
        "url_credentials" => InstructionSecretKind::UrlCredentials,
        "random_token" => InstructionSecretKind::RandomToken,
        _ => InstructionSecretKind::LiveValue,
    };
    VaultHoldReason::Secret { secret }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod relay_tests;
