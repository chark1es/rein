//! The daemon-facing proxy service.
//!
//! Owns profile metadata, capability and catalogue caches, and the event
//! broadcast. Capabilities are cached for a short TTL and invalidated whenever
//! a request fails, so a proxy restart or a flipped management flag is noticed
//! without polling.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, ProxyCapabilities, ProxyEvent, ProxyFailoverChoice, ProxyFailoverPolicy,
    ProxyLimits, ProxyModel, ProxyModelCatalog, ProxyProfile, ProxyProfileDraft, ProxyProfileId,
    ProxyProfilePatch, ProxyTestReport,
};
use reqwest::Client;
use tokio::sync::{broadcast, watch};

use crate::error::{ProxyError, ProxyErrorKind};
use crate::failover::pick_failover;
use crate::limits::read_limits;
use crate::models::list_models;
use crate::overrides::{HarnessOverride, ProxyTarget, for_harness};
use crate::probe::{ProbeKey, ProbeTarget};
use crate::profiles::{ProfileStore, ProxyRoute, ResolvedProfile};
use crate::secret::SecretStore;
use crate::snapshot::SnapshotWriter;

/// Default capability cache lifetime.
pub const DEFAULT_CAPABILITY_TTL: Duration = Duration::from_secs(5 * 60);

const EVENT_CAPACITY: usize = 64;
/// Last catalogue per profile and access key, beside the profile metadata.
/// No secrets.
const CATALOG_FILE: &str = "proxy-models.json";
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a read restarts because its profile was edited mid-flight.
const MAX_STALE_RETRIES: usize = 2;

type ModelsResult = Result<ProxyModelCatalog, ProxyError>;

/// One catalogue's identity: the profile id and the id of the access key it
/// is read with (`None` when the profile has no key). A proxy can list
/// different models for different keys.
type CatalogKey = (String, Option<String>);

/// A key id can keep its name across rotation, and a profile can move.
/// Bind the snapshot to the endpoint and credential that produced it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedCatalog {
    #[serde(flatten)]
    catalog: ProxyModelCatalog,
    #[serde(default)]
    source: String,
}

fn catalog_source(base: &str, secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(crate::root_base(base));
    digest.update([0]);
    digest.update(secret);
    hex::encode(digest.finalize())
}

fn profile_source(profile: &ResolvedProfile, key: Option<&str>) -> Option<String> {
    let secret = match (key, profile.access_key(key)) {
        (None, None) => "",
        (Some(id), Some(access)) if id == access.id => access.secret.as_deref()?,
        _ => return None,
    };
    Some(catalog_source(&profile.base_url, secret))
}

/// Catalogues and the reads that refresh them, under one lock.
#[derive(Default)]
pub(crate) struct CatalogState {
    /// Last catalogue per profile and key.
    catalogs: HashMap<CatalogKey, CachedCatalog>,
    /// Bumped by every [`ProxyService::invalidate`]; a read only lands in the
    /// cache when its profile's generation is unchanged since it started.
    generations: HashMap<String, u64>,
    /// The read running for each profile and key, shared by every caller.
    inflight: HashMap<CatalogKey, Inflight>,
}

impl CatalogState {
    pub(crate) fn for_route(
        &self,
        id: &str,
        key: String,
        base: &str,
        secret: &str,
    ) -> Option<&ProxyModelCatalog> {
        let entry = self.catalogs.get(&(id.to_owned(), Some(key)))?;
        (entry.source == catalog_source(base, secret)).then_some(&entry.catalog)
    }

    fn generation(&self, id: &str) -> u64 {
        self.generations.get(id).copied().unwrap_or(0)
    }
}

struct Inflight {
    /// Generation the read started under.
    generation: u64,
    /// Identifies the leader, so only it removes the entry.
    token: u64,
    /// Settles with the leader's result.
    done: watch::Receiver<Option<ModelsResult>>,
}

/// What one caller of [`ProxyService::models`] does.
enum Role {
    /// Runs the read and publishes the result.
    Lead {
        generation: u64,
        token: u64,
        done: watch::Sender<Option<ModelsResult>>,
    },
    /// Waits on another caller's read.
    Follow(watch::Receiver<Option<ModelsResult>>),
}

/// Removes a leader's in-flight entry however its read ends (including when
/// its future is dropped), so followers can take over.
struct InflightGuard<'a> {
    state: &'a Mutex<CatalogState>,
    id: &'a CatalogKey,
    token: u64,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .inflight
            .get(self.id)
            .is_some_and(|inflight| inflight.token == self.token)
        {
            state.inflight.remove(self.id);
        }
    }
}

/// Result of applying the proxy to one harness session.
#[derive(Clone, PartialEq, Eq)]
pub struct AppliedOverride {
    /// Profile that matched.
    pub profile_id: ProxyProfileId,
    /// That profile's label, for messages.
    pub profile_name: String,
    /// The access key the session uses, by id; `None` when the profile has
    /// no key. Its catalogue is the one the session's model comes from.
    pub access_key: Option<String>,
    /// That key's label.
    pub access_key_label: Option<String>,
    /// Whether the profile has more than one access key, so the key is
    /// worth naming.
    pub several_keys: bool,
    /// Environment variables for the child.
    pub env: std::collections::BTreeMap<String, String>,
    /// Model id the adapter should use.
    pub model: String,
    /// Whether the recipe is verified.
    pub verified: bool,
    /// Caveat, if any.
    pub note: Option<String>,
}

impl std::fmt::Debug for AppliedOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Values may be keys; only names are safe to log.
        f.debug_struct("AppliedOverride")
            .field("profile_id", &self.profile_id)
            .field("profile_name", &self.profile_name)
            .field("access_key", &self.access_key)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("model", &self.model)
            .field("verified", &self.verified)
            .field("note", &self.note)
            .finish()
    }
}

impl AppliedOverride {
    fn from_recipe(
        profile: &ResolvedProfile,
        key: Option<&crate::profiles::ResolvedKey>,
        recipe: HarnessOverride,
    ) -> Self {
        Self {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            access_key: key.map(|key| key.id.clone()),
            access_key_label: key.map(|key| key.label.clone()),
            several_keys: profile.access_keys.len() > 1,
            env: recipe.env,
            model: recipe.model,
            verified: recipe.verified,
            note: recipe.note,
        }
    }

    /// Whether this session would reach the proxy without a model.
    ///
    /// A thread on the harness's `default` alias (or with no model) resolves
    /// to none, and a routed harness then asks the proxy for its own default
    /// (Claude Code) or quietly bypasses it (OpenCode). The daemon refuses to
    /// start such a session instead.
    #[must_use]
    pub fn names_no_model(&self) -> bool {
        self.model.trim().is_empty()
    }

    /// The credential as a person reads it: "CLIProxyAPI: home", with the
    /// access key's label when the profile has several ("CLIProxyAPI: home ·
    /// cheap").
    #[must_use]
    pub fn credential_label(&self) -> String {
        credential_label(
            &self.profile_name,
            self.access_key_label.as_deref(),
            self.several_keys,
        )
    }
}

/// "CLIProxyAPI: home", or "CLIProxyAPI: home · cheap" when the profile has
/// several keys.
fn credential_label(profile: &str, key: Option<&str>, several_keys: bool) -> String {
    match (key, several_keys) {
        (Some(key), true) => format!("CLIProxyAPI: {profile} · {key}"),
        _ => format!("CLIProxyAPI: {profile}"),
    }
}

/// How long a management key the proxy refused is left alone by everything but
/// a probe.
///
/// The proxy locks an address out for 30 minutes after five refused tries, and
/// forgets the tries of an address that was quiet for two hours. Waiting longer
/// than that means background reads alone never cause a lockout, and a key
/// corrected on the proxy's side is still picked up without a probe.
const REFUSED_KEY_PAUSE: Duration = Duration::from_secs(3 * 60 * 60 + 15 * 60);

/// A management key the proxy refused.
#[derive(Clone, Copy)]
struct RefusedKey {
    /// The profile's generation then: an edit makes it a new key.
    generation: u64,
    at: std::time::Instant,
}

/// CLIProxyAPI profiles and probes.
pub struct ProxyService {
    store: Arc<ProfileStore>,
    catalog_file: SnapshotWriter,
    http: Client,
    capabilities: Mutex<HashMap<String, ProxyCapabilities>>,
    /// Management keys the proxy refused, by profile (see [`REFUSED_KEY_PAUSE`]).
    refused_keys: Mutex<HashMap<String, RefusedKey>>,
    catalogs: Arc<Mutex<CatalogState>>,
    read_tokens: AtomicU64,
    ttl: Duration,
    events: broadcast::Sender<ProxyEvent>,
    /// Held for writing across every profile or routing edit (the store
    /// change, the revision bump and the announcement), and for reading by
    /// whoever must act on one consistent set of profiles across a wait: an
    /// account-limits publication holds it from its last check through its
    /// upload, so no edit lands in between (see [`Self::hold_profiles`]).
    profiles_gate: tokio::sync::RwLock<()>,
    /// The configuration revision: moves on with every profile or routing
    /// edit, under the gate. It starts at the clock's milliseconds, so it
    /// keeps growing across restarts.
    config_revision: AtomicU64,
}

/// While held, no profile or routing edit can land: every edit waits for it.
pub type ProfilesHold<'a> = tokio::sync::RwLockReadGuard<'a, ()>;

impl std::fmt::Debug for ProxyService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyService")
            .field("store", &self.store)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ProxyService {
    /// Opens the profile store under `dir` and builds a service.
    pub fn open(
        dir: impl AsRef<Path>,
        secrets: Arc<dyn SecretStore>,
        ttl: Duration,
    ) -> Result<Self, ProxyError> {
        Self::build(dir.as_ref(), secrets, ttl, None)
    }

    /// Opens a daemon service with native sign-in files in the specified home.
    /// Embedders and tests that call `open` never change the user's files.
    pub fn open_with_files(
        dir: impl AsRef<Path>,
        secrets: Arc<dyn SecretStore>,
        ttl: Duration,
        files: crate::HarnessFiles,
    ) -> Result<Self, ProxyError> {
        Self::build(dir.as_ref(), secrets, ttl, Some(files))
    }

    fn build(
        dir: &Path,
        secrets: Arc<dyn SecretStore>,
        ttl: Duration,
        files: Option<crate::HarnessFiles>,
    ) -> Result<Self, ProxyError> {
        let mut store = ProfileStore::open(dir, secrets)?;
        let catalog_path = dir.join(CATALOG_FILE);
        let catalogs = load_catalogs(&catalog_path, &store);
        let catalogs = Arc::new(Mutex::new(CatalogState {
            catalogs,
            ..CatalogState::default()
        }));
        if let Some(mut files) = files {
            files.catalogs = Arc::clone(&catalogs);
            store.files = Some(files);
            // A bad file must never prevent starting the daemon or restoring
            // other harnesses. An explicit retry reports the same error.
            for kind in crate::harness_files::KINDS {
                if let Err(error) = store.sync_files(kind) {
                    tracing::warn!(%error, "could not reconcile proxy routing");
                }
            }
        }
        let store = Arc::new(store);
        let http = Client::builder()
            .timeout(HTTP_TIMEOUT)
            .user_agent(concat!("rein-proxy/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Ok(Self {
            store,
            catalog_file: SnapshotWriter::new(catalog_path),
            http,
            capabilities: Mutex::new(HashMap::new()),
            refused_keys: Mutex::new(HashMap::new()),
            catalogs,
            read_tokens: AtomicU64::new(0),
            ttl,
            events,
            profiles_gate: tokio::sync::RwLock::new(()),
            config_revision: AtomicU64::new(
                u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default(),
            ),
        })
    }

    /// Holds the profiles as they are: until the hold is dropped, every
    /// edit ([`Self::add_profile`], [`Self::update_profile`],
    /// [`Self::remove_profile`], [`Self::set_harness_override`]) waits.
    ///
    /// For work that checks the profiles and then acts on them across an
    /// `await` (an upload of what was read under them): with the hold taken
    /// before the check, nothing it checked can change until it is done.
    /// Hold it briefly; edits queue behind it.
    pub async fn hold_profiles(&self) -> ProfilesHold<'_> {
        self.profiles_gate.read().await
    }

    /// The configuration revision: it moves on with every profile or
    /// routing edit, and [`ProxyEvent::ProfilesChanged`] carries it. Read
    /// under [`Self::hold_profiles`], it names the configuration held.
    pub fn config_revision(&self) -> u64 {
        self.config_revision.load(Ordering::SeqCst)
    }

    /// Subscribes to profile, capability and catalogue changes.
    pub fn subscribe(&self) -> broadcast::Receiver<ProxyEvent> {
        self.events.subscribe()
    }

    /// Every profile, without secrets.
    pub fn profiles(&self) -> Vec<ProxyProfile> {
        self.store.public_profiles(&self.capabilities_cache())
    }

    /// One profile, without secrets.
    pub fn profile(&self, id: &ProxyProfileId) -> Result<ProxyProfile, ProxyError> {
        let caps = self.capabilities_cache().get(id.as_str()).cloned();
        self.store.public(id, caps).ok_or_else(|| not_found(id))
    }

    /// Adds a profile and announces the new list. Waits for any
    /// [`Self::hold_profiles`] to be released.
    pub async fn add_profile(&self, draft: ProxyProfileDraft) -> Result<ProxyProfile, ProxyError> {
        let _edit = self.profiles_gate.write().await;
        let profile = self.store.add(draft)?;
        let public = self.profile(&profile.id)?;
        self.emit_profiles();
        Ok(public)
    }

    /// Updates a profile and invalidates its caches.
    ///
    /// Invalidated after the edit lands, so a catalogue read that started
    /// against the old settings is discarded rather than cached. Waits for
    /// any [`Self::hold_profiles`] to be released.
    pub async fn update_profile(
        &self,
        id: &ProxyProfileId,
        patch: ProxyProfilePatch,
    ) -> Result<ProxyProfile, ProxyError> {
        let _edit = self.profiles_gate.write().await;
        let profile = self.store.update(id, patch)?;
        self.invalidate_except(id, Some(&profile));
        let public = self.profile(&profile.id)?;
        self.emit_profiles();
        Ok(public)
    }

    /// Removes a profile and its secrets. Waits for any
    /// [`Self::hold_profiles`] to be released.
    pub async fn remove_profile(&self, id: &ProxyProfileId) -> Result<(), ProxyError> {
        let _edit = self.profiles_gate.write().await;
        self.store.remove(id)?;
        self.invalidate(id);
        self.emit_profiles();
        Ok(())
    }

    /// Sets one harness toggle and, when `access_key` is given, the key it
    /// uses. Waits for any [`Self::hold_profiles`] to be released.
    pub async fn set_harness_override(
        &self,
        id: &ProxyProfileId,
        harness: HarnessKind,
        enabled: bool,
        access_key: Option<String>,
    ) -> Result<ProxyProfile, ProxyError> {
        let _edit = self.profiles_gate.write().await;
        let profile = self
            .store
            .set_harness_override(id, harness, enabled, access_key)?;
        let public = profile.public(self.capabilities_cache().get(id.as_str()).cloned());
        self.emit_profiles();
        Ok(public)
    }

    /// Probes one profile and refreshes its cached capabilities.
    ///
    /// A profile edited while its probe ran is probed again: the first answer
    /// is about an address or a key it no longer has.
    pub async fn test(&self, id: &ProxyProfileId) -> Result<ProxyTestReport, ProxyError> {
        let report = loop {
            let generation = self.profile_generation(id);
            let profile = self.store.get(id).ok_or_else(|| not_found(id))?;
            let report = crate::probe::probe(&self.http, &target(&profile)).await;
            if self.profile_generation(id) != generation {
                continue;
            }
            let refused = report.diagnostics.iter().any(|diagnostic| {
                diagnostic.code == crate::probe::MANAGEMENT_KEY_REJECTED
                    || diagnostic.code == crate::probe::MANAGEMENT_LOCKED_OUT
            });
            self.note_management_key(id, generation, refused);
            break report;
        };
        self.store_capabilities(id, report.capabilities.clone());
        let _ = self.events.send(ProxyEvent::ProfileTested {
            profile_id: id.clone(),
            report: report.clone(),
        });
        Ok(report)
    }

    /// The cached catalogue when there is one and `refresh` is off, otherwise
    /// a fresh read (see [`Self::models`]). A key the profile does not have
    /// is rejected rather than read as the first.
    pub async fn models_cached(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
        refresh: bool,
    ) -> Result<ProxyModelCatalog, ProxyError> {
        self.store.check_key(id, access_key)?;
        if !refresh && let Some(catalog) = self.cached_models(id, access_key) {
            return Ok(catalog);
        }
        self.models(id, access_key).await
    }

    /// The profile whose enabled toggle routes `kind`, if any.
    pub fn routed_profile(&self, kind: HarnessKind) -> Option<ProxyProfileId> {
        self.routed(kind).map(|route| route.profile_id)
    }

    /// The profile whose enabled toggle routes `kind` and the access key it
    /// uses. Reads no secret.
    pub fn routed(&self, kind: HarnessKind) -> Option<ProxyRoute> {
        self.store.route_for(kind)
    }

    /// The active endpoint and its selected access key in one snapshot, for
    /// text-only requests that use the same route as a harness session.
    pub fn text_route(&self, kind: HarnessKind) -> Option<crate::ActiveOverride> {
        self.store.active_for(kind)
    }

    /// The credential a new session of `kind` would use, as a person reads
    /// it (see [`AppliedOverride::credential_label`]), when a toggle routes
    /// it. Reads no secret.
    pub fn credential_label(&self, kind: HarnessKind) -> Option<String> {
        let (profile, key, several) = self.store.route_labels(kind)?;
        Some(credential_label(&profile, key.as_deref(), several))
    }

    /// Reads (and caches) the merged model catalogue one access key sees.
    ///
    /// `access_key` names the key by id; `None` (or a key the profile does
    /// not have) reads the profile's first key. Concurrent callers for one
    /// profile and key share a single network read (two harnesses routed
    /// through one key, a refresh racing the startup warm-up). A read that
    /// overlaps an edit of its profile is never cached: it starts again
    /// against the new settings.
    ///
    /// A failed read keeps the last catalogue: a proxy restart should not
    /// empty every picker. Only the capabilities are dropped so the next
    /// read re-probes.
    pub async fn models(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
    ) -> Result<ProxyModelCatalog, ProxyError> {
        let mut stale = 0;
        loop {
            // Resolved on every pass: an edit may have removed the key.
            let key: CatalogKey = (
                id.as_str().to_owned(),
                self.store
                    .effective_key(id, access_key)
                    .ok_or_else(|| not_found(id))?,
            );
            let role = {
                let mut state = self.catalog_state();
                let generation = state.generation(id.as_str());
                match state.inflight.get(&key) {
                    Some(inflight) if inflight.generation == generation => {
                        Role::Follow(inflight.done.clone())
                    }
                    _ => {
                        let token = self.read_tokens.fetch_add(1, Ordering::Relaxed);
                        let (done, receiver) = watch::channel(None);
                        state.inflight.insert(
                            key.clone(),
                            Inflight {
                                generation,
                                token,
                                done: receiver,
                            },
                        );
                        Role::Lead {
                            generation,
                            token,
                            done,
                        }
                    }
                }
            };
            match role {
                Role::Follow(mut done) => match done.wait_for(Option::is_some).await {
                    Ok(result) => {
                        if let Some(result) = result.clone() {
                            return result;
                        }
                    }
                    // The leader was dropped mid-read; take over.
                    Err(_) => continue,
                },
                Role::Lead {
                    generation,
                    token,
                    done,
                } => {
                    let guard = InflightGuard {
                        state: &self.catalogs,
                        id: &key,
                        token,
                    };
                    let read = self.read_models(id, &key, generation).await;
                    let result = match read {
                        Read::Current(result) => result,
                        Read::Stale(_) if stale < MAX_STALE_RETRIES => {
                            stale += 1;
                            // Followers of this read re-run the loop too.
                            drop(guard);
                            drop(done);
                            continue;
                        }
                        Read::Stale(result) => result,
                    };
                    // Publish before clearing the in-flight entry: a caller
                    // arriving in between joins this settled read instead of
                    // starting a second one.
                    let _ = done.send(Some(result.clone()));
                    drop(guard);
                    return result;
                }
            }
        }
    }

    /// One network read, cached only if `generation` is still current.
    async fn read_models(&self, id: &ProxyProfileId, key: &CatalogKey, generation: u64) -> Read {
        let mut profile = match self.store.get(id) {
            Some(profile) => profile,
            None => return Read::Current(Err(not_found(id))),
        };
        if self.management_key_refused(id) {
            // Aliases need the key; the model list itself does not.
            profile.management_key = None;
        }
        match list_models(&self.http, &profile, key.1.as_deref()).await {
            Ok(catalog) => {
                // Keep the generation check and native model refresh together.
                // A profile edit cannot switch endpoints between the two.
                let _hold = self.hold_profiles().await;
                // A profile removed while its read was in flight is not
                // resurrected; removal also bumps the generation.
                let exists = self.store.contains(id);
                {
                    let mut state = self.catalog_state();
                    if !exists || state.generation(id.as_str()) != generation {
                        return Read::Stale(Ok(catalog));
                    }
                    let Some(source) = profile_source(&profile, key.1.as_deref()) else {
                        return Read::Stale(Ok(catalog));
                    };
                    state.catalogs.insert(
                        key.clone(),
                        CachedCatalog {
                            catalog: catalog.clone(),
                            source,
                        },
                    );
                    self.persist_catalogs(&state);
                }
                // A custom OpenCode provider lists its models explicitly.
                // Refresh under the store's gate, after dropping the cache lock.
                if self.store.refresh_opencode_models(&catalog).is_err() {
                    tracing::warn!("Could not refresh the OpenCode model list on disk");
                }
                let _ = self.events.send(ProxyEvent::ModelsChanged {
                    profile_id: id.clone(),
                    catalog: catalog.clone(),
                });
                Read::Current(Ok(catalog))
            }
            Err(error) => {
                // A failure against settings that were edited (or removed)
                // mid-read says nothing about the profile as it is now: the
                // caller reads again instead of reporting the old URL's error.
                let exists = self.store.contains(id);
                {
                    let state = self.catalog_state();
                    if !exists || state.generation(id.as_str()) != generation {
                        return Read::Stale(Err(error));
                    }
                }
                // A 401/404 can mean the proxy restarted with a different
                // configuration; drop capabilities so the next read re-probes.
                self.forget_capabilities(id);
                Read::Current(Err(error))
            }
        }
    }

    /// Reads credential health and cooldowns.
    pub async fn limits(&self, id: &ProxyProfileId) -> Result<ProxyLimits, ProxyError> {
        let generation = self.profile_generation(id);
        let profile = self.store.get(id).ok_or_else(|| not_found(id))?;
        if self.management_key_refused(id) {
            return Ok(crate::limits::rejected(&profile));
        }
        match read_limits(&self.http, &profile).await {
            Ok(limits) => {
                if crate::limits::is_rejected(&limits) {
                    self.note_management_key(id, generation, true);
                }
                let _ = self.events.send(ProxyEvent::LimitsChanged {
                    profile_id: id.clone(),
                    limits: limits.clone(),
                });
                Ok(limits)
            }
            Err(error) => {
                self.forget_capabilities(id);
                Err(error)
            }
        }
    }

    /// The profile's revision: it moves on every edit or removal, so a read
    /// started against older settings can tell it was superseded.
    pub fn profile_generation(&self, id: &ProxyProfileId) -> u64 {
        self.catalog_state().generation(id.as_str())
    }

    /// Reads how much is left on every credential the profile holds
    /// (ADR-064). A profile that cannot be read comes back as a source whose
    /// `state` says why; only an unknown profile is an error. `harnesses` is
    /// left for the caller to fill in.
    pub async fn account_limits(
        &self,
        id: &ProxyProfileId,
    ) -> Result<rein_protocol::AccountLimitSource, ProxyError> {
        let generation = self.profile_generation(id);
        let profile = self.store.get(id).ok_or_else(|| not_found(id))?;
        if self.management_key_refused(id) {
            return Ok(crate::account_limits::rejected_source(&profile));
        }
        let source = crate::account_limits::read_account_limits(&self.http, &profile).await;
        if source.state == rein_protocol::AccountLimitSourceState::ManagementKeyRejected {
            self.note_management_key(id, generation, true);
        }
        Ok(source)
    }

    /// Whether the proxy refused this profile's management key and nothing has
    /// changed since: background reads leave it alone (see
    /// [`REFUSED_KEY_PAUSE`]). A probe always asks.
    fn management_key_refused(&self, id: &ProxyProfileId) -> bool {
        let refused = self.refused_keys().get(id.as_str()).copied();
        refused.is_some_and(|refused| {
            refused.generation == self.profile_generation(id)
                && refused.at.elapsed() < REFUSED_KEY_PAUSE
        })
    }

    /// Records what the proxy said about the management key read at
    /// `generation`.
    fn note_management_key(&self, id: &ProxyProfileId, generation: u64, refused: bool) {
        let mut keys = self.refused_keys();
        if refused {
            let at = std::time::Instant::now();
            keys.insert(id.as_str().to_owned(), RefusedKey { generation, at });
        } else {
            keys.remove(id.as_str());
        }
    }

    fn refused_keys(&self) -> MutexGuard<'_, HashMap<String, RefusedKey>> {
        self.refused_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Picks a model the proxy can serve after a limit, from the catalogue
    /// of `access_key` (`None`: the profile's first key). A key the profile
    /// does not have is rejected rather than read as the first.
    pub async fn pick_failover(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
        current: &str,
        policy: &ProxyFailoverPolicy,
    ) -> Result<Option<ProxyFailoverChoice>, ProxyError> {
        self.store.check_key(id, access_key)?;
        let catalog = self.models(id, access_key).await?;
        let limits = self.limits(id).await?;
        Ok(pick_failover(current, policy, &catalog.models, &limits))
    }

    /// Every failover candidate, best first (the head is [`Self::pick_failover`]).
    pub async fn eligible_failovers(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
        current: &str,
        policy: &ProxyFailoverPolicy,
    ) -> Result<Vec<ProxyFailoverChoice>, ProxyError> {
        let catalog = self.models(id, access_key).await?;
        let limits = self.limits(id).await?;
        Ok(crate::failover::eligible_failovers(
            current,
            policy,
            &catalog.models,
            &limits,
        ))
    }

    /// The override a session of `kind` should receive, if its profile is on.
    ///
    /// This is deliberately synchronous: a session start must not wait for a
    /// network probe. The thread's model is used as chosen; there is no
    /// default to fall back to. The session carries the access key the
    /// harness's toggle chose.
    pub fn override_for(&self, kind: HarnessKind, model: &str) -> Option<AppliedOverride> {
        let active = self.store.active_for(kind)?;
        let key = active.key();
        let target = ProxyTarget {
            profile_id: active.profile.id.as_str(),
            base_url: &active.profile.base_url,
            api_key: key.and_then(|key| key.secret.as_deref()),
            model,
        };
        let recipe = for_harness(kind, &target);
        Some(AppliedOverride::from_recipe(&active.profile, key, recipe))
    }

    /// The cached capabilities for one profile, re-probing after the TTL.
    pub async fn capabilities(&self, id: &ProxyProfileId) -> Result<ProxyCapabilities, ProxyError> {
        if let Some(caps) = self.fresh_capabilities(id) {
            return Ok(caps);
        }
        self.forget_capabilities(id);
        Ok(self.test(id).await?.capabilities)
    }

    /// Reads per-call throughput from the fork's management API.
    ///
    /// Returns an empty list when the profile is reachable but the fork's
    /// performance route is absent: callers use [`Self::profiles`] capabilities
    /// to decide whether polling is worthwhile.
    pub async fn performance(
        &self,
        id: &ProxyProfileId,
        since: chrono::DateTime<Utc>,
        until: chrono::DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<crate::performance::PerformanceCall>, ProxyError> {
        let resolved = self.store.get(id).ok_or_else(|| not_found(id))?;
        // Without a key that works there is nothing to read, and finding that
        // out again would cost one of the few tries the proxy allows.
        if resolved.management_key.is_none() || self.management_key_refused(id) {
            return Err(ProxyError::new(
                ProxyErrorKind::ManagementUnavailable,
                "reading proxy performance needs a working management key",
            )
            .with_hint("Metering falls back to the harness stream; nothing was counted twice"));
        }
        let capabilities = self.capabilities(id).await?;
        if !capabilities.performance {
            return Err(ProxyError::new(
                ProxyErrorKind::ManagementUnavailable,
                "this CLIProxyAPI does not expose /v8/management/performance",
            )
            .with_hint("Metering falls back to the harness stream; nothing was counted twice"));
        }
        crate::performance::read_performance(&self.http, &target(&resolved), since, until, limit)
            .await
    }

    /// Drops cached capabilities and catalogue for one profile, on disk too.
    ///
    /// A read already in flight for it will not be cached.
    pub fn invalidate(&self, id: &ProxyProfileId) {
        self.invalidate_except(id, None);
    }

    fn invalidate_except(&self, id: &ProxyProfileId, current: Option<&ResolvedProfile>) {
        self.forget_capabilities(id);
        let mut state = self.catalog_state();
        *state.generations.entry(id.as_str().to_owned()).or_default() += 1;
        let before = state.catalogs.len();
        state.catalogs.retain(|(profile, key), entry| {
            profile != id.as_str()
                || current
                    .and_then(|p| profile_source(p, key.as_deref()))
                    .as_ref()
                    == Some(&entry.source)
        });
        if state.catalogs.len() != before {
            self.persist_catalogs(&state);
        }
    }

    /// Waits until the catalogue file reflects every change so far.
    pub async fn catalogs_persisted(&self) {
        self.catalog_file.flushed().await;
    }

    fn forget_capabilities(&self, id: &ProxyProfileId) {
        self.capabilities_cache().remove(id.as_str());
    }

    /// The catalogue cached from the last read with `access_key` (`None`:
    /// the profile's first key), if any.
    pub fn cached_models(
        &self,
        id: &ProxyProfileId,
        access_key: Option<&str>,
    ) -> Option<ProxyModelCatalog> {
        let key = self.store.effective_key(id, access_key)?;
        if access_key.is_some() && key.as_deref() != access_key {
            return None;
        }
        self.catalog_state()
            .catalogs
            .get(&(id.as_str().to_owned(), key))
            .map(|entry| entry.catalog.clone())
    }

    /// Cached model ids for pickers.
    pub fn model_ids(&self, id: &ProxyProfileId, access_key: Option<&str>) -> Vec<String> {
        self.cached_models(id, access_key)
            .map(|catalog| catalog.models.into_iter().map(|model| model.id).collect())
            .unwrap_or_default()
    }

    fn capabilities_cache(&self) -> MutexGuard<'_, HashMap<String, ProxyCapabilities>> {
        self.capabilities
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn store_capabilities(&self, id: &ProxyProfileId, capabilities: ProxyCapabilities) {
        self.capabilities_cache()
            .insert(id.as_str().to_owned(), capabilities);
    }

    fn catalog_state(&self) -> MutexGuard<'_, CatalogState> {
        self.catalogs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Queues the catalogue file for an atomic write off this thread.
    ///
    /// Called under the catalogue lock so snapshots queue in order; the
    /// write itself (with its fsync) runs on a blocking thread. Persistence
    /// is a cache: a failed write is logged and the in-memory catalogue
    /// stays authoritative for this run.
    fn persist_catalogs(&self, state: &CatalogState) {
        let mut entries: Vec<CachedCatalog> = state.catalogs.values().cloned().collect();
        entries.sort_by(|left, right| {
            let (left, right) = (&left.catalog, &right.catalog);
            (&left.profile_id, &left.access_key).cmp(&(&right.profile_id, &right.access_key))
        });
        self.catalog_file.submit(&CatalogFile {
            catalogs: BTreeMap::new(),
            entries,
        });
    }

    /// Moves the configuration revision on and announces the new list.
    /// Called under the profiles gate's write side.
    fn emit_profiles(&self) {
        let config_revision = self.config_revision.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.events.send(ProxyEvent::ProfilesChanged {
            profiles: self.profiles(),
            config_revision,
        });
    }

    /// Cached capabilities, re-probing values older than the TTL.
    ///
    /// Returns immediately; stale values are returned until an async caller
    /// refreshes them with [`Self::capabilities`]. The TTL still governs the
    /// cache because [`Self::capabilities`] removes stale entries first.
    fn fresh_capabilities(&self, id: &ProxyProfileId) -> Option<ProxyCapabilities> {
        let cached = self.capabilities_cache().get(id.as_str()).cloned()?;
        let age = Utc::now()
            .signed_duration_since(cached.detected_at)
            .to_std()
            .unwrap_or_default();
        (age < self.ttl).then_some(cached)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct CatalogFile {
    /// One catalogue per profile, keyed by profile id: the layout before
    /// access keys. Read, never written.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    catalogs: BTreeMap<String, ProxyModelCatalog>,
    /// One catalogue per profile and access key.
    #[serde(default)]
    entries: Vec<CachedCatalog>,
}

/// Loads the last catalogues, keeping only those whose profile and access
/// key still exist.
///
/// A catalogue from before access keys was read with the profile's only
/// key, which is now its first; it is kept as that key's.
fn load_catalogs(path: &Path, store: &ProfileStore) -> HashMap<CatalogKey, CachedCatalog> {
    let file: CatalogFile = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, "ignoring an unreadable proxy model catalogue");
            CatalogFile::default()
        }),
        Err(_) => CatalogFile::default(),
    };
    let legacy = file.catalogs.into_iter().filter_map(|(id, mut catalog)| {
        let profile = ProxyProfileId::new(id);
        catalog.access_key = store.effective_key(&profile, None)?;
        catalog.profile_id = profile;
        Some(CachedCatalog {
            catalog,
            source: String::new(),
        })
    });
    let mut catalogs = HashMap::new();
    let mut profiles = HashMap::new();
    for mut entry in legacy.chain(file.entries) {
        let id = &entry.catalog.profile_id;
        let key = entry.catalog.access_key.clone();
        let profile = profiles.entry(id.clone()).or_insert_with(|| store.get(id));
        let Some(source) = profile
            .as_ref()
            .and_then(|p| profile_source(p, key.as_deref()))
        else {
            continue;
        };
        // Pre-fingerprint snapshots inherit their profile's current source.
        if entry.source.is_empty() || entry.source == source {
            entry.source = source;
            catalogs.insert((id.as_str().to_owned(), key), entry);
        }
    }
    catalogs
}

/// How a leader's read ended.
enum Read {
    /// The result reflects the profile as it is now (and was cached).
    Current(ModelsResult),
    /// The profile was edited or removed during the read; nothing was cached.
    Stale(ModelsResult),
}

fn not_found(id: &ProxyProfileId) -> ProxyError {
    ProxyError::new(
        ProxyErrorKind::NotFound,
        format!("proxy profile `{id}` does not exist"),
    )
    .with_hint("Refresh the profile list, then choose an existing profile")
}

fn target(profile: &ResolvedProfile) -> ProbeTarget {
    ProbeTarget::new(
        profile.base_url.clone(),
        profile.management_key.clone(),
        None,
    )
    .with_access_keys(
        profile
            .access_keys
            .iter()
            .map(|key| ProbeKey {
                label: Some(key.label.clone()),
                secret: key.secret.clone(),
                unreadable: key.unreadable,
            })
            .collect(),
    )
}

/// A model id that is only served by the proxy, for live tests and diagnostics.
pub fn proxy_only_model(models: &[ProxyModel]) -> Option<&ProxyModel> {
    models
        .iter()
        .find(|model| model.source == rein_protocol::ProxyModelSource::OpenAi)
}
