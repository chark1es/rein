//! Device providers: devices that are not a computer's (ADR-153).
//!
//! A person with admin access adds one in Settings → Labs with an access token
//! of its own: Expo Simulators ([`eas`]) or a Simlock pool ([`simlock`]). Its
//! id has a dot (`eas.1f2e3d4c`), which no device host's has, so
//! `<provider id>/<device>` names its devices everywhere a device id goes.
//!
//! The configuration is in [`PROVIDERS_FILE`]; a token is in the OS keychain or
//! rein's encrypted secret file, is never sent to a client, and only goes to
//! the address it was saved for.

pub mod eas;
pub mod http;
pub mod input_socket;
pub mod simlock;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use image::DynamicImage;
use rein_protocol::{
    DEVICE_PROVIDER_SLOTS_MAX, DEVICE_PROVIDER_TOKEN_MAX, DEVICE_PROVIDERS_MAX, DeviceHostState,
    DeviceHostView, DeviceInput, DeviceProviderConfig, DeviceProviderEntry, DeviceProviderSetup,
    DeviceSummary, EAS_SESSION_MAX_MINUTES, ProtoError, ProtoErrorCode, SIMLOCK_LEASE_MAX_MINUTES,
};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{DeviceService, InputOrigin, full_id, hosts, not_saved, proto};
use crate::forge::SecretStore;
use eas::Eas;
use simlock::Simlock;

/// The file in the data folder that holds the providers, without tokens.
pub const PROVIDERS_FILE: &str = "device-providers.json";
/// Where each Expo provider records its sessions.
const SESSIONS_DIR: &str = "device/eas";

/// Whether `id` is a provider's, not a device host's.
pub fn is_provider_id(id: &str) -> bool {
    id.contains('.')
}

/// The number of a session or lease from the moment it is asked for. A
/// provider's device keeps its id from one to the next, so whoever holds a
/// device holds it by this number too: none is ever given twice.
fn next_run() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The device hub, once there is one.
type Hub = Arc<OnceLock<Weak<DeviceService>>>;

/// Tells the device hub that a provider's session or lease is over, or is
/// being ended, however that came about.
pub struct Ended {
    provider: String,
    hub: Hub,
}

impl Ended {
    /// `run`, which `raw` stood for, is over. Called under the backend's own
    /// lock on its slots, in the step that makes the run unusable: nobody can
    /// find the device's next run before all that belonged to this one is
    /// gone. The hub must never hold a lock of its own while it asks a
    /// provider about its slots.
    fn tell(&self, raw: &str, run: u64) {
        if let Some(hub) = self.hub.get().and_then(Weak::upgrade) {
            hub.run_ended(&full_id(Some(&self.provider), raw), run);
        }
    }
}

/// The answer to a stop of a run that is not there (any more).
pub(super) fn not_running() -> ProtoError {
    proto(
        ProtoErrorCode::Conflict,
        "The device is not running",
        "List the devices again",
    )
}

/// What a provider has now.
#[derive(Clone, Debug, Default)]
pub struct Listed {
    /// Its devices, their ids without the provider's.
    pub devices: Vec<DeviceSummary>,
    /// What went wrong lately.
    pub problems: Vec<String>,
    /// Why it cannot be used.
    pub error: Option<String>,
    /// It has not answered yet.
    pub connecting: bool,
}

/// How `agent-device` here drives a device elsewhere.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteDaemon {
    /// `AGENT_DEVICE_DAEMON_BASE_URL`, unless its state folder has it.
    pub url: Option<String>,
    /// `AGENT_DEVICE_DAEMON_AUTH_TOKEN`: good for this device only.
    pub token: String,
    /// The options every call gets before the session.
    pub bound: Vec<String>,
    /// The one session the device has, when it can't have one for each
    /// thread. Only one thread at a time gets a command for it (see
    /// [`super::agent_cli::Launcher::exclusive`]). Each thread has its own
    /// session when absent.
    pub session: Option<String>,
    /// Its state folder; rein's own when absent.
    pub state_dir: Option<PathBuf>,
    /// Whether closing the session would give the device back.
    pub holds_lease: bool,
}

impl std::fmt::Debug for RemoteDaemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteDaemon")
            .field("url", &self.url)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// A provider's running device.
#[derive(Clone, Debug)]
pub enum Running {
    /// An Expo Simulators session.
    Eas(Arc<eas::Session>),
    /// A Simlock lease.
    Simlock(Arc<simlock::Lease>),
}

impl Running {
    /// Its screen now.
    pub async fn still(&self) -> Result<DynamicImage, String> {
        match self {
            Self::Eas(session) => session.still().await,
            Self::Simlock(lease) => lease.still().await,
        }
    }

    /// Sends it one input.
    pub async fn input(&self, input: &DeviceInput) -> Result<(), ProtoError> {
        match self {
            Self::Eas(session) => session.input(input).await,
            Self::Simlock(lease) => lease.input(input).await,
        }
    }

    /// How long its screen may go without a new still while nobody touches
    /// it, when that is longer than usual.
    pub fn idle_interval(&self) -> Option<Duration> {
        match self {
            Self::Eas(session) => session.idle_interval(),
            Self::Simlock(_) => None,
        }
    }
}

/// Reads an image off the async threads.
async fn decode_image(bytes: Vec<u8>) -> Result<DynamicImage, String> {
    tokio::task::spawn_blocking(move || image::load_from_memory(&bytes))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("the screenshot could not be read: {error}"))
}

enum Backend {
    Eas(Arc<Eas>),
    Simlock(Arc<Simlock>),
}

/// One saved provider.
pub struct Provider {
    config: RwLock<DeviceProviderConfig>,
    backend: Backend,
}

impl Provider {
    /// The provider, as saved.
    pub fn config(&self) -> DeviceProviderConfig {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Asks it what it has, where that takes asking.
    pub async fn refresh(&self) {
        if let Backend::Simlock(pool) = &self.backend {
            pool.refresh().await;
        }
    }

    /// What it had when last asked.
    pub fn list(&self) -> Listed {
        match &self.backend {
            Backend::Eas(eas) => eas.list(),
            Backend::Simlock(pool) => pool.list(),
        }
    }

    /// It as a host in a listing.
    pub fn view(&self, listed: &Listed) -> DeviceHostView {
        let config = self.config();
        DeviceHostView {
            id: config.id,
            label: config.label,
            state: if listed.error.is_some() {
                DeviceHostState::Unreachable
            } else if listed.connecting {
                DeviceHostState::Connecting
            } else {
                DeviceHostState::Ready
            },
            message: listed.error.clone(),
            tools: Vec::new(),
        }
    }

    /// Starts the device `raw`. `approved` is the time limit a person agreed
    /// to pay for.
    pub async fn start(
        &self,
        raw: &str,
        origin: InputOrigin,
        approved: Option<u32>,
        agent_version: Option<String>,
    ) -> Result<(), ProtoError> {
        match &self.backend {
            Backend::Eas(eas) => eas.start(raw, origin, approved, agent_version).await,
            Backend::Simlock(pool) => pool.start(raw).await,
        }
    }

    /// Ends the device `raw`, also while it is starting. With `run`, only
    /// while that still is what `raw` stands for.
    pub async fn stop(&self, raw: &str, run: Option<u64>) -> Result<(), ProtoError> {
        match &self.backend {
            Backend::Eas(eas) => eas.stop(raw, run).await,
            Backend::Simlock(pool) => pool.stop(raw, run).await,
        }
    }

    fn stop_all(&self) {
        match &self.backend {
            Backend::Eas(eas) => eas.stop_all(),
            Backend::Simlock(pool) => pool.stop_all(),
        }
    }

    /// The device `raw` and the number of its run, while it runs.
    pub fn running(&self, raw: &str) -> Option<(u64, Running)> {
        match &self.backend {
            Backend::Eas(eas) => eas
                .running(raw)
                .map(|(run, session)| (run, Running::Eas(session))),
            Backend::Simlock(pool) => pool
                .running(raw)
                .map(|(run, lease)| (run, Running::Simlock(lease))),
        }
    }

    /// Whether `raw` still is the running device it was as `run`.
    pub fn runs(&self, raw: &str, run: u64) -> bool {
        self.running(raw).is_some_and(|(now, _)| now == run)
    }

    /// Why `raw` did not start lately.
    pub fn failure(&self, raw: &str) -> Option<String> {
        let since = Duration::from_secs(10 * 60);
        match &self.backend {
            Backend::Eas(eas) => eas.failure(raw, since),
            Backend::Simlock(pool) => pool.failure(raw, since),
        }
    }
}

/// [`PROVIDERS_FILE`]'s content.
#[derive(Default, Serialize, Deserialize)]
struct ProvidersFile {
    #[serde(default)]
    providers: Vec<DeviceProviderConfig>,
}

/// Keeps an Expo provider still while its token is replaced.
struct Frozen<'a>(&'a Eas);

impl<'a> Frozen<'a> {
    /// `None` when `token` would replace one that a session may still need;
    /// see [`Eas::freeze_for`].
    fn new(eas: &'a Eas, token: &str) -> Option<Self> {
        // Construct the guard only after acquiring the freeze. Dropping a
        // guard on a refused save would wake every session for another poll.
        if eas.freeze_for(token) {
            Some(Self(eas))
        } else {
            None
        }
    }
}

impl Drop for Frozen<'_> {
    fn drop(&mut self) {
        self.0.thaw();
    }
}

/// The daemon's device providers.
pub struct Providers {
    data_dir: PathBuf,
    path: PathBuf,
    tokens: SecretStore,
    client: reqwest::Client,
    /// Expo's API, which tests replace.
    expo: Url,
    poll: Duration,
    all: RwLock<Vec<Arc<Provider>>>,
    write: Mutex<()>,
    hub: Hub,
}

fn invalid(message: &str) -> ProtoError {
    proto(
        ProtoErrorCode::InvalidRequest,
        message,
        "Change it, then save",
    )
}

/// Checks a person's limits and returns them as they are saved.
fn check_setup(setup: DeviceProviderSetup) -> Result<DeviceProviderSetup, &'static str> {
    match setup {
        DeviceProviderSetup::Eas {
            app_id,
            max_minutes,
            idle_minutes,
            max_sessions,
            agents_may_start,
        } => {
            let app_id = uuid::Uuid::parse_str(app_id.trim())
                .map_err(|_| "The project id is the one under extra.eas.projectId in app.json")?
                .hyphenated()
                .to_string();
            if !(1..=EAS_SESSION_MAX_MINUTES).contains(&max_minutes) {
                return Err("An Expo session runs for 1 to 115 minutes");
            }
            if !(1..=max_minutes).contains(&idle_minutes) {
                return Err("The idle limit is at least a minute and at most the time limit");
            }
            if !(1..=DEVICE_PROVIDER_SLOTS_MAX).contains(&max_sessions) {
                return Err("Between 1 and 8 devices may run at once");
            }
            Ok(DeviceProviderSetup::Eas {
                app_id,
                max_minutes,
                idle_minutes,
                max_sessions,
                agents_may_start,
            })
        }
        DeviceProviderSetup::Simlock {
            url,
            max_minutes,
            max_leases,
        } => {
            let mut url = http::check_url(&url)?;
            url.set_query(None);
            url.set_fragment(None);
            if !(1..=SIMLOCK_LEASE_MAX_MINUTES).contains(&max_minutes) {
                return Err("A lease is kept for 1 minute to 24 hours");
            }
            if !(1..=DEVICE_PROVIDER_SLOTS_MAX).contains(&max_leases) {
                return Err("Between 1 and 8 devices may run at once");
            }
            Ok(DeviceProviderSetup::Simlock {
                url: url.to_string(),
                max_minutes,
                max_leases,
            })
        }
    }
}

fn check_token(raw: &str) -> Result<String, &'static str> {
    let token = raw.trim();
    if token.is_empty() {
        return Err("Enter the access token");
    }
    if token.len() > DEVICE_PROVIDER_TOKEN_MAX || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("That is not an access token");
    }
    Ok(token.to_owned())
}

/// A checked setup as its backend takes it.
enum Checked {
    Eas(eas::Setup),
    Simlock(simlock::Setup),
}

fn checked(setup: &DeviceProviderSetup) -> Result<Checked, &'static str> {
    Ok(match setup.clone() {
        DeviceProviderSetup::Eas {
            app_id,
            max_minutes,
            idle_minutes,
            max_sessions,
            agents_may_start,
        } => Checked::Eas(eas::Setup {
            app_id,
            max_minutes,
            idle_minutes,
            max_sessions,
            agents_may_start,
        }),
        DeviceProviderSetup::Simlock {
            url,
            max_minutes,
            max_leases,
        } => Checked::Simlock(simlock::Setup {
            url: http::check_url(&url)?,
            max_minutes,
            max_leases,
        }),
    })
}

impl Providers {
    /// Opens the providers in `data_dir`. Expo sessions a previous rein left
    /// are taken up again, or stopped when `wanted` (Labs → Devices) is
    /// false.
    pub fn open(data_dir: &Path, wanted: bool) -> Self {
        let expo = Url::parse(eas::API).expect("Expo's address is a URL");
        Self::open_with(data_dir, wanted, expo, eas::STARTING_POLL)
    }

    /// [`Self::open`] with another Expo API and pace, for tests.
    pub fn open_with(data_dir: &Path, wanted: bool, expo: Url, poll: Duration) -> Self {
        let path = data_dir.join(PROVIDERS_FILE);
        let file: ProvidersFile = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let this = Self {
            data_dir: data_dir.to_owned(),
            path,
            tokens: SecretStore::new(data_dir, "rein-device-providers", "device-provider-token-"),
            client: http::client(),
            expo,
            poll,
            all: RwLock::default(),
            write: Mutex::default(),
            hub: Hub::default(),
        };
        // The file can be edited by hand: it passes the same checks as what
        // a person types.
        let all = file
            .providers
            .into_iter()
            .filter(|config| {
                is_provider_id(&config.id)
                    && config
                        .id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.')
            })
            .filter_map(|mut config| {
                config.setup = check_setup(config.setup).ok()?;
                let token = this.tokens.load(&config.id).unwrap_or_else(|error| {
                    tracing::warn!(%error, "a device provider's token could not be read");
                    None
                });
                this.provider(config, token, wanted)
            })
            .collect();
        *this.all.write().unwrap_or_else(|p| p.into_inner()) = all;
        this
    }

    /// Has the end of every session and lease told to `hub`.
    pub(super) fn attach(&self, hub: &Arc<DeviceService>) {
        let _ = self.hub.set(Arc::downgrade(hub));
    }

    fn provider(
        &self,
        config: DeviceProviderConfig,
        token: Option<String>,
        wanted: bool,
    ) -> Option<Arc<Provider>> {
        let client = self.client.clone();
        let ended = Ended {
            provider: config.id.clone(),
            hub: Arc::clone(&self.hub),
        };
        let backend = match checked(&config.setup).ok()? {
            Checked::Eas(setup) => Backend::Eas(Eas::open(
                client,
                self.expo.clone(),
                self.data_dir
                    .join(SESSIONS_DIR)
                    .join(format!("{}.json", config.id)),
                setup,
                token,
                wanted,
                self.poll,
                ended,
            )),
            Checked::Simlock(setup) => Backend::Simlock(Simlock::open(client, setup, token, ended)),
        };
        Some(Arc::new(Provider {
            config: RwLock::new(config),
            backend,
        }))
    }

    /// Every provider, in the order they were added.
    pub fn all(&self) -> Vec<Arc<Provider>> {
        self.all.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The provider `id` names.
    pub fn get(&self, id: &str) -> Option<Arc<Provider>> {
        self.all()
            .into_iter()
            .find(|provider| provider.config().id == id)
    }

    /// The providers as a person who may change them sees them.
    pub fn entries(&self) -> Vec<DeviceProviderEntry> {
        self.all()
            .iter()
            .map(|provider| DeviceProviderEntry {
                provider: provider.config(),
                has_token: match &provider.backend {
                    Backend::Eas(eas) => eas.has_token(),
                    Backend::Simlock(pool) => pool.has_token(),
                },
            })
            .collect()
    }

    fn save_file(&self, providers: Vec<DeviceProviderConfig>) -> Result<(), ProtoError> {
        let bytes = serde_json::to_vec_pretty(&ProvidersFile { providers })
            .map_err(|error| not_saved(error.to_string()))?;
        crate::rewind::write_atomic(&self.path, &bytes).map_err(not_saved)
    }

    fn save_token(&self, id: &str, token: &str) -> Result<(), ProtoError> {
        self.tokens
            .save(id, token)
            .map_err(|error| not_saved(error.to_string()))
    }

    /// Adds a provider, or changes the one `id` names. Asks nothing of it.
    pub fn save(
        &self,
        id: Option<&str>,
        label: &str,
        setup: DeviceProviderSetup,
        token: Option<&str>,
    ) -> Result<(), ProtoError> {
        let label = hosts::check_label(label).map_err(invalid)?;
        let setup = check_setup(setup).map_err(invalid)?;
        let token = token.map(check_token).transpose().map_err(invalid)?;
        let _write = self.write.lock().unwrap_or_else(|p| p.into_inner());
        let mut configs: Vec<_> = self.all().iter().map(|one| one.config()).collect();
        let Some(id) = id else {
            let token = token.ok_or_else(|| invalid("Enter the access token"))?;
            if configs.len() >= DEVICE_PROVIDERS_MAX {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "This computer has as many device providers as it can keep",
                    "Remove one, then add this one",
                ));
            }
            let kind = match &setup {
                DeviceProviderSetup::Eas { .. } => "eas",
                DeviceProviderSetup::Simlock { .. } => "simlock",
            };
            let config = DeviceProviderConfig {
                id: format!("{kind}.{:08x}", rand::random::<u32>()),
                label,
                setup,
            };
            self.save_token(&config.id, &token)?;
            configs.push(config.clone());
            if let Err(error) = self.save_file(configs) {
                self.tokens.remove(&config.id);
                return Err(error);
            }
            if let Some(provider) = self.provider(config, Some(token), true) {
                self.all
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(provider);
            }
            return Ok(());
        };
        let provider = self.get(id).ok_or_else(|| no_provider(id))?;
        let old = provider.config();
        let next = DeviceProviderConfig {
            id: old.id.clone(),
            label,
            setup,
        };
        let change = checked(&next.setup).map_err(invalid)?;
        match (&provider.backend, &change, &old.setup) {
            (Backend::Eas(_), Checked::Eas(_), _) => {}
            (
                Backend::Simlock(pool),
                Checked::Simlock(new),
                DeviceProviderSetup::Simlock { url, .. },
            ) if *url != new.url.as_str() => {
                // The saved token was made for another address.
                if token.is_none() {
                    return Err(invalid("Enter the agent token for the new address"));
                }
                if pool.busy() {
                    return Err(proto(
                        ProtoErrorCode::Conflict,
                        "Devices of this pool are running",
                        "Stop them, then change its address",
                    ));
                }
            }
            (Backend::Simlock(_), Checked::Simlock(_), _) => {}
            _ => return Err(invalid("A provider's kind can't change; add another one")),
        }
        // Held until the new token is in use: a session that starts with the
        // old one meanwhile, or that the old one turns out to work for, could
        // not be stopped after a restart.
        let _frozen = match (&provider.backend, &token) {
            (Backend::Eas(eas), Some(token)) => {
                let frozen = Frozen::new(eas, token).ok_or_else(|| {
                    proto(
                        ProtoErrorCode::Conflict,
                        "Expo has not confirmed that this provider's sessions ended, and rein stops them with the saved token",
                        "Stop its devices, then change the token. If Expo refuses the saved one, try again in a minute",
                    )
                })?;
                Some(frozen)
            }
            _ => None,
        };
        let mut replaced = None;
        if let Some(token) = &token {
            replaced = self.tokens.load(id).ok().flatten();
            self.save_token(id, token)?;
        }
        for config in &mut configs {
            if config.id == next.id {
                *config = next.clone();
            }
        }
        if let Err(error) = self.save_file(configs) {
            // The old one goes on being used, also after a restart.
            if let Some(old) = replaced {
                let _ = self.save_token(id, &old);
            }
            return Err(error);
        }
        match (&provider.backend, change) {
            (Backend::Eas(eas), Checked::Eas(setup)) => eas.update(setup, token),
            (Backend::Simlock(pool), Checked::Simlock(setup)) => pool.update(setup, token),
            _ => {}
        }
        *provider.config.write().unwrap_or_else(|p| p.into_inner()) = next;
        Ok(())
    }

    /// Removes a provider: its devices are given back and its token deleted.
    ///
    /// An Expo session is billed until Expo says it ended, and only the
    /// provider, its token and its record can stop it after a restart. So
    /// while there is one this has it stopped and refuses, and the provider
    /// stays until it is removed again.
    pub fn remove(&self, id: &str) -> Result<(), ProtoError> {
        let _write = self.write.lock().unwrap_or_else(|p| p.into_inner());
        let provider = self.get(id).ok_or_else(|| no_provider(id))?;
        // Whoever still holds the provider can't start anything on it from
        // here on.
        match &provider.backend {
            Backend::Eas(eas) => {
                if !eas.freeze() {
                    eas.stop_all();
                    return Err(proto(
                        ProtoErrorCode::Conflict,
                        "Its sessions are being stopped, and Expo has not confirmed yet that they ended",
                        "Remove it again in a moment. If its token no longer works, save one that does first",
                    ));
                }
            }
            Backend::Simlock(pool) => pool.freeze(),
        }
        let mut configs: Vec<_> = self.all().iter().map(|one| one.config()).collect();
        configs.retain(|config| config.id != id);
        if let Err(error) = self.save_file(configs) {
            match &provider.backend {
                Backend::Eas(eas) => eas.thaw(),
                Backend::Simlock(pool) => pool.thaw(),
            }
            return Err(error);
        }
        self.all
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|one| !Arc::ptr_eq(one, &provider));
        self.tokens.remove(id);
        // A pool's tasks keep the token in memory until the last device is
        // back, and a lease ends by itself. Expo has nothing left.
        provider.stop_all();
        Ok(())
    }

    /// Gives every device back: Devices went off.
    pub fn stop_all(&self) {
        for provider in self.all() {
            provider.stop_all();
        }
    }
}

fn no_provider(id: &str) -> ProtoError {
    proto(
        ProtoErrorCode::NotFound,
        format!("No device provider \"{id}\""),
        "Add it in Settings → Labs → Cloud devices and pools",
    )
}
