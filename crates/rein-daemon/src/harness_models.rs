//! Cached model lists for every harness on this host.
//!
//! The model picker must open instantly, but asking a harness CLI for its
//! models takes between a fraction of a second (OpenCode) and several seconds
//! (an ACP session). So the daemon keeps the last list per harness in
//! `harness-models.json`, answers every read from memory, and re-detects in
//! the background: once for every harness at startup, on a manual refresh,
//! and whenever a harness has never been read. Every change is broadcast so
//! each connected client updates without asking again.
//!
//! A harness routed through a CLIProxyAPI profile (its toggle is on) lists
//! the catalogue of the access key its toggle uses instead; the proxy
//! service owns and persists it.
//!
//! Each configured ACP agent (the `acp` harness) has a list of its own, from
//! the models its last successful probe advertised. The agent store keeps
//! those. Agents are third-party commands, so this service starts one only
//! at startup when it has no stored models, when it is added or edited, and
//! on a refresh from a device that may probe agents; any other device only
//! reads the stored list.
//!
//! A device that may not probe agents (a view-scope device) is held to one
//! refresh per list every [`REFRESH_INTERVAL`]; a refresh inside that window
//! answers with the current lists without detecting again.
//!
//! Every catalogue carries a `revision` from one daemon-wide counter, bumped
//! on every change, so a client can tell a stale reply from a newer event.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    AcpAgentModel, HarnessKind, HarnessModel, HarnessModelCatalog, HarnessModelSource,
    HarnessModelStatus, ProxyEvent, ProxyModelCatalog,
};
use rein_proxy::{ProxyRoute, SnapshotWriter};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::harnesses::{HarnessCatalog, all_harness_kinds};

/// File name of the persisted lists, in the daemon data directory.
pub const MODELS_FILE: &str = "harness-models.json";

/// Backstop over each adapter's own probe deadline.
const PROBE_BACKSTOP: Duration = Duration::from_secs(90);

const EVENT_CAPACITY: usize = 64;

/// The shortest gap between two refreshes of one list asked for by a device
/// that may not probe agents.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// One configured ACP agent, as the model service needs it.
#[derive(Clone, Debug)]
pub struct AgentSnapshot {
    /// Instance id.
    pub id: String,
    /// Whether its command resolves to an executable on this host.
    pub installed: bool,
    /// Models from its last successful probe.
    pub models: Vec<AcpAgentModel>,
    /// Thinking levels its last successful probe's session offered.
    pub efforts: Vec<String>,
    /// The model its last successful probe's session opened on, if it named
    /// one; the list marks it as the default.
    pub current_model: Option<String>,
    /// The thinking level that session opened on.
    pub current_effort: Option<String>,
    /// Whether its last successful probe found it can load or resume a
    /// session; `None` when it was never probed (or by an older daemon).
    pub resumes: Option<bool>,
    /// Identifies the configuration: a probe of another one says nothing
    /// about this one.
    pub fingerprint: String,
}

/// Where configured ACP agents and their probes come from.
#[async_trait::async_trait]
pub trait AgentModelSource: Send + Sync {
    /// Every configured agent, in configuration order.
    fn agents(&self) -> Vec<AgentSnapshot>;

    /// One configured agent, without resolving the others' commands.
    fn agent(&self, id: &str) -> Option<AgentSnapshot> {
        self.agents().into_iter().find(|agent| agent.id == id)
    }

    /// Which configuration the agent has now: it changes on every edit, so a
    /// fact remembered about an older configuration is known stale. `None`
    /// when the source does not track it. Must stay cheap.
    fn agent_revision(&self, id: &str) -> Option<u64> {
        let _ = id;
        None
    }

    /// Whether the agent's last probe said it can load or resume a session;
    /// `None` when it was never probed. Must stay cheap: thread summaries ask
    /// on every update.
    fn agent_resumes(&self, id: &str) -> Option<bool> {
        self.agent(id).and_then(|agent| agent.resumes)
    }

    /// Probes one agent and stores what it advertised. `Err` says why it
    /// failed; the store keeps the last good list either way.
    async fn probe(&self, id: &str) -> Result<(), String>;

    /// Fires whenever an agent is added, edited, removed or re-probed.
    fn subscribe(&self) -> broadcast::Receiver<()>;
}

/// The last native list for one harness.
#[derive(Clone, Debug, Default)]
struct NativeEntry {
    models: Vec<HarnessModel>,
    fetched_at: Option<DateTime<Utc>>,
    error: Option<String>,
    /// `Some(false)` once detection found no installation.
    installed: Option<bool>,
}

/// The outcome of this daemon's last probe of one agent configuration.
#[derive(Clone, Debug)]
struct AgentResult {
    fingerprint: String,
    fetched_at: Option<DateTime<Utc>>,
    error: Option<String>,
    /// The agent's command was missing, so nothing was started.
    unavailable: bool,
}

/// One cached list: a built-in harness, or a configured ACP agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Harness(HarnessKind),
    Agent(String),
}

/// Where one detection reads a list from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    /// The harness CLI itself.
    Native,
    /// The catalogue of the profile whose toggle routes the harness, read
    /// with the access key that toggle uses.
    Proxy(ProxyRoute),
    /// One configured agent, by its configuration's fingerprint.
    Agent(String),
}

/// One list to read, with the agent configuration it is read against
/// (`None` for a harness).
type Target = (Key, Option<AgentSnapshot>);

impl Source {
    fn for_route(route: Option<ProxyRoute>) -> Self {
        route.map_or(Self::Native, Self::Proxy)
    }
}

#[derive(Default)]
struct State {
    native: HashMap<HarnessKind, NativeEntry>,
    /// Last proxy catalogue failure per routed harness, with the profile and
    /// key it was read with. An error from any other route than the one
    /// routing the harness now is stale and ignored.
    proxy_errors: HashMap<HarnessKind, (ProxyRoute, String)>,
    /// This daemon's last probe of each agent.
    agents: HashMap<String, AgentResult>,
    /// Lists with a detection running, and the source each one reads.
    inflight: HashMap<Key, Source>,
    /// When each list was last refreshed on request.
    refreshed_at: HashMap<Key, Instant>,
    /// Bumped on every change to any catalogue.
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct PersistedEntry {
    harness: HarnessKind,
    models: Vec<HarnessModel>,
    fetched_at: DateTime<Utc>,
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedFile {
    #[serde(default)]
    harnesses: Vec<PersistedEntry>,
}

/// Model detection and its cache.
pub struct HarnessModelService {
    catalog: Arc<dyn HarnessCatalog>,
    proxy: Option<Arc<rein_proxy::ProxyService>>,
    agents: Option<Arc<dyn AgentModelSource>>,
    file: Option<SnapshotWriter>,
    state: Mutex<State>,
    events: broadcast::Sender<HarnessModelCatalog>,
}

impl HarnessModelService {
    /// Builds the service, loading the persisted lists from `path` (when
    /// given) so the first read is already answered.
    pub fn new(
        catalog: Arc<dyn HarnessCatalog>,
        proxy: Option<Arc<rein_proxy::ProxyService>>,
        agents: Option<Arc<dyn AgentModelSource>>,
        path: Option<PathBuf>,
    ) -> Self {
        // Seeded from the clock so revisions keep rising across a restart and
        // a client holding the previous run's lists accepts the new ones.
        let mut state = State {
            revision: u64::try_from(Utc::now().timestamp_micros()).unwrap_or(1),
            ..State::default()
        };
        if let Some(path) = &path {
            for entry in load(path) {
                // A list an older daemon wrote starts with a `default`
                // placeholder that carried the harness's default; without it
                // the list cannot say which model to start on. Drop the whole
                // list so the startup detection refills it, rather than
                // starting pickers on whatever happens to be first.
                if entry
                    .models
                    .iter()
                    .any(|model| rein_harness::models::is_default_placeholder(&model.id))
                {
                    continue;
                }
                state.native.insert(
                    entry.harness,
                    NativeEntry {
                        models: entry.models,
                        fetched_at: Some(entry.fetched_at),
                        error: None,
                        installed: None,
                    },
                );
            }
        }
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            catalog,
            proxy,
            agents,
            file: path.map(SnapshotWriter::new),
            state: Mutex::new(state),
            events,
        }
    }

    /// Subscribes to catalogue changes.
    pub fn subscribe(&self) -> broadcast::Receiver<HarnessModelCatalog> {
        self.events.subscribe()
    }

    /// Starts detection for every registered harness and for each
    /// configured agent with no stored models, and follows proxy and agent
    /// changes. Called once when the daemon starts serving.
    ///
    /// A harness CLI lists its models read-only and quickly, so it is read
    /// on every start. An agent is a third-party command (and an ACP session
    /// is slow), so one that already has a stored list keeps it until a
    /// refresh from a device that may probe it, or an edit.
    pub fn start(self: &Arc<Self>) {
        let targets = self
            .targets(None, None)
            .into_iter()
            .filter(|(_, agent)| agent.as_ref().is_none_or(|agent| agent.models.is_empty()))
            .collect();
        self.refresh_targets(targets, true);
        if let Some(proxy) = &self.proxy {
            self.follow_proxy(proxy.subscribe());
        }
        if let Some(agents) = &self.agents {
            self.follow_agents(agents.subscribe());
        }
    }

    /// Follows proxy events for as long as the service lives.
    fn follow_proxy(self: &Arc<Self>, mut events: broadcast::Receiver<ProxyEvent>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => Some(event),
                    // Missed events may have flipped a toggle or edited
                    // a profile: treat it as a change to every profile.
                    Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let Some(service) = weak.upgrade() else {
                    break;
                };
                match event {
                    Some(event) => service.on_proxy_event(&event),
                    None => service.on_profiles_changed(),
                }
            }
        });
    }

    /// Follows agent configuration changes for as long as the service lives.
    fn follow_agents(self: &Arc<Self>, mut changes: broadcast::Receiver<()>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    // A missed change is still a change: re-read them all.
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
                let Some(service) = weak.upgrade() else {
                    break;
                };
                service.on_agents_changed();
            }
        });
    }

    /// Every registered harness's list and every configured agent's (or just
    /// those of `only`, or just the agent `agent_id`), from the cache.
    ///
    /// Never waits on a CLI or the network. A harness list that has never
    /// been read starts detecting and is reported as such; the result
    /// arrives as an event. `refresh` re-detects the requested lists first.
    /// A configured agent is started only when `probe_agents` (the caller
    /// may run it); a caller that may not is also held to one refresh per
    /// list every [`REFRESH_INTERVAL`].
    pub fn list(
        self: &Arc<Self>,
        refresh: bool,
        only: Option<HarnessKind>,
        agent_id: Option<&str>,
        probe_agents: bool,
    ) -> Vec<HarnessModelCatalog> {
        // One agent snapshot for the whole call: each one resolves the
        // agents' commands on PATH.
        let targets = self.targets(only, agent_id);
        if refresh {
            self.refresh_targets(targets.clone(), probe_agents);
        } else {
            let unread: Vec<Target> = {
                let state = self.lock();
                targets
                    .iter()
                    .filter(|(key, _)| probe_agents || !matches!(key, Key::Agent(_)))
                    .filter(|(key, agent)| self.never_read(&state, key, agent.as_ref()))
                    .cloned()
                    .collect()
            };
            for (key, agent) in unread {
                self.spawn_detect(key, agent);
            }
        }
        let state = self.lock();
        targets
            .iter()
            .filter_map(|(key, agent)| self.view(&state, key, agent.as_ref()))
            .collect()
    }

    /// Re-detects one harness, or every registered harness and (with
    /// `probe_agents`) every configured agent.
    ///
    /// A list that is already detecting is not probed twice.
    pub fn refresh(self: &Arc<Self>, only: Option<HarnessKind>, probe_agents: bool) {
        self.refresh_targets(self.targets(only, None), probe_agents);
    }

    /// Re-detects `targets`. Without `probe_agents`, agents are skipped and
    /// a list refreshed within [`REFRESH_INTERVAL`] is left alone.
    fn refresh_targets(self: &Arc<Self>, targets: Vec<Target>, probe_agents: bool) {
        let now = Instant::now();
        let due: Vec<Target> = {
            let mut state = self.lock();
            targets
                .into_iter()
                .filter(|(key, _)| probe_agents || !matches!(key, Key::Agent(_)))
                .filter(|(key, _)| {
                    let recent = state
                        .refreshed_at
                        .get(key)
                        .is_some_and(|at| now.duration_since(*at) < REFRESH_INTERVAL);
                    if recent && !probe_agents {
                        return false;
                    }
                    state.refreshed_at.insert(key.clone(), now);
                    true
                })
                .collect()
        };
        for (key, agent) in due {
            self.spawn_detect(key, agent);
        }
    }

    /// The reasoning-effort levels the cached list reports for `model` on
    /// `kind` (a placeholder for the harness default, from a thread made by
    /// an older client, reads the entry marked as the default). Empty when the
    /// list does not name the model or reports no levels.
    pub fn reported_efforts(&self, kind: HarnessKind, model: &str) -> Vec<String> {
        let state = self.lock();
        let view = self.harness_view(&state, kind);
        let default = rein_harness::models::is_default_placeholder(model);
        view.models
            .into_iter()
            .find(|entry| {
                if default {
                    entry.is_default
                } else {
                    entry.id == model.trim()
                }
            })
            .map(|entry| entry.efforts)
            .unwrap_or_default()
    }

    /// The levels a configured agent's catalogue names for `model`, as its
    /// list shows them: the probe's levels for the model its session opened
    /// on (or a placeholder for the agent's default), none for another model.
    pub fn agent_reported_efforts(&self, agent_id: &str, model: &str) -> Vec<String> {
        let Some(agent) = self
            .agents
            .as_ref()
            .and_then(|agents| agents.agent(agent_id))
        else {
            return Vec::new();
        };
        let model = model.trim();
        let current = rein_harness::models::is_default_placeholder(model)
            || agent.current_model.as_deref() == Some(model);
        if current { agent.efforts } else { Vec::new() }
    }

    fn kinds(&self, only: Option<HarnessKind>) -> Vec<HarnessKind> {
        let available = self.catalog.available();
        all_harness_kinds()
            .into_iter()
            .filter(|kind| available.contains(kind))
            .filter(|kind| only.is_none_or(|only| only == *kind))
            .collect()
    }

    /// Every list `only` names, each agent's with one snapshot of its
    /// configuration. `agent_id` narrows it to that one agent's list.
    fn targets(&self, only: Option<HarnessKind>, agent_id: Option<&str>) -> Vec<Target> {
        if let Some(id) = agent_id
            && only.is_none_or(|only| only == HarnessKind::Acp)
        {
            let key = Key::Agent(id.to_owned());
            return match self.agent_for(&key) {
                Some(agent) => vec![(key, Some(agent))],
                None => Vec::new(),
            };
        }
        let mut targets: Vec<Target> = self
            .kinds(only)
            .into_iter()
            .map(|kind| (Key::Harness(kind), None))
            .collect();
        if only.is_none_or(|only| only == HarnessKind::Acp) {
            targets.extend(
                self.agent_list()
                    .into_iter()
                    .map(|agent| (Key::Agent(agent.id.clone()), Some(agent))),
            );
        }
        targets
    }

    fn agent_list(&self) -> Vec<AgentSnapshot> {
        self.agents
            .as_ref()
            .map(|agents| agents.agents())
            .unwrap_or_default()
    }

    /// The configured agent behind `key` (`None` for a harness, or for an
    /// agent that is gone). Read before taking the state lock: it resolves
    /// the agent's command on PATH.
    fn agent_for(&self, key: &Key) -> Option<AgentSnapshot> {
        match key {
            Key::Harness(_) => None,
            Key::Agent(id) => self.agents.as_ref()?.agent(id),
        }
    }

    /// The source a detection of `key` would read now, or `None` for an
    /// agent that is no longer configured.
    fn source_for(&self, key: &Key, agent: Option<&AgentSnapshot>) -> Option<Source> {
        match key {
            Key::Harness(kind) => Some(Source::for_route(self.routed(*kind))),
            Key::Agent(_) => agent.map(|agent| Source::Agent(agent.fingerprint.clone())),
        }
    }

    fn never_read(&self, state: &State, key: &Key, agent: Option<&AgentSnapshot>) -> bool {
        if state.inflight.contains_key(key) {
            return false;
        }
        match key {
            Key::Harness(kind) => match self.routed(*kind) {
                Some(route) => {
                    self.proxy_catalog(&route).is_none()
                        && proxy_error(state, *kind, &route).is_none()
                }
                None => state.native.get(kind).is_none_or(|entry| {
                    entry.fetched_at.is_none() && entry.error.is_none() && entry.installed.is_none()
                }),
            },
            // A missing command recorded earlier says nothing about an
            // agent that is installed now.
            Key::Agent(_) => agent.is_some_and(|agent| {
                agent.installed
                    && agent.models.is_empty()
                    && agent_result(state, agent).is_none_or(|result| result.unavailable)
            }),
        }
    }

    /// Starts one detection for `key` unless one is already running.
    ///
    /// The task remembers the source it read. When it ends, it starts again
    /// if the source changed meanwhile (a proxy toggle flipped, a profile was
    /// removed, an agent was edited) or if the list would still count as
    /// never read: a detection never leaves a list on "detecting" with
    /// nothing running.
    fn spawn_detect(self: &Arc<Self>, key: Key, agent: Option<AgentSnapshot>) {
        let Some(source) = self.source_for(&key, agent.as_ref()) else {
            return;
        };
        let view = {
            let mut state = self.lock();
            if state.inflight.contains_key(&key) {
                return;
            }
            state.inflight.insert(key.clone(), source.clone());
            state.revision += 1;
            self.view(&state, &key, agent.as_ref())
        };
        if let Some(view) = view {
            let _ = self.events.send(view);
        }
        let service = Arc::clone(self);
        tokio::spawn(async move {
            match (&key, &source) {
                (Key::Harness(kind), Source::Proxy(route)) => {
                    service.detect_proxy(*kind, route.clone()).await;
                }
                (Key::Harness(kind), _) => service.detect_native(*kind).await,
                (Key::Agent(id), Source::Agent(fingerprint)) => {
                    let installed = agent.as_ref().is_some_and(|agent| agent.installed);
                    service.detect_agent(id, fingerprint, installed).await;
                }
                (Key::Agent(_), _) => {}
            }
            // A probe stores the agent's new models: read it again, once.
            let agent = service.agent_for(&key);
            let (view, again) = {
                let mut state = service.lock();
                state.inflight.remove(&key);
                state.revision += 1;
                let moved = service
                    .source_for(&key, agent.as_ref())
                    .is_some_and(|now| now != source);
                (
                    service.view(&state, &key, agent.as_ref()),
                    moved || service.never_read(&state, &key, agent.as_ref()),
                )
            };
            if let Some(view) = view {
                let _ = service.events.send(view);
            }
            if again {
                service.spawn_detect(key, agent);
            }
        });
    }

    async fn detect_native(&self, kind: HarnessKind) {
        let Some(adapter) = self.catalog.get(kind) else {
            // Not registered in this build: settle as unavailable rather
            // than leaving the harness unread (which would detect again).
            self.lock().native.entry(kind).or_default().installed = Some(false);
            return;
        };
        let detector = Arc::clone(&adapter);
        let install = tokio::task::spawn_blocking(move || detector.detect())
            .await
            .ok()
            .flatten();
        let Some(install) = install else {
            let mut state = self.lock();
            let entry = state.native.entry(kind).or_default();
            entry.installed = Some(false);
            entry.error = None;
            // Drop its old list from disk too.
            self.persist(&state);
            return;
        };

        let result = match tokio::time::timeout(PROBE_BACKSTOP, adapter.list_models(&install)).await
        {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(_) => Err(format!(
                "the CLI did not list its models within {}s",
                PROBE_BACKSTOP.as_secs()
            )),
        };
        let mut state = self.lock();
        let entry = state.native.entry(kind).or_default();
        entry.installed = Some(true);
        match result {
            Ok(models) => {
                entry.models = models;
                entry.fetched_at = Some(Utc::now());
                entry.error = None;
                self.persist(&state);
            }
            Err(error) => {
                tracing::warn!(?kind, %error, "model detection failed; keeping the last list");
                entry.error = Some(error);
            }
        }
    }

    async fn detect_proxy(&self, kind: HarnessKind, route: ProxyRoute) {
        let Some(proxy) = &self.proxy else {
            return;
        };
        let result = proxy
            .models(&route.profile_id, route.access_key.as_deref())
            .await;
        let mut state = self.lock();
        match result {
            Ok(_) => {
                state.proxy_errors.remove(&kind);
            }
            Err(error) => {
                state.proxy_errors.insert(kind, (route, error.to_string()));
            }
        }
    }

    async fn detect_agent(&self, id: &str, fingerprint: &str, installed: bool) {
        let Some(agents) = &self.agents else {
            return;
        };
        if !installed {
            // Settled as unavailable (dropping any earlier probe's error)
            // rather than left looking unread.
            self.lock().agents.insert(
                id.to_owned(),
                AgentResult {
                    fingerprint: fingerprint.to_owned(),
                    fetched_at: None,
                    error: None,
                    unavailable: true,
                },
            );
            return;
        }
        let result = match tokio::time::timeout(PROBE_BACKSTOP, agents.probe(id)).await {
            Ok(result) => result,
            Err(_) => Err(format!(
                "the agent did not answer within {}s",
                PROBE_BACKSTOP.as_secs()
            )),
        };
        if let Err(error) = &result {
            tracing::warn!(agent = id, %error, "agent model probe failed; keeping the last list");
        }
        let (fetched_at, error) = match result {
            Ok(()) => (Some(Utc::now()), None),
            Err(error) => (None, Some(error)),
        };
        self.lock().agents.insert(
            id.to_owned(),
            AgentResult {
                fingerprint: fingerprint.to_owned(),
                fetched_at,
                error,
                unavailable: false,
            },
        );
    }

    fn on_proxy_event(self: &Arc<Self>, event: &ProxyEvent) {
        match event {
            ProxyEvent::ProfilesChanged { .. } => self.on_profiles_changed(),
            ProxyEvent::ModelsChanged {
                profile_id,
                catalog,
            } => {
                let changed = ProxyRoute {
                    profile_id: profile_id.clone(),
                    access_key: catalog.access_key.clone(),
                };
                let affected: Vec<Target> = self
                    .kinds(None)
                    .into_iter()
                    .filter(|kind| self.routed(*kind).as_ref() == Some(&changed))
                    .map(|kind| (Key::Harness(kind), None))
                    .collect();
                self.announce(affected, |state, key| {
                    if let Key::Harness(kind) = key {
                        state.proxy_errors.remove(kind);
                    }
                });
            }
            _ => {}
        }
    }

    /// A toggle flip, edit or removal can change any harness's source.
    ///
    /// An edited profile's catalogue is invalidated, so a harness whose
    /// routed profile has nothing cached drops its last error and reads
    /// again: fixing a profile's URL brings its models back unasked.
    fn on_profiles_changed(self: &Arc<Self>) {
        let targets: Vec<Target> = self
            .kinds(None)
            .into_iter()
            .map(|kind| (Key::Harness(kind), None))
            .collect();
        self.announce(targets, |state, key| {
            let Key::Harness(kind) = key else {
                return;
            };
            // Kept only when it came from the routed profile and that
            // profile still has a cached catalogue (it was not edited).
            let keep = self.routed(*kind).is_some_and(|route| {
                self.proxy_catalog(&route).is_some() && proxy_error(state, *kind, &route).is_some()
            });
            if !keep {
                state.proxy_errors.remove(kind);
            }
        });
    }

    /// An agent was added, edited, removed or probed elsewhere (Settings'
    /// Check). Its list follows; an edited one is read again.
    fn on_agents_changed(self: &Arc<Self>) {
        let configured = self.agent_list();
        {
            let mut state = self.lock();
            state
                .agents
                .retain(|id, _| configured.iter().any(|agent| agent.id == *id));
        }
        let targets = configured
            .into_iter()
            .map(|agent| (Key::Agent(agent.id.clone()), Some(agent)))
            .collect();
        self.announce(targets, |_, _| {});
    }

    /// Broadcasts each list's view after `update`, detecting any that is
    /// left unread.
    fn announce(self: &Arc<Self>, targets: Vec<Target>, update: impl Fn(&mut State, &Key)) {
        for (key, agent) in targets {
            let (view, unread) = {
                let mut state = self.lock();
                update(&mut state, &key);
                state.revision += 1;
                (
                    self.view(&state, &key, agent.as_ref()),
                    self.never_read(&state, &key, agent.as_ref()),
                )
            };
            if let Some(view) = view {
                let _ = self.events.send(view);
            }
            if unread {
                self.spawn_detect(key, agent);
            }
        }
    }

    fn routed(&self, kind: HarnessKind) -> Option<ProxyRoute> {
        self.proxy.as_ref()?.routed(kind)
    }

    fn proxy_catalog(&self, route: &ProxyRoute) -> Option<ProxyModelCatalog> {
        self.proxy
            .as_ref()?
            .cached_models(&route.profile_id, route.access_key.as_deref())
    }

    fn view(
        &self,
        state: &State,
        key: &Key,
        agent: Option<&AgentSnapshot>,
    ) -> Option<HarnessModelCatalog> {
        match key {
            Key::Harness(kind) => Some(self.harness_view(state, *kind)),
            Key::Agent(_) => agent.map(|agent| agent_view(state, agent)),
        }
    }

    fn harness_view(&self, state: &State, kind: HarnessKind) -> HarnessModelCatalog {
        let refreshing = state.inflight.contains_key(&Key::Harness(kind));
        let revision = state.revision;
        if let Some(route) = self.routed(kind) {
            let error = proxy_error(state, kind, &route).map(str::to_owned);
            let profile = route.profile_id.clone();
            return match self.proxy_catalog(&route) {
                Some(catalog) => HarnessModelCatalog {
                    harness: kind,
                    agent_id: None,
                    status: if error.is_some() {
                        HarnessModelStatus::Error
                    } else {
                        HarnessModelStatus::Ready
                    },
                    models: catalog.models.iter().map(proxy_model).collect(),
                    source: HarnessModelSource::Proxy {
                        profile_id: profile,
                        access_key: route.access_key.clone(),
                    },
                    fetched_at: Some(catalog.fetched_at),
                    error,
                    refreshing,
                    revision,
                },
                None => HarnessModelCatalog {
                    harness: kind,
                    agent_id: None,
                    status: match (&error, refreshing) {
                        (Some(_), false) => HarnessModelStatus::Error,
                        _ => HarnessModelStatus::Detecting,
                    },
                    models: Vec::new(),
                    source: HarnessModelSource::Proxy {
                        profile_id: profile,
                        access_key: route.access_key.clone(),
                    },
                    fetched_at: None,
                    error,
                    refreshing,
                    revision,
                },
            };
        }

        let entry = state.native.get(&kind).cloned().unwrap_or_default();
        let status = if entry.installed == Some(false) {
            HarnessModelStatus::Unavailable
        } else if entry.error.is_some() && !(refreshing && entry.fetched_at.is_none()) {
            HarnessModelStatus::Error
        } else if entry.fetched_at.is_some() {
            HarnessModelStatus::Ready
        } else {
            HarnessModelStatus::Detecting
        };
        let unavailable = status == HarnessModelStatus::Unavailable;
        HarnessModelCatalog {
            harness: kind,
            agent_id: None,
            status,
            models: if unavailable {
                Vec::new()
            } else {
                entry.models
            },
            source: HarnessModelSource::Harness,
            fetched_at: if unavailable { None } else { entry.fetched_at },
            error: entry.error,
            refreshing,
            revision,
        }
    }

    /// Queues the native lists for an atomic write off this thread.
    ///
    /// Called under the state lock so snapshots queue in order; the write
    /// and its fsync run on a blocking thread, newest snapshot first.
    fn persist(&self, state: &State) {
        let Some(file) = &self.file else {
            return;
        };
        let mut harnesses: Vec<PersistedEntry> = state
            .native
            .iter()
            // An uninstalled harness's old list would come back as ready
            // after a restart, before detection says it is gone again.
            .filter(|(_, entry)| entry.installed != Some(false))
            .filter_map(|(kind, entry)| {
                Some(PersistedEntry {
                    harness: *kind,
                    models: entry.models.clone(),
                    fetched_at: entry.fetched_at?,
                })
            })
            .collect();
        harnesses.sort_by_key(|entry| entry.harness.slug());
        file.submit(&PersistedFile { harnesses });
    }

    /// Waits until the lists file reflects every change so far.
    pub async fn persisted(&self) {
        if let Some(file) = &self.file {
            file.flushed().await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl crate::threads::ReportedEfforts for HarnessModelService {
    fn reported_efforts(&self, harness: HarnessKind, model: &str) -> Vec<String> {
        HarnessModelService::reported_efforts(self, harness, model)
    }

    fn agent_reported_efforts(&self, agent_id: &str, model: &str) -> Vec<String> {
        HarnessModelService::agent_reported_efforts(self, agent_id, model)
    }

    fn agent_resumes(&self, agent_id: &str) -> Option<bool> {
        self.agents
            .as_ref()
            .and_then(|agents| agents.agent_resumes(agent_id))
    }

    fn agent_revision(&self, agent_id: &str) -> Option<u64> {
        self.agents
            .as_ref()
            .and_then(|agents| agents.agent_revision(agent_id))
    }
}

/// This daemon's last probe of `agent`'s current configuration, if any.
fn agent_result<'a>(state: &'a State, agent: &AgentSnapshot) -> Option<&'a AgentResult> {
    state
        .agents
        .get(&agent.id)
        .filter(|result| result.fingerprint == agent.fingerprint)
}

/// One configured agent's list: the models its last good probe advertised,
/// with the one its session opened on marked as the default.
fn agent_view(state: &State, agent: &AgentSnapshot) -> HarnessModelCatalog {
    let refreshing = state.inflight.contains_key(&Key::Agent(agent.id.clone()));
    let result = agent_result(state, agent);
    let error = result.and_then(|result| result.error.clone());
    // The store keeps the last good probe's models; an empty list counts as
    // read once a probe of this configuration succeeded.
    let read = !agent.models.is_empty()
        || result.is_some_and(|result| result.error.is_none() && !result.unavailable);
    let status = if !agent.installed {
        HarnessModelStatus::Unavailable
    } else if error.is_some() && !(refreshing && !read) {
        HarnessModelStatus::Error
    } else if read {
        HarnessModelStatus::Ready
    } else {
        HarnessModelStatus::Detecting
    };
    let listed = agent.installed && read;
    HarnessModelCatalog {
        harness: HarnessKind::Acp,
        agent_id: Some(agent.id.clone()),
        status,
        models: if listed {
            rein_harness::models::agent_models(
                &agent.models,
                &agent.efforts,
                agent.current_model.as_deref(),
                agent.current_effort.as_deref(),
            )
        } else {
            Vec::new()
        },
        source: HarnessModelSource::Harness,
        fetched_at: result.and_then(|result| result.fetched_at),
        error: if agent.installed { error } else { None },
        refreshing,
        revision: state.revision,
    }
}

/// The last catalogue error for `kind`, if it came from `route`.
fn proxy_error<'a>(state: &'a State, kind: HarnessKind, route: &ProxyRoute) -> Option<&'a str> {
    state
        .proxy_errors
        .get(&kind)
        .filter(|(from, _)| from == route)
        .map(|(_, error)| error.as_str())
}

fn proxy_model(model: &rein_protocol::ProxyModel) -> HarnessModel {
    HarnessModel {
        id: model.id.clone(),
        display_name: model.display_name.clone(),
        description: None,
        // A proxy catalogue says nothing about a default; the picker starts
        // on its first model.
        is_default: false,
        efforts: Vec::new(),
        effort_unsupported: false,
        default_effort: None,
    }
}

fn load(path: &std::path::Path) -> Vec<PersistedEntry> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<PersistedFile>(&bytes)
            .map(|file| file.harnesses)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "ignoring an unreadable harness model cache");
                Vec::new()
            }),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
