//! Harness CLI version reporting and updates (ADR-043).
//!
//! The daemon owns every fact the Settings → Harnesses screen shows: which
//! harness CLIs are installed here, what version they run, what the npm registry
//! publishes, and how this host's copy would be updated. The view is a pure
//! renderer; the npm registry is read behind an injectable [`RegistryClient`] and
//! update commands run behind an injectable [`UpdateRunner`] (no shell, argv
//! arrays), so tests never touch the network or a real global CLI.
//!
//! Registry answers are cached. An offline registry is reported as "unknown"
//! for every harness — never as an error — and remembered for a short while so a
//! sleeping laptop does not retry on every screen open.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rein_harness::versions::{
    CACHE_TTL, REGISTRY_TIMEOUT, RegistryClient, UNKNOWN_TTL, UpdateCommand, UpdateLine,
    UpdateRunner, brew_info_command, detect_update_method, failure_reason, is_newer,
    parse_brew_info, parse_version, reason_text, registry_package, update_command,
    with_homebrew_stall_limit, with_pnpm_version,
};
use rein_harness::{Detection, HarnessInstall};
use rein_protocol::{
    HarnessInstallOffer, HarnessKind, HarnessUpdateEvent, HarnessUpdateMethod,
    HarnessUpdateOutcome, HarnessUpdateReason, HarnessVersionInfo, ProtoError, ProtoErrorCode,
};
use tokio::sync::{Mutex, broadcast};
use tokio::time::Instant;

use crate::harnesses::{HarnessCatalog, check_policy};
use crate::hosts::HostInventory;
use crate::threads::ThreadManager;

/// How long one package-manager install runs before its log says it is still
/// running (ADR-138, ADR-227). rein does not stop it then: by this point npm
/// or Homebrew may have moved the working CLI aside, and killing it partway
/// can leave the tool missing (t3code #42171). A dead download ends through
/// the package manager's own stall limits instead
/// ([`rein_harness::versions::update_command`]).
pub const INSTALL_NOTICE_AFTER: Duration = Duration::from_secs(15 * 60);

/// The longest one install may run before its whole process tree is killed
/// and the machine's install slot goes to the next one. Only a leak guard for
/// an installer that hangs without any network wait; a slow but working
/// install finishes long before it.
pub const INSTALL_CEILING: Duration = Duration::from_secs(2 * 60 * 60);

/// How long a session waits for an update of its CLI to finish before its
/// turn fails, retryable (ADR-227). A real install takes seconds to a few
/// minutes. Each turn gets its own wait: a turn promoted while the startup
/// waits starts its own clock.
pub const UPDATE_WAIT_LIMIT: Duration = Duration::from_secs(15 * 60);

/// The harnesses whose CLI an update is replacing right now, and the session
/// launches in flight for each (ADR-227, t3code #55391).
///
/// Closed right before the package manager runs and opened once it has
/// exited, so a session that would launch the CLI mid-install waits instead
/// of starting a missing or half-written binary. One daemon serves a
/// machine, so an in-process gate is enough.
///
/// A session start takes a [`LaunchPermit`] and holds it until its harness
/// process has launched (or failed to). Taking a permit and closing the gate
/// are decided under one lock, and an update refuses while a permit is out.
/// So a startup whose turn a Stop settled, but whose launch is still in
/// flight, still holds the update off; and either the update sees the launch
/// and is refused, or the launch sees the gate and waits.
#[derive(Clone)]
pub struct UpdateGate {
    state: Arc<tokio::sync::watch::Sender<GateState>>,
}

/// What [`UpdateGate`] guards, behind its one lock.
#[derive(Default)]
struct GateState {
    /// The harnesses being replaced.
    updating: HashSet<HarnessKind>,
    /// Session launches in flight, by harness.
    launching: HashMap<HarnessKind, usize>,
}

impl Default for UpdateGate {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateGate {
    /// A gate with nothing updating.
    pub fn new() -> Self {
        Self {
            state: Arc::new(tokio::sync::watch::channel(GateState::default()).0),
        }
    }

    /// Whether `kind`'s CLI is being replaced right now.
    pub fn updating(&self, kind: HarnessKind) -> bool {
        self.state.borrow().updating.contains(&kind)
    }

    /// Whether a session launch of `kind` is in flight.
    pub fn launching(&self, kind: HarnessKind) -> bool {
        self.state
            .borrow()
            .launching
            .get(&kind)
            .is_some_and(|count| *count > 0)
    }

    /// A permit to launch `kind`, unless its CLI is being replaced. Held
    /// until the launch has finished, it keeps an update from starting.
    pub fn try_launch(&self, kind: HarnessKind) -> Option<LaunchPermit> {
        let mut granted = false;
        self.state.send_if_modified(|state| {
            if state.updating.contains(&kind) {
                return false;
            }
            *state.launching.entry(kind).or_default() += 1;
            granted = true;
            // Nobody waits on a launch count.
            false
        });
        granted.then(|| LaunchPermit {
            gate: self.clone(),
            kind,
        })
    }

    /// Waits until `kind` is not updating, at most `limit`. `true` once it
    /// is not.
    pub async fn wait_until_done(&self, kind: HarnessKind, limit: Duration) -> bool {
        let mut updates = self.state.subscribe();
        matches!(
            tokio::time::timeout(
                limit,
                updates.wait_for(|state| !state.updating.contains(&kind))
            )
            .await,
            Ok(Ok(_))
        )
    }

    /// Marks `kind` updating until the returned guard drops.
    pub(crate) fn close(&self, kind: HarnessKind) -> UpdateGateGuard {
        self.state.send_modify(|state| {
            state.updating.insert(kind);
        });
        UpdateGateGuard {
            gate: self.clone(),
            kind,
        }
    }
}

/// One session launch of `kind` in flight; an update of `kind` is refused
/// while it lives.
pub struct LaunchPermit {
    gate: UpdateGate,
    kind: HarnessKind,
}

impl Drop for LaunchPermit {
    fn drop(&mut self) {
        let kind = self.kind;
        self.gate.state.send_if_modified(|state| {
            if let Some(count) = state.launching.get_mut(&kind) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.launching.remove(&kind);
                }
            }
            false
        });
    }
}

/// `kind` stays updating while this lives.
pub(crate) struct UpdateGateGuard {
    gate: UpdateGate,
    kind: HarnessKind,
}

impl Drop for UpdateGateGuard {
    fn drop(&mut self) {
        // A session start remembers the install it found (ADR-125). The
        // update may have replaced it, so that memory is cleared before the
        // gate wakes the sessions that waited: the first of them must read
        // the new CLI's version, not the old one's.
        rein_harness::versions::forget_start_detections();
        let kind = self.kind;
        self.gate.state.send_modify(|state| {
            state.updating.remove(&kind);
        });
    }
}

/// How long `pnpm --version` may take before a pnpm update goes ahead
/// without the flags a newer pnpm needs.
const PNPM_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long `brew info` may take before a Homebrew row offers npm's version.
const BREW_INFO_TIMEOUT: Duration = Duration::from_secs(10);

/// The output lines one update keeps to explain a failure.
const FAILURE_LINES: usize = 400;

/// Asks whether a harness currently has a turn in flight.
///
/// Kept as a trait so the service can be exercised without a full thread
/// manager; production adapts [`ThreadManager`] directly.
#[async_trait]
pub trait TurnBusy: Send + Sync {
    /// Whether any thread on `kind` has an active turn.
    async fn harness_busy(&self, kind: HarnessKind) -> bool;
}

#[async_trait]
impl TurnBusy for ThreadManager {
    async fn harness_busy(&self, kind: HarnessKind) -> bool {
        ThreadManager::harness_busy(self, kind).await
    }
}

/// One machine's package-manager and installer work (ADR-161).
///
/// Harness updates ([`HarnessVersionService`]) and vendor installs
/// ([`crate::harness_setup::HarnessSetupService`]) share it: one runs at a
/// time, in the order they were admitted (two global npm operations at once
/// can corrupt the prefix, and an installer may run npm), and each counts as
/// work a restart of rein would cut off. A restart that goes ahead closes
/// admission in the same step it counts, so nothing new starts after the
/// count and before the daemon stops.
pub struct MachineInstalls {
    /// One at a time; Tokio's mutex is fair, so waiting work runs in order.
    slot: Arc<Mutex<()>>,
    state: std::sync::Mutex<Admission>,
}

#[derive(Default)]
struct Admission {
    /// Admitted and not finished: running, or waiting for the slot.
    in_flight: usize,
    /// Restarts of rein under way: a host update's commit, or a client's
    /// hold ([`MachineInstalls::hold_for_restart`]). Closed while any is.
    closed: usize,
    /// The clients' holds by id, each with its own number so an expiry
    /// never ends a hold taken again since.
    holds: HashMap<String, u64>,
    /// The number the next hold gets.
    next_hold: u64,
}

/// How long a client's hold keeps admission closed when it is never
/// released (the page went away before the restart).
pub const RESTART_HOLD_TTL: Duration = Duration::from_secs(60);

/// One admitted install or update; dropping it ends its count.
pub struct InstallTicket {
    installs: Arc<MachineInstalls>,
}

impl MachineInstalls {
    /// An open machine with nothing running.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: Arc::new(Mutex::new(())),
            state: std::sync::Mutex::new(Admission::default()),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Admission> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Admits one install or update, unless rein is restarting.
    pub fn admit(self: &Arc<Self>) -> Result<InstallTicket, ProtoError> {
        let mut state = self.state();
        if state.closed > 0 {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                "rein on this machine is restarting to update.",
                "Try again once it is back.",
            ));
        }
        state.in_flight += 1;
        Ok(InstallTicket {
            installs: Arc::clone(self),
        })
    }

    /// Installs and updates running or waiting.
    pub fn in_flight(&self) -> usize {
        self.state().in_flight
    }

    /// Closes admission for a restart, in the same step as the count: `Err`
    /// with the count when work is running or waiting and the person has not
    /// agreed to stop it (`force`).
    pub fn close_for_restart(&self, force: bool) -> Result<(), usize> {
        let mut state = self.state();
        if state.in_flight > 0 && !force {
            return Err(state.in_flight);
        }
        state.closed += 1;
        Ok(())
    }

    /// Opens admission again after a restart that did not happen (one
    /// [`Self::close_for_restart`]; another restart under way keeps it
    /// closed).
    pub fn reopen(&self) {
        let mut state = self.state();
        state.closed = state.closed.saturating_sub(1);
    }

    /// A client's [`Self::close_for_restart`] (the desktop app restarting
    /// into its update stops this daemon): never forced, ended by
    /// [`Self::release_hold`] or after `ttl`. Taking the same id again
    /// renews it.
    pub fn hold_for_restart(self: &Arc<Self>, id: String, ttl: Duration) -> Result<(), usize> {
        let number = {
            let mut state = self.state();
            if state.in_flight > 0 {
                return Err(state.in_flight);
            }
            state.next_hold += 1;
            let number = state.next_hold;
            if state.holds.insert(id.clone(), number).is_none() {
                state.closed += 1;
            }
            number
        };
        let installs = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            installs.end_hold(&id, Some(number));
        });
        Ok(())
    }

    /// Ends a client's hold; one that ended already changes nothing.
    pub fn release_hold(&self, id: &str) {
        self.end_hold(id, None);
    }

    fn end_hold(&self, id: &str, only: Option<u64>) {
        let mut state = self.state();
        if state
            .holds
            .get(id)
            .is_some_and(|number| only.is_none_or(|only| only == *number))
        {
            state.holds.remove(id);
            state.closed = state.closed.saturating_sub(1);
        }
    }
}

impl InstallTicket {
    /// The machine's slot at once, when it is free.
    pub fn try_slot(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.installs.slot).try_lock_owned().ok()
    }

    /// Waits for the machine's slot.
    pub async fn slot(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.installs.slot).lock_owned().await
    }
}

impl Drop for InstallTicket {
    fn drop(&mut self) {
        let mut state = self.installs.state();
        state.in_flight = state.in_flight.saturating_sub(1);
    }
}

struct CachedListing {
    harnesses: Vec<HarnessVersionInfo>,
    /// The harnesses whose `--version` did not answer in time.
    timed_out: Vec<HarnessKind>,
    valid_until: Instant,
}

/// One listing: every harness's row, and the harnesses on disk whose
/// `--version` did not answer in time (slow, not gone).
#[derive(Clone)]
struct Listing {
    harnesses: Vec<HarnessVersionInfo>,
    timed_out: Vec<HarnessKind>,
}

/// Version reporting and update execution for the four harness CLIs.
pub struct HarnessVersionService {
    catalog: Arc<dyn HarnessCatalog>,
    registry: Arc<dyn RegistryClient>,
    runner: Arc<dyn UpdateRunner>,
    busy: Arc<dyn TurnBusy>,
    cache: Mutex<Option<CachedListing>>,
    /// The last install each harness's detection found: a CLI too slow to
    /// answer `--version` keeps it rather than being listed as missing.
    last_installs: std::sync::Mutex<HashMap<HarnessKind, HarnessInstall>>,
    /// Bumped whenever the cache is cleared so a refresh that started before
    /// the invalidation cannot write its pre-invalidation snapshot back.
    generation: AtomicU64,
    refresh: Mutex<()>,
    updates: broadcast::Sender<HarnessUpdateEvent>,
    /// Harnesses with an update running or waiting for the machine's slot.
    running: Mutex<HashSet<HarnessKind>>,
    /// One package-manager install at a time on this machine, whichever
    /// device asked (ADR-138), shared with vendor installs (ADR-161).
    installs: Arc<MachineInstalls>,
    /// When a running install's log says it is still running
    /// ([`INSTALL_NOTICE_AFTER`]).
    install_notice: Duration,
    /// How long one install may run at most ([`INSTALL_CEILING`]).
    install_ceiling: Duration,
    /// The harnesses being replaced right now, which new sessions wait for.
    gate: UpdateGate,
    /// rein's data folder, where Homebrew's download limits are written
    /// ([`rein_harness::versions::homebrew_curlrc`]); `None` runs Homebrew without them.
    data_dir: Option<std::path::PathBuf>,
    /// The vendor installer `InstallHarness` runs for a missing harness,
    /// offered on its row (ADR-161).
    installers: Installers,
}

/// The installer command for one harness on this platform, if rein knows one.
pub type Installers = Arc<dyn Fn(HarnessKind) -> Option<String> + Send + Sync>;

/// The installers `InstallHarness` runs here ([`rein_harness::setup`]).
fn platform_installers() -> Installers {
    Arc::new(|kind| {
        rein_harness::setup::install_command(kind, rein_harness::setup::Platform::current())
            .map(|command| command.display)
    })
}

impl HarnessVersionService {
    /// Builds the service over a catalog, registry and process runner.
    pub fn new(
        catalog: Arc<dyn HarnessCatalog>,
        registry: Arc<dyn RegistryClient>,
        runner: Arc<dyn UpdateRunner>,
        busy: Arc<dyn TurnBusy>,
    ) -> Self {
        let (updates, _) = broadcast::channel(256);
        Self {
            catalog,
            registry,
            runner,
            busy,
            cache: Mutex::new(None),
            last_installs: std::sync::Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            refresh: Mutex::new(()),
            updates,
            running: Mutex::new(HashSet::new()),
            installs: MachineInstalls::new(),
            install_notice: INSTALL_NOTICE_AFTER,
            install_ceiling: INSTALL_CEILING,
            gate: UpdateGate::new(),
            data_dir: None,
            installers: platform_installers(),
        }
    }

    /// The same service writing its files (Homebrew's download limits) into
    /// rein's data folder `dir`.
    pub fn with_data_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.data_dir = Some(dir);
        self
    }

    /// Gives a Homebrew upgrade's curl a stall limit (ADR-227), so a dead
    /// download fails on its own instead of holding the install.
    fn with_stall_limit(&self, command: UpdateCommand) -> UpdateCommand {
        let Some(dir) = &self.data_dir else {
            return command;
        };
        // The person's own HOMEBREW_CURLRC is checked before anything is
        // written, so their file is never touched.
        let inherited = std::env::var_os("HOMEBREW_CURLRC");
        match with_homebrew_stall_limit(command.clone(), dir, inherited.as_deref()) {
            Ok(command) => command,
            Err(error) => {
                tracing::warn!(%error, "could not write Homebrew's download limits; updating without them");
                command
            }
        }
    }

    /// The gate sessions check before they launch a harness CLI (ADR-227).
    pub fn update_gate(&self) -> UpdateGate {
        self.gate.clone()
    }

    /// The same service with other installers, for tests.
    #[cfg(test)]
    fn with_installers(mut self, installers: Installers) -> Self {
        self.installers = installers;
        self
    }

    /// This machine's install admission, shared with vendor installs
    /// (ADR-161).
    pub fn machine_installs(&self) -> Arc<MachineInstalls> {
        Arc::clone(&self.installs)
    }

    /// The same service with shorter install limits, for tests.
    #[cfg(test)]
    fn with_install_limits(mut self, notice: Duration, ceiling: Duration) -> Self {
        self.install_notice = notice;
        self.install_ceiling = ceiling;
        self
    }

    /// Subscribes to update output and completion events.
    pub fn subscribe(&self) -> broadcast::Receiver<HarnessUpdateEvent> {
        self.updates.subscribe()
    }

    /// Reports every harness, using the cache while it is fresh.
    ///
    /// A cache miss refreshes at most once at a time and never holds the cache
    /// lock across a network await, so a black-holed registry costs one bounded
    /// wait ([`REGISTRY_TIMEOUT`]) instead of stalling every other request on
    /// the connection. Offline rows are `latest: None`, never an error.
    pub async fn list(&self) -> Vec<HarnessVersionInfo> {
        self.listing().await.harnesses
    }

    /// Like [`Self::list`], and records what it detected in the host list:
    /// a harness found installed is listed, one found missing is not, and
    /// one whose `--version` did not answer in time keeps its place by the
    /// same rule as the host's own detection
    /// ([`HostInventory::set_detected`]).
    pub async fn list_into(&self, hosts: &HostInventory) -> Vec<HarnessVersionInfo> {
        let listing = self.listing().await;
        hosts.set_detected(
            listing
                .harnesses
                .iter()
                .filter(|row| row.installed.is_some())
                .map(|row| row.harness),
            &listing.timed_out,
        );
        listing.harnesses
    }

    async fn listing(&self) -> Listing {
        if let Some(cached) = self.cached().await {
            return cached;
        }

        // A single in-flight refresh serves concurrent callers; anyone who
        // waited finds the fresh cache instead of probing again.
        let _refreshing = self.refresh.lock().await;
        if let Some(cached) = self.cached().await {
            return cached;
        }

        let generation = self.generation.load(Ordering::SeqCst);
        let listing = self.refresh().await;
        let known = listing.harnesses.iter().any(|row| row.latest.is_some());
        // A slow CLI is asked again soon rather than in three hours.
        let ttl = if known && listing.timed_out.is_empty() {
            CACHE_TTL
        } else {
            UNKNOWN_TTL
        };
        {
            let mut cache = self.cache.lock().await;
            // An update that finished while this refresh was probing cleared
            // the cache on purpose; storing the pre-update snapshot here would
            // show the old version (and a phantom update) until the TTL ends.
            if self.generation.load(Ordering::SeqCst) == generation {
                *cache = Some(CachedListing {
                    harnesses: listing.harnesses.clone(),
                    timed_out: listing.timed_out.clone(),
                    valid_until: Instant::now() + ttl,
                });
            }
        }
        listing
    }

    /// Detects every CLI again, past the cache, and updates the host list:
    /// a harness was just installed (ADR-116).
    pub async fn reread_into(&self, hosts: &HostInventory) {
        self.invalidate().await;
        let _ = self.list_into(hosts).await;
    }

    /// Clears the cached listing for the next caller.
    async fn invalidate(&self) {
        // A session start must see the updated CLI too (ADR-125).
        rein_harness::versions::forget_start_detections();
        let mut cache = self.cache.lock().await;
        *cache = None;
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    async fn cached(&self) -> Option<Listing> {
        let cache = self.cache.lock().await;
        cache
            .as_ref()
            .filter(|cached| Instant::now() < cached.valid_until)
            .map(|cached| Listing {
                harnesses: cached.harnesses.clone(),
                timed_out: cached.timed_out.clone(),
            })
    }

    async fn refresh(&self) -> Listing {
        // Detect the local installations first: this part is filesystem-only and
        // must still produce a full listing when the registry is unreachable.
        let mut entries = Vec::with_capacity(4);
        let mut timed_out = Vec::new();
        for kind in crate::harnesses::all_harness_kinds() {
            // Denied programs have no setup row and must not trigger
            // local detection or a lookup at the package registry.
            if self.catalog.policy_denial(kind).is_some() {
                continue;
            }
            let install = {
                let mut last = self
                    .last_installs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match self.catalog.detect_install(kind) {
                    Detection::Installed(install) => {
                        last.insert(kind, install.clone());
                        Some(install)
                    }
                    Detection::Missing => {
                        last.remove(&kind);
                        None
                    }
                    // Slow, not gone: the last install found stands.
                    Detection::TimedOut => {
                        timed_out.push(kind);
                        last.get(&kind).cloned()
                    }
                }
            };
            // A pinned program is the administrator's to update: rein neither
            // offers a newer version nor asks a registry about one.
            let managed = self.managed(kind);
            let method = match &install {
                Some(install) if !managed => {
                    detect_update_method(kind, &install.path, Some(&install.version))
                }
                _ => HarnessUpdateMethod::Unavailable,
            };
            let package = if managed {
                None
            } else {
                registry_package(
                    kind,
                    install.as_ref().map(|install| install.version.as_str()),
                )
            };
            entries.push((kind, install, method, package));
        }

        // Probe every npm-distributed harness concurrently, each behind its own
        // deadline. One stalled lookup must not discard the answers that did
        // arrive: an unreachable package is one unknown row.
        let packages: Vec<&'static str> = entries
            .iter()
            .filter_map(|(_, _, _, package)| *package)
            .collect();
        let latest = futures::future::join_all(packages.into_iter().map(|package| async move {
            match tokio::time::timeout(REGISTRY_TIMEOUT, self.registry.latest(package)).await {
                Ok(latest) => latest,
                Err(_) => {
                    tracing::debug!(
                        package,
                        "harness registry lookup timed out; reporting an unknown version"
                    );
                    None
                }
            }
        }))
        .await;

        // A Homebrew row offers what Homebrew would install, which can trail
        // npm by days (ADR-161); npm's version stands when brew says nothing.
        let brewed =
            futures::future::join_all(entries.iter().map(|(_, install, method, _)| async move {
                match install {
                    Some(install) => self.brew_latest(method, &install.path).await,
                    None => None,
                }
            }))
            .await;

        let mut latest = latest.into_iter();
        let harnesses = entries
            .into_iter()
            .zip(brewed)
            .map(|((kind, install, method, package), brewed)| {
                let latest = if package.is_some() {
                    latest.next().flatten()
                } else {
                    None
                };
                let latest = brewed.or(latest);
                let update_available = match (&install, &latest) {
                    (Some(install), Some(latest)) => is_newer(latest, &install.version),
                    _ => false,
                };
                let version_timed_out = install.is_none() && timed_out.contains(&kind);
                // A missing harness says whether Install can run here: only
                // one this daemon runs has an installer it would use.
                let offer = (install.is_none() && !version_timed_out).then(|| {
                    match self
                        .catalog
                        .get(kind)
                        .filter(|harness| harness.managed_program().is_none())
                        .and_then(|_| (self.installers)(kind))
                    {
                        Some(command) => HarnessInstallOffer::Available { command },
                        None => HarnessInstallOffer::Unknown,
                    }
                });
                HarnessVersionInfo {
                    harness: kind,
                    installed: install.as_ref().map(|install| install.version.clone()),
                    latest,
                    update_available,
                    method,
                    version_timed_out,
                    path: install.map(|install| install.path.display().to_string()),
                    install: offer,
                }
            })
            .collect();
        Listing {
            harnesses,
            timed_out,
        }
    }

    /// Starts one harness update, refusing when it is unsafe.
    ///
    /// Output and the result arrive on [`Self::subscribe`]; the request itself
    /// answers as soon as the update is accepted. Updates run one at a time on
    /// this machine (ADR-138): one asked for while another runs waits for it,
    /// in order, and a harness that is already updating or waiting is not
    /// asked twice: the request joins it, and its caller follows that
    /// update's events.
    ///
    /// Every check runs before the harness is marked running, and the
    /// install is spawned in the same step: a request only ever joins an
    /// install that was admitted, and every admitted install ends with a
    /// `finished` (its own result, a refusal once its turn came, or the
    /// timeout), so no caller waits on one that never comes.
    pub async fn start_update(self: &Arc<Self>, kind: HarnessKind) -> Result<(), ProtoError> {
        check_policy(self.catalog.as_ref(), kind)?;
        if self.managed(kind) {
            return Err(ProtoError::new(
                ProtoErrorCode::Forbidden,
                format!(
                    "An administrator chose the {} this computer runs, so rein can't update it.",
                    display_name(kind)
                ),
                "Ask them to update it.",
            ));
        }
        let install = self
            .catalog
            .detect(kind)
            .ok_or_else(|| not_installed(kind))?;
        let method = detect_update_method(kind, &install.path, Some(&install.version));

        // Already running or waiting: its `finished` answers this request
        // too. Checked before the turn, so a request that joins is not
        // refused for a turn the running install already waited out.
        if self.running.lock().await.contains(&kind) {
            return Ok(());
        }
        // No lock is held across the busy check, so an active turn is not
        // queued behind it.
        self.check_turn(kind).await?;
        if update_command(&method, &install.path, None).is_none() {
            return Err(manual_or_unknown(kind, &method));
        }

        let ticket = self.installs.admit()?;
        {
            let mut running = self.running.lock().await;
            if !running.insert(kind) {
                // Admitted by another request meanwhile: join it.
                return Ok(());
            }
        }
        self.spawn_update(kind, ticket);
        Ok(())
    }

    /// Whether an administrator pinned the program `kind` runs.
    fn managed(&self, kind: HarnessKind) -> bool {
        self.catalog
            .get(kind)
            .is_some_and(|harness| harness.managed_program().is_some())
    }

    /// Refuses while a turn runs on `kind`: its CLI is in use.
    async fn check_turn(&self, kind: HarnessKind) -> Result<(), ProtoError> {
        if self.busy.harness_busy(kind).await {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                format!("{} is working on a turn.", display_name(kind)),
                "Finish or stop the turn, then try again.",
            ));
        }
        Ok(())
    }

    /// The pnpm on this machine's version, read through the runner so tests
    /// never start a real one. `None` when it does not answer in time.
    async fn pnpm_version(&self, command: &UpdateCommand) -> Option<String> {
        let probe = UpdateCommand {
            args: vec!["--version".to_string()],
            ..command.clone()
        };
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        let on_line = |line: UpdateLine| {
            if line.stream == rein_protocol::HarnessOutputStream::Stdout {
                lines
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(line.text);
            }
        };
        let code = tokio::time::timeout(PNPM_PROBE_TIMEOUT, self.runner.run(&probe, &on_line))
            .await
            .ok()?
            .ok()?;
        if code != 0 {
            return None;
        }
        let lines = lines
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        parse_version(&lines.join("\n"))
    }

    fn spawn_update(self: &Arc<Self>, kind: HarnessKind, ticket: InstallTicket) {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let slot = match ticket.try_slot() {
                Some(slot) => slot,
                None => {
                    let _ = service.updates.send(HarnessUpdateEvent::Output {
                        harness: kind,
                        stream: rein_protocol::HarnessOutputStream::Stdout,
                        line: format!(
                            "Waiting for another install or update on this machine to finish before {} starts.",
                            display_name(kind)
                        ),
                    });
                    ticket.slot().await
                }
            };
            // A panic inside the update still ends it: the harness leaves
            // `running` and its callers get a `finished`, instead of every
            // later request joining an update that is gone. The gate guard
            // inside has already opened on the unwind.
            let end = match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                service.run_update(kind),
            ))
            .await
            {
                Ok(end) => end,
                Err(_) => {
                    tracing::error!(harness = display_name(kind), "the harness update panicked");
                    UpdateEnd {
                        outcome: HarnessUpdateOutcome::Failed,
                        reason: None,
                        message: format!(
                            "The {} update stopped on an internal error in rein. Check again, then try once more.",
                            display_name(kind)
                        ),
                        from_version: None,
                        to_version: None,
                    }
                }
            };
            service.invalidate().await;
            service.running.lock().await.remove(&kind);
            let _ = service.updates.send(HarnessUpdateEvent::Finished {
                harness: kind,
                ok: matches!(
                    end.outcome,
                    HarnessUpdateOutcome::Updated | HarnessUpdateOutcome::AlreadyCurrent
                ),
                message: end.message,
                from_version: end.from_version,
                to_version: end.to_version,
                outcome: Some(end.outcome),
                reason: end.reason,
            });
            drop(slot);
            drop(ticket);
        });
    }

    /// The newest version of the package the CLI at `install` comes from,
    /// read now (ADR-161): an exact pin must never name a version older
    /// than what another tool installed meanwhile, nor one of another
    /// package line.
    async fn fresh_latest(
        &self,
        kind: HarnessKind,
        install: &HarnessInstall,
        method: &HarnessUpdateMethod,
    ) -> Option<String> {
        let package = match method {
            HarnessUpdateMethod::Npm { package, .. }
            | HarnessUpdateMethod::Bun { package, .. }
            | HarnessUpdateMethod::Pnpm { package, .. }
            | HarnessUpdateMethod::Yarn { package, .. } => package.clone(),
            _ => registry_package(kind, Some(&install.version))?.to_string(),
        };
        tokio::time::timeout(REGISTRY_TIMEOUT, self.registry.latest(&package))
            .await
            .ok()
            .flatten()
    }

    /// The version Homebrew would install for a Homebrew row, read from its
    /// local tap: what Update can actually deliver there (ADR-161).
    async fn brew_latest(&self, method: &HarnessUpdateMethod, install: &Path) -> Option<String> {
        let HarnessUpdateMethod::Homebrew { cask, .. } = method else {
            return None;
        };
        let command = brew_info_command(method, install)?;
        let stdout = std::sync::Mutex::new(Vec::<String>::new());
        let on_line = |line: UpdateLine| {
            if line.stream == rein_protocol::HarnessOutputStream::Stdout {
                stdout
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(line.text);
            }
        };
        let code = tokio::time::timeout(BREW_INFO_TIMEOUT, self.runner.run(&command, &on_line))
            .await
            .ok()?
            .ok()?;
        if code != 0 {
            return None;
        }
        let stdout = stdout
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        parse_brew_info(&stdout.join("\n"), *cask)
    }

    /// One update, once it holds the machine's slot. Everything is read
    /// again here: the turn, the install (another tool may have updated it,
    /// or it may be gone), how it updates, and the version to aim for.
    async fn run_update(&self, kind: HarnessKind) -> UpdateEnd {
        let name = display_name(kind);
        let fail = |from: Option<String>, reason: Option<HarnessUpdateReason>, message: String| {
            UpdateEnd {
                outcome: HarnessUpdateOutcome::Failed,
                reason,
                message,
                to_version: from.clone(),
                from_version: from,
            }
        };
        if let Err(error) = self.check_turn(kind).await {
            return fail(
                None,
                Some(HarnessUpdateReason::TurnRunning),
                match error.hint {
                    Some(hint) => format!("{} {hint}", error.message),
                    None => error.message,
                },
            );
        }
        let Some(install) = self.catalog.detect(kind) else {
            return UpdateEnd {
                outcome: HarnessUpdateOutcome::NotFound,
                reason: None,
                message: format!("{name} is no longer installed here."),
                from_version: None,
                to_version: None,
            };
        };
        let from = install.version.clone();
        let method = detect_update_method(kind, &install.path, Some(&from));
        let Some(command) = update_command(&method, &install.path, None) else {
            let error = manual_or_unknown(kind, &method);
            return fail(
                Some(from),
                Some(HarnessUpdateReason::NotRunnable),
                error.message,
            );
        };
        let latest = self.fresh_latest(kind, &install, &method).await;
        let newer = latest.clone().filter(|latest| is_newer(latest, &from));
        let homebrew = matches!(method, HarnessUpdateMethod::Homebrew { .. });
        // Nothing newer to install. Homebrew is still asked: its upgrade
        // reads its own, possibly newer, tap.
        if latest.is_some() && newer.is_none() && !homebrew {
            return UpdateEnd {
                outcome: HarnessUpdateOutcome::AlreadyCurrent,
                reason: None,
                message: format!("{name} is already up to date at {from}."),
                from_version: Some(from.clone()),
                to_version: Some(from),
            };
        }
        let pnpm = matches!(method, HarnessUpdateMethod::Pnpm { .. });
        // pnpm resolves `latest` through its own mirror, cache and release
        // age, which can name an older release than the one installed: it
        // runs only towards a newer version rein read itself.
        if pnpm && newer.is_none() {
            let reason = HarnessUpdateReason::LatestUnknown;
            return fail(
                Some(from),
                Some(reason),
                format!(
                    "rein did not run pnpm for {name}. {}",
                    reason_text(name, &method, reason)
                ),
            );
        }
        let command = if pnpm {
            let version = self.pnpm_version(&command).await;
            with_pnpm_version(
                command,
                &method,
                &install.path,
                newer.as_deref(),
                version.as_deref(),
            )
        } else if homebrew {
            self.with_stall_limit(command)
        } else {
            command
        };

        let output = std::sync::Mutex::new(Vec::<String>::new());
        let sender = self.updates.clone();
        let on_line = |line: UpdateLine| {
            {
                let mut kept = output
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if kept.len() == FAILURE_LINES {
                    kept.remove(0);
                }
                kept.push(line.text.clone());
            }
            let _ = sender.send(HarnessUpdateEvent::Output {
                harness: kind,
                stream: line.stream,
                line: line.text,
            });
        };
        // From here until the package manager has exited and the result is
        // read, a session that would start this CLI waits (ADR-227). The gate
        // closes before the turn and launch checks: a turn that started since
        // the check above is either seen here, or its session sees the gate.
        // A launch still in flight counts even when a Stop already settled
        // its turn: its process may not have started yet.
        let gate = self.gate.close(kind);
        let launching = self.gate.launching(kind).then(|| {
            format!("{name} is starting a session. Wait for it to start, then try again.")
        });
        let refused = match launching {
            Some(message) => Some(message),
            None => self
                .check_turn(kind)
                .await
                .err()
                .map(|error| match error.hint {
                    Some(hint) => format!("{} {hint}", error.message),
                    None => error.message,
                }),
        };
        if let Some(message) = refused {
            drop(gate);
            return fail(Some(from), Some(HarnessUpdateReason::TurnRunning), message);
        }
        // The install is not stopped partway (ADR-227): past the notice its
        // log says it is still running, and only the leak-guard ceiling
        // drops the run, which kills its whole tree (`ProcessUpdateRunner`).
        let mut run = self.runner.run(&command, &on_line);
        let result = match tokio::time::timeout(self.install_notice, &mut run).await {
            Ok(result) => Ok(result),
            Err(_) => {
                let _ = self.updates.send(HarnessUpdateEvent::Output {
                    harness: kind,
                    stream: rein_protocol::HarnessOutputStream::Stdout,
                    line: still_running(kind, self.install_notice, self.install_ceiling),
                });
                tokio::time::timeout(
                    self.install_ceiling.saturating_sub(self.install_notice),
                    &mut run,
                )
                .await
            }
        };
        drop(run);
        let lines = output
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Re-detect after the command so the person sees the version that
        // is actually on disk, not the one the registry promised.
        let to = self.catalog.detect(kind).map(|install| install.version);
        let explain = |reason: Option<HarnessUpdateReason>, lead: String| match reason {
            Some(reason) => format!("{lead} {}", reason_text(name, &method, reason)),
            None => lead,
        };
        match result {
            Err(_) => fail(
                Some(from),
                Some(HarnessUpdateReason::TimedOut),
                timed_out(kind, self.install_ceiling),
            ),
            Ok(Err(error)) => fail(
                Some(from),
                None,
                format!("{name} could not be updated: {error}"),
            ),
            Ok(Ok(code)) if code != 0 => {
                let reason = failure_reason(&method, &lines);
                let lead = format!("The {name} update command exited with code {code}.");
                UpdateEnd {
                    // pnpm waiting for a release to age is not a failure of
                    // the machine: it still needs the update.
                    outcome: if reason == Some(HarnessUpdateReason::PnpmReleaseAge) {
                        HarnessUpdateOutcome::StillOutdated
                    } else {
                        HarnessUpdateOutcome::Failed
                    },
                    reason,
                    message: explain(reason, lead),
                    to_version: to,
                    from_version: Some(from),
                }
            }
            Ok(Ok(_)) => match to {
                None => UpdateEnd {
                    outcome: HarnessUpdateOutcome::NotFound,
                    reason: None,
                    message: format!(
                        "The update finished, but rein no longer finds {name}. Check the log, or reinstall it."
                    ),
                    from_version: Some(from),
                    to_version: None,
                },
                // A package manager that went backwards did not update it.
                Some(to) if is_newer(&from, &to) => {
                    let reason = Some(HarnessUpdateReason::Downgraded);
                    UpdateEnd {
                        outcome: HarnessUpdateOutcome::Failed,
                        reason,
                        message: explain(reason, format!("{name} went from {from} back to {to}.")),
                        from_version: Some(from),
                        to_version: Some(to),
                    }
                }
                // Only a newer version is an update: "1.2" read after "1.2.0"
                // is the same release.
                Some(to) if is_newer(&to, &from) => UpdateEnd {
                    outcome: HarnessUpdateOutcome::Updated,
                    reason: None,
                    message: format!("Updated {name} from {from} to {to}."),
                    from_version: Some(from),
                    to_version: Some(to),
                },
                Some(to) => match newer {
                    // It ran and changed nothing while a newer one exists.
                    Some(newer) => {
                        let reason = if homebrew {
                            Some(HarnessUpdateReason::HomebrewBehind)
                        } else {
                            failure_reason(&method, &lines)
                        };
                        UpdateEnd {
                            outcome: HarnessUpdateOutcome::StillOutdated,
                            reason,
                            message: explain(
                                reason,
                                format!("{name} is still at {to}; {newer} did not install."),
                            ),
                            from_version: Some(from),
                            to_version: Some(to),
                        }
                    }
                    // Nothing newer than what is there, by the registry.
                    None if latest.is_some() => UpdateEnd {
                        outcome: HarnessUpdateOutcome::AlreadyCurrent,
                        reason: None,
                        message: format!("{name} is up to date at {to}."),
                        from_version: Some(from),
                        to_version: Some(to),
                    },
                    // Nothing changed, and rein cannot tell whether that is
                    // the newest: not proof that it is up to date.
                    None => {
                        let reason = Some(HarnessUpdateReason::LatestUnknown);
                        UpdateEnd {
                            outcome: HarnessUpdateOutcome::StillOutdated,
                            reason,
                            message: explain(reason, format!("{name} is still at {to}.")),
                            from_version: Some(from),
                            to_version: Some(to),
                        }
                    }
                },
            },
        }
    }
}

/// How one update ended, for its `finished`.
struct UpdateEnd {
    outcome: HarnessUpdateOutcome,
    reason: Option<HarnessUpdateReason>,
    message: String,
    from_version: Option<String>,
    to_version: Option<String>,
}

/// The harness's name in rein's own messages.
pub(crate) fn display_name(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Opencode => "OpenCode",
        HarnessKind::Antigravity => "Antigravity",
        HarnessKind::Acp => "ACP agents",
    }
}

/// The end of the notice a turn shows while it waits for an update of its
/// CLI (ADR-227). Kept in step with `apps/ui/src/lib/threadErrors.ts`, which
/// shows it quietly and in the person's language.
const UPDATE_WAIT_NOTICE_END: &str =
    " is being updated on this computer. This turn starts once the update finishes.";

/// The notice row of a turn waiting for an update of `kind`'s CLI.
pub(crate) fn update_wait_notice(kind: HarnessKind) -> String {
    format!("{}{UPDATE_WAIT_NOTICE_END}", display_name(kind))
}

/// Whether a thread's error row is only [`update_wait_notice`]: not a
/// failure, so nothing records it as one.
pub(crate) fn is_update_wait_notice(message: &str) -> bool {
    message
        .strip_suffix(UPDATE_WAIT_NOTICE_END)
        .is_some_and(|name| !name.is_empty() && !name.contains('\n'))
}

/// The failure (message and hint) of a turn whose wait for an update of
/// `kind`'s CLI ran out ([`UPDATE_WAIT_LIMIT`]). Kept in step with
/// `apps/ui/src/lib/threadErrors.ts`.
pub(crate) fn update_wait_failed(kind: HarnessKind) -> (String, String) {
    (
        format!(
            "The {} update on this computer is still running, so this turn did not start.",
            display_name(kind)
        ),
        "Send the message again once the update finishes.".to_owned(),
    )
}

/// A duration in rein's messages: whole hours as hours, else minutes.
fn span(duration: Duration) -> String {
    let minutes = duration.as_secs().div_ceil(60).max(1);
    match (minutes / 60, minutes % 60) {
        (1, 0) => "1 hour".to_owned(),
        (hours, 0) => format!("{hours} hours"),
        _ if minutes == 1 => "1 minute".to_owned(),
        _ => format!("{minutes} minutes"),
    }
}

/// The log line of an install still running at the notice (ADR-227):
/// rein leaves it running, and stops it only at the `ceiling`.
fn still_running(kind: HarnessKind, after: Duration, ceiling: Duration) -> String {
    format!(
        "The {} update is still running after {}. rein leaves it running, so the tool is not left half-installed, and stops it only after {}.",
        display_name(kind),
        span(after),
        span(ceiling)
    )
}

/// The `finished` message of an install stopped at the time limit.
fn timed_out(kind: HarnessKind, limit: Duration) -> String {
    format!(
        "The {} update did not finish within {}, so rein stopped it. Check again, then try once more.",
        display_name(kind),
        span(limit)
    )
}

fn not_installed(kind: HarnessKind) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::NotFound,
        format!("{} is not installed on this host.", display_name(kind)),
        "Install it, then check again.",
    )
}

fn manual_or_unknown(kind: HarnessKind, method: &HarnessUpdateMethod) -> ProtoError {
    match method {
        HarnessUpdateMethod::Manual { command, reason } => ProtoError::new(
            ProtoErrorCode::Unsupported,
            match reason {
                Some(rein_protocol::HarnessManualReason::HomebrewAsRoot) => format!(
                    "Homebrew installed {} here, and Homebrew does not run as root, which rein does on this machine.",
                    display_name(kind)
                ),
                Some(rein_protocol::HarnessManualReason::NoPackageManager) => format!(
                    "rein does not know what installed {} here, and this machine has no npm to reinstall it with.",
                    display_name(kind)
                ),
                None => format!(
                    "rein cannot update {} automatically on this host.",
                    display_name(kind)
                ),
            },
            format!("Run `{command}` there yourself."),
        ),
        _ => ProtoError::new(
            ProtoErrorCode::Unsupported,
            format!(
                "rein does not know an update source for {}.",
                display_name(kind)
            ),
            "Update it with the vendor's own installer.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    use crate::harnesses::StaticHarnessCatalog;
    use async_trait::async_trait;
    use rein_harness::{Harness, HarnessError, HarnessSession, SessionSpec};
    use rein_protocol::HarnessOutputStream;

    use super::*;

    /// The harnesses a test's runner "updated": they detect at 99.0.0 from
    /// then on, as a real update leaves a newer CLI on disk.
    #[derive(Default)]
    struct Disk(StdMutex<HashSet<HarnessKind>>);

    impl Disk {
        fn updated(&self, kind: HarnessKind) -> bool {
            self.0.lock().expect("disk").contains(&kind)
        }

        fn bump(&self, install: HarnessInstall, kind: HarnessKind) -> HarnessInstall {
            if self.updated(kind) {
                HarnessInstall {
                    version: "99.0.0".into(),
                    ..install
                }
            } else {
                install
            }
        }
    }

    struct DiskCatalog {
        inner: Arc<dyn HarnessCatalog>,
        disk: Arc<Disk>,
    }

    impl HarnessCatalog for DiskCatalog {
        fn get(&self, kind: HarnessKind) -> Option<Arc<dyn Harness>> {
            self.inner.get(kind)
        }

        fn available(&self) -> Vec<HarnessKind> {
            self.inner.available()
        }

        fn detect(&self, kind: HarnessKind) -> Option<HarnessInstall> {
            self.inner
                .detect(kind)
                .map(|install| self.disk.bump(install, kind))
        }

        fn detect_install(&self, kind: HarnessKind) -> Detection {
            match self.inner.detect_install(kind) {
                Detection::Installed(install) => {
                    Detection::Installed(self.disk.bump(install, kind))
                }
                other => other,
            }
        }
    }

    /// Marks the harness an install command names as updated once it
    /// exits 0.
    struct DiskRunner {
        inner: Arc<dyn UpdateRunner>,
        disk: Arc<Disk>,
    }

    #[async_trait]
    impl UpdateRunner for DiskRunner {
        async fn run(
            &self,
            command: &UpdateCommand,
            on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            let result = self.inner.run(command, on_line).await;
            let probe = command.args == ["--version"]
                || command.args.first().is_some_and(|arg| arg == "info");
            if result == Ok(0) && !probe {
                let text = format!("{} {}", command.program, command.args.join(" "));
                for kind in crate::harnesses::all_harness_kinds() {
                    let names: &[&str] = match kind {
                        HarnessKind::Codex => &["codex"],
                        HarnessKind::ClaudeCode => &["claude"],
                        HarnessKind::Opencode => &["opencode"],
                        _ => &[],
                    };
                    if names.iter().any(|name| text.contains(name)) {
                        self.disk.0.lock().expect("disk").insert(kind);
                    }
                }
            }
            result
        }
    }

    impl HarnessVersionService {
        /// The service whose runner's successful installs show up in
        /// detection, as on a real machine.
        fn on_disk(
            catalog: Arc<dyn HarnessCatalog>,
            registry: Arc<dyn RegistryClient>,
            runner: Arc<dyn UpdateRunner>,
            busy: Arc<dyn TurnBusy>,
        ) -> Self {
            let disk = Arc::new(Disk::default());
            Self::new(
                Arc::new(DiskCatalog {
                    inner: catalog,
                    disk: Arc::clone(&disk),
                }),
                registry,
                Arc::new(DiskRunner {
                    inner: runner,
                    disk,
                }),
                busy,
            )
        }
    }

    struct ProbeHarness {
        kind: HarnessKind,
        install: Option<HarnessInstall>,
    }

    #[async_trait]
    impl Harness for ProbeHarness {
        fn kind(&self) -> HarnessKind {
            self.kind
        }

        fn detect(&self) -> Option<HarnessInstall> {
            self.install.clone()
        }

        async fn start_session(
            &self,
            _spec: SessionSpec,
        ) -> Result<Box<dyn HarnessSession>, HarnessError> {
            Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "sessions".into(),
            })
        }
    }

    fn catalog_with(kind: HarnessKind, install: Option<HarnessInstall>) -> Arc<dyn HarnessCatalog> {
        Arc::new(StaticHarnessCatalog::with(Arc::new(ProbeHarness {
            kind,
            install,
        })))
    }

    /// An npm-global copy, which rein is allowed to update itself.
    fn install(version: &str) -> HarnessInstall {
        HarnessInstall {
            path: PathBuf::from("/usr/lib/node_modules/@openai/codex/bin/codex"),
            version: version.into(),
        }
    }

    struct FixedRegistry(Option<&'static str>);

    #[async_trait]
    impl RegistryClient for FixedRegistry {
        async fn latest(&self, _package: &str) -> Option<String> {
            self.0.map(str::to_string)
        }
    }

    struct ScriptedRunner {
        code: i32,
        calls: StdMutex<Vec<(String, Vec<String>)>>,
    }

    #[async_trait]
    impl UpdateRunner for ScriptedRunner {
        async fn run(
            &self,
            command: &UpdateCommand,
            on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            self.calls
                .lock()
                .expect("calls")
                .push((command.program.clone(), command.args.clone()));
            on_line(UpdateLine {
                stream: HarnessOutputStream::Stdout,
                text: "updated".into(),
            });
            Ok(self.code)
        }
    }

    struct Busy(bool);

    #[async_trait]
    impl TurnBusy for Busy {
        async fn harness_busy(&self, _kind: HarnessKind) -> bool {
            self.0
        }
    }

    fn service(
        install: Option<HarnessInstall>,
        latest: Option<&'static str>,
        busy: bool,
    ) -> (
        Arc<HarnessVersionService>,
        Arc<ScriptedRunner>,
        broadcast::Receiver<HarnessUpdateEvent>,
    ) {
        let runner = Arc::new(ScriptedRunner {
            code: 0,
            calls: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, install),
            Arc::new(FixedRegistry(latest)),
            runner.clone(),
            Arc::new(Busy(busy)),
        ));
        let events = service.subscribe();
        (service, runner, events)
    }

    #[tokio::test]
    async fn reports_installed_latest_and_update_availability() {
        let (service, _, _) = service(Some(install("0.168.0")), Some("0.169.0"), false);
        let rows = service.list().await;
        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.installed.as_deref(), Some("0.168.0"));
        assert_eq!(codex.latest.as_deref(), Some("0.169.0"));
        assert!(codex.update_available);
        assert_eq!(
            codex.path.as_deref(),
            Path::new("/usr/lib/node_modules/@openai/codex/bin/codex").to_str()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pinned_program_is_listed_but_never_updated() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("codex");
        std::fs::write(&path, "#!/bin/sh\necho codex-cli 0.168.0\n").expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let program = rein_harness::HarnessProgram::managed(
            HarnessKind::Codex,
            &path,
            Vec::new(),
            Default::default(),
        )
        .expect("a valid pin");
        let runner = Arc::new(ScriptedRunner {
            code: 0,
            calls: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(HarnessVersionService::new(
            Arc::new(StaticHarnessCatalog::with(Arc::new(
                rein_harness::CodexHarness::with_managed_program(program),
            ))),
            Arc::new(FixedRegistry(Some("9.9.9"))),
            runner.clone(),
            Arc::new(Busy(false)),
        ));
        let rows = service.list().await;
        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.installed.as_deref(), Some("0.168.0"));
        assert_eq!(codex.path.as_deref(), path.to_str());
        assert_eq!(codex.method, HarnessUpdateMethod::Unavailable);
        assert!(!codex.update_available);
        let refused = service.start_update(HarnessKind::Codex).await.unwrap_err();
        assert_eq!(refused.code, ProtoErrorCode::Forbidden);
        assert!(runner.calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn an_update_of_a_denied_driver_is_forbidden_not_missing() {
        let policy = Arc::new(
            rein_managed_policy::ManagedPolicy::parse(
                br#"{
                    "schemaVersion": 1,
                    "organization": "Example Corp",
                    "providers": {"allowedDrivers": ["claude_code"]}
                }"#,
            )
            .expect("a valid policy"),
        );
        let runner = Arc::new(ScriptedRunner {
            code: 0,
            calls: StdMutex::new(Vec::new()),
        });
        // Codex is installed and could be updated, were it allowed.
        let service = Arc::new(HarnessVersionService::new(
            crate::managed_policy::providers::restrict(
                catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
                &policy,
            ),
            Arc::new(FixedRegistry(Some("9.9.9"))),
            runner.clone(),
            Arc::new(Busy(false)),
        ));
        let rows = service.list().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].harness, HarnessKind::ClaudeCode);
        assert!(rows[0].installed.is_none());
        let refused = service.start_update(HarnessKind::Codex).await.unwrap_err();
        assert_eq!(refused.code, ProtoErrorCode::Forbidden);
        assert!(refused.message.contains("administrator"), "{refused:?}");
        let hint = refused.hint.expect("what to do about it");
        assert!(!hint.to_lowercase().contains("install"), "{hint}");
        // Allowed, but not here.
        let missing = service
            .start_update(HarnessKind::ClaudeCode)
            .await
            .unwrap_err();
        assert_eq!(missing.code, ProtoErrorCode::NotFound);
        assert!(runner.calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn a_missing_harness_is_reported_not_hidden() {
        let (service, _, _) = service(None, Some("0.169.0"), false);
        let rows = service.list().await;
        assert_eq!(rows.len(), 4);
        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.installed, None);
        assert!(!codex.update_available);
        assert_eq!(codex.method, HarnessUpdateMethod::Unavailable);
    }

    #[tokio::test]
    async fn a_cli_too_slow_to_report_its_version_is_not_uninstalled_by_the_listing() {
        use rein_harness::FakeHarness;
        let codex = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = codex.account_limits();
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(StaticHarnessCatalog::with(Arc::new(codex)));
        let hosts = HostInventory::detect(Arc::clone(&catalog));
        let service = |catalog: &Arc<dyn HarnessCatalog>| {
            HarnessVersionService::on_disk(
                Arc::clone(catalog),
                Arc::new(FixedRegistry(Some("9.9.9"))),
                Arc::new(ScriptedRunner {
                    code: 0,
                    calls: StdMutex::new(Vec::new()),
                }),
                Arc::new(Busy(false)),
            )
        };
        let installed = |rows: &[HarnessVersionInfo]| {
            rows.iter()
                .find(|row| row.harness == HarnessKind::Codex)
                .and_then(|row| row.installed.clone())
        };
        let timed_out = |rows: &[HarnessVersionInfo]| {
            rows.iter()
                .any(|row| row.harness == HarnessKind::Codex && row.version_timed_out)
        };

        // Listed at startup; the version listing answers normally first.
        hosts.set_installed([HarnessKind::Codex]);
        let versions = service(&catalog);
        let version = installed(&versions.list_into(&hosts).await).expect("installed");
        // Then `--version` is slow: the CLI stays on the host list, and its
        // row keeps the version last found.
        versions.invalidate().await;
        limits.time_out_detect(true);
        let rows = versions.list_into(&hosts).await;
        assert_eq!(hosts.installed_harnesses(), [HarnessKind::Codex]);
        assert_eq!(installed(&rows), Some(version));
        // A last version is known, so the row is an ordinary installed one.
        assert!(!timed_out(&rows));
        // A slow answer is not kept for three hours.
        let valid_until = versions
            .cache
            .lock()
            .await
            .as_ref()
            .map(|cached| cached.valid_until)
            .expect("cached");
        assert!(valid_until <= Instant::now() + UNKNOWN_TTL);

        // Slow from the first listing on: kept, since the host lists it.
        let versions = service(&catalog);
        let rows = versions.list_into(&hosts).await;
        assert_eq!(installed(&rows), None);
        // The row says installed with its version unknown, not missing.
        assert!(timed_out(&rows));
        assert_eq!(hosts.installed_harnesses(), [HarnessKind::Codex]);
        // Not brought back once a detection found it missing.
        hosts.set_installed([]);
        versions.invalidate().await;
        versions.list_into(&hosts).await;
        assert!(hosts.installed_harnesses().is_empty());
    }

    #[tokio::test]
    async fn an_offline_registry_is_unknown_not_an_error() {
        let (service, _, _) = service(Some(install("0.168.0")), None, false);
        let rows = service.list().await;
        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.installed.as_deref(), Some("0.168.0"));
        assert_eq!(codex.latest, None);
        assert!(!codex.update_available);
    }

    #[tokio::test]
    async fn the_registry_answer_is_cached() {
        let registry = Arc::new(CountingRegistry::default());
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            registry.clone(),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));
        service.list().await;
        service.list().await;
        // One registry read per npm-distributed harness, and none on the
        // second listing.
        assert_eq!(registry.calls(), 3);
    }

    #[tokio::test]
    async fn an_in_flight_refresh_cannot_write_back_after_an_update() {
        struct GatedRegistry {
            started: tokio::sync::mpsc::UnboundedSender<()>,
            release: tokio::sync::Semaphore,
            calls: std::sync::atomic::AtomicUsize,
        }

        #[async_trait]
        impl RegistryClient for GatedRegistry {
            async fn latest(&self, _package: &str) -> Option<String> {
                let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if call < 3 {
                    let _ = self.started.send(());
                    // Block until the update has invalidated the cache.
                    let _permit = self.release.acquire().await.expect("release");
                    return Some("1.0.0".to_owned());
                }
                Some("2.0.0".to_owned())
            }
        }

        let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = Arc::new(GatedRegistry {
            started,
            release: tokio::sync::Semaphore::new(0),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            registry.clone(),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));

        // A refresh starts and all three lookups block inside the registry.
        let listing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.list().await }
        });
        for _ in 0..3 {
            started_rx.recv().await.expect("a lookup started");
        }

        // An update finishes while the refresh is still in flight.
        service.invalidate().await;

        registry.release.add_permits(3);
        let stale = listing.await.expect("listing");
        // The in-flight caller still receives the rows it asked for...
        assert!(
            stale
                .iter()
                .any(|row| row.latest.as_deref() == Some("1.0.0")),
            "the in-flight listing lost its rows"
        );

        // ...but they were not cached: the next list re-probes and sees the
        // version published after the update.
        let rows = service.list().await;
        assert!(
            rows.iter()
                .any(|row| row.latest.as_deref() == Some("2.0.0")),
            "the stale refresh was written back over the invalidation"
        );
        assert_eq!(registry.calls.load(std::sync::atomic::Ordering::SeqCst), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn an_all_unknown_listing_is_retried_soon() {
        #[derive(Default)]
        struct CountingMissingRegistry {
            calls: StdMutex<u32>,
        }

        #[async_trait]
        impl RegistryClient for CountingMissingRegistry {
            async fn latest(&self, _package: &str) -> Option<String> {
                *self.calls.lock().expect("calls") += 1;
                None
            }
        }

        let registry = Arc::new(CountingMissingRegistry::default());
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            registry.clone(),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));

        service.list().await;
        service.list().await;
        // The unknown answer is cached, so opening Settings twice is cheap.
        assert_eq!(*registry.calls.lock().expect("calls"), 3);

        // But a person who reconnects and presses "Check again" does not wait
        // minutes for the stale answer to expire.
        tokio::time::advance(UNKNOWN_TTL + Duration::from_secs(1)).await;
        service.list().await;
        assert_eq!(*registry.calls.lock().expect("calls"), 6);
    }

    #[tokio::test]
    async fn opencode_2_sees_releases_from_its_new_package() {
        // OpenCode 2.x left `opencode-ai` (frozen at 1.19.6) for
        // `@opencode/cli`; checking the old package hid every 2.x release.
        struct SplitRegistry;

        #[async_trait]
        impl RegistryClient for SplitRegistry {
            async fn latest(&self, package: &str) -> Option<String> {
                match package {
                    "opencode-ai" => Some("1.19.6".into()),
                    "@opencode/cli" => Some("2.4.3".into()),
                    _ => None,
                }
            }
        }

        for (installed, latest, update_available) in [
            ("2.0.23", "2.4.3", true),
            ("2.4.3", "2.4.3", false),
            ("1.19.2", "1.19.6", true),
        ] {
            let service = Arc::new(HarnessVersionService::on_disk(
                catalog_with(HarnessKind::Opencode, Some(install(installed))),
                Arc::new(SplitRegistry),
                Arc::new(ScriptedRunner {
                    code: 0,
                    calls: StdMutex::new(Vec::new()),
                }),
                Arc::new(Busy(false)),
            ));
            let rows = service.list().await;
            let opencode = rows
                .iter()
                .find(|row| row.harness == HarnessKind::Opencode)
                .expect("opencode row");
            assert_eq!(opencode.latest.as_deref(), Some(latest), "{installed}");
            assert_eq!(opencode.update_available, update_available, "{installed}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_lookup_keeps_the_completed_answers() {
        struct PartlyHangingRegistry;

        #[async_trait]
        impl RegistryClient for PartlyHangingRegistry {
            async fn latest(&self, package: &str) -> Option<String> {
                match package {
                    "@openai/codex" => {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        None
                    }
                    "@anthropic-ai/claude-code" => Some("2.1.0".into()),
                    "@opencode/cli" => Some("2.2.0".into()),
                    _ => None,
                }
            }
        }

        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            Arc::new(PartlyHangingRegistry),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));

        let rows = service.list().await;
        let known: Vec<_> = rows
            .iter()
            .filter(|row| row.latest.is_some())
            .map(|row| (row.harness, row.latest.clone()))
            .collect();
        assert_eq!(
            known,
            vec![
                (HarnessKind::ClaudeCode, Some("2.1.0".to_owned())),
                (HarnessKind::Opencode, Some("2.2.0".to_owned())),
            ],
            "a stalled lookup discarded the completed answers"
        );
        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.latest, None);
    }

    #[tokio::test]
    async fn a_black_holed_registry_cannot_stall_the_listing() {
        struct HangingRegistry;

        #[async_trait]
        impl RegistryClient for HangingRegistry {
            async fn latest(&self, _package: &str) -> Option<String> {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                None
            }
        }

        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            Arc::new(HangingRegistry),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));

        let started = std::time::Instant::now();
        let rows = service.list().await;
        assert!(
            started.elapsed() <= REGISTRY_TIMEOUT + std::time::Duration::from_secs(2),
            "list waited {:?}",
            started.elapsed()
        );

        let codex = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex row");
        assert_eq!(codex.installed.as_deref(), Some("0.168.0"));
        assert_eq!(codex.latest, None);
        assert!(!codex.update_available);
    }

    #[tokio::test]
    async fn registry_lookups_run_concurrently() {
        #[derive(Default)]
        struct SlowRegistry {
            starts: StdMutex<Vec<std::time::Instant>>,
        }

        #[async_trait]
        impl RegistryClient for SlowRegistry {
            async fn latest(&self, _package: &str) -> Option<String> {
                self.starts
                    .lock()
                    .expect("starts")
                    .push(std::time::Instant::now());
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                Some("0.169.0".into())
            }
        }

        let registry = Arc::new(SlowRegistry::default());
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(HarnessKind::Codex, Some(install("0.168.0"))),
            registry.clone(),
            Arc::new(ScriptedRunner {
                code: 0,
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));

        let started = std::time::Instant::now();
        let rows = service.list().await;
        // Three serial 300ms probes would take 900ms; concurrent ones ~300ms.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(700),
            "list took {:?}",
            started.elapsed()
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.latest.as_deref() == Some("0.169.0"))
                .count(),
            3
        );

        let starts = registry.starts.lock().expect("starts");
        assert_eq!(starts.len(), 3);
        let first = *starts.iter().min().expect("a start");
        let spread = starts
            .iter()
            .map(|start| start.duration_since(first))
            .max()
            .expect("a spread");
        assert!(
            spread < std::time::Duration::from_millis(100),
            "lookups started {spread:?} apart"
        );
    }

    #[derive(Default)]
    struct CountingRegistry {
        calls: StdMutex<u32>,
    }

    impl CountingRegistry {
        fn calls(&self) -> u32 {
            *self.calls.lock().expect("calls")
        }
    }

    #[async_trait]
    impl RegistryClient for CountingRegistry {
        async fn latest(&self, _package: &str) -> Option<String> {
            *self.calls.lock().expect("calls") += 1;
            Some("0.169.0".into())
        }
    }

    #[tokio::test]
    async fn updates_stream_output_and_finish() {
        let (service, runner, mut events) =
            service(Some(install("0.168.0")), Some("0.169.0"), false);
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("update starts");
        let mut lines = Vec::new();
        let finished = loop {
            match events.recv().await.expect("event") {
                HarnessUpdateEvent::Output { line, .. } => lines.push(line),
                finished @ HarnessUpdateEvent::Finished { .. } => break finished,
            }
        };
        assert_eq!(lines, vec!["updated".to_string()]);
        match finished {
            HarnessUpdateEvent::Finished {
                ok, from_version, ..
            } => {
                assert!(ok);
                assert_eq!(from_version.as_deref(), Some("0.168.0"));
            }
            other => panic!("expected a finish, got {other:?}"),
        }
        assert_eq!(
            runner.calls.lock().expect("calls").as_slice(),
            &[(
                "npm".to_string(),
                vec![
                    "i".to_string(),
                    "-g".to_string(),
                    "@openai/codex@latest".to_string()
                ]
            )]
        );
    }

    #[tokio::test]
    async fn an_active_turn_refuses_the_update() {
        let (service, runner, _) = service(Some(install("0.168.0")), Some("0.169.0"), true);
        let error = service
            .start_update(HarnessKind::Codex)
            .await
            .expect_err("busy harness is refused");
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(error.message.contains("working on a turn"));
        assert!(runner.calls.lock().expect("calls").is_empty());
    }

    /// A package manager that answers `--version` and then prints `lines`
    /// and exits with `code` for the install.
    struct ManagerRunner {
        version: &'static str,
        lines: &'static [&'static str],
        code: i32,
        calls: StdMutex<Vec<UpdateCommand>>,
    }

    #[async_trait]
    impl UpdateRunner for ManagerRunner {
        async fn run(
            &self,
            command: &UpdateCommand,
            on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            self.calls.lock().expect("calls").push(command.clone());
            if command.args == ["--version"] {
                on_line(UpdateLine {
                    stream: HarnessOutputStream::Stdout,
                    text: self.version.into(),
                });
                return Ok(0);
            }
            for line in self.lines {
                on_line(UpdateLine {
                    stream: HarnessOutputStream::Stderr,
                    text: (*line).into(),
                });
            }
            Ok(self.code)
        }
    }

    async fn run_with_manager(
        path: &str,
        runner: Arc<ManagerRunner>,
    ) -> (Vec<UpdateCommand>, bool, String) {
        let service = Arc::new(HarnessVersionService::on_disk(
            catalog_with(
                HarnessKind::Codex,
                Some(HarnessInstall {
                    path: PathBuf::from(path),
                    version: "0.168.0".into(),
                }),
            ),
            Arc::new(FixedRegistry(Some("0.169.0"))),
            runner.clone(),
            Arc::new(Busy(false)),
        ));
        let mut events = service.subscribe();
        // The listing the page read first: it names the latest version.
        service.list().await;
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("rein runs it");
        let (ok, message) = loop {
            if let HarnessUpdateEvent::Finished { ok, message, .. } =
                events.recv().await.expect("event")
            {
                break (ok, message);
            }
        };
        let calls = runner.calls.lock().expect("calls").clone();
        (calls, ok, message)
    }

    /// ADR-161: a pnpm install was refused with "Run this in a terminal".
    /// rein now runs it, with the exact latest version and the build
    /// approval pnpm 10.4+ needs.
    #[tokio::test]
    async fn a_pnpm_install_is_updated_by_rein() {
        let runner = Arc::new(ManagerRunner {
            version: "10.6.2",
            lines: &["Progress: resolved 1, reused 0, downloaded 1, added 1, done"],
            code: 0,
            calls: StdMutex::new(Vec::new()),
        });
        let (calls, ok, _) = run_with_manager("/home/me/.local/share/pnpm/codex", runner).await;
        assert!(ok);
        let argv: Vec<(String, Vec<String>)> = calls
            .iter()
            .map(|call| (call.program.clone(), call.args.clone()))
            .collect();
        assert_eq!(
            argv,
            [
                ("pnpm".to_string(), vec!["--version".to_string()]),
                (
                    "pnpm".to_string(),
                    vec![
                        "add".to_string(),
                        "-g".to_string(),
                        "--allow-build=@openai/codex".to_string(),
                        "@openai/codex@0.169.0".to_string(),
                    ]
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_update_says_why_in_plain_words() {
        let runner = Arc::new(ManagerRunner {
            version: "4.5.0",
            lines: &["Usage Error: Couldn't find a script named \"global\"."],
            code: 1,
            calls: StdMutex::new(Vec::new()),
        });
        let (calls, ok, message) = run_with_manager(
            "/home/me/.config/yarn/global/node_modules/@openai/codex/bin/codex",
            runner,
        )
        .await;
        assert!(!ok);
        assert_eq!(calls.len(), 1, "yarn is not probed: {calls:?}");
        assert_eq!(calls[0].args, ["global", "add", "@openai/codex@latest"]);
        assert!(message.contains("exited with code 1"), "{message}");
        assert!(message.contains("Yarn 2 or later"), "{message}");

        let runner = Arc::new(ManagerRunner {
            version: "",
            lines: &["npm error code EACCES", "npm error syscall rename"],
            code: 243,
            calls: StdMutex::new(Vec::new()),
        });
        let (_, ok, message) =
            run_with_manager("/usr/lib/node_modules/@openai/codex/bin/codex", runner).await;
        assert!(!ok);
        assert!(message.contains("permission denied"), "{message}");
        assert!(message.contains("does not use sudo"), "{message}");
    }

    #[test]
    fn what_rein_cannot_run_says_why() {
        let error = manual_or_unknown(
            HarnessKind::Codex,
            &HarnessUpdateMethod::Manual {
                command: "brew upgrade codex".into(),
                reason: Some(rein_protocol::HarnessManualReason::HomebrewAsRoot),
            },
        );
        assert_eq!(error.code, ProtoErrorCode::Unsupported);
        assert!(error.message.contains("root"), "{}", error.message);
        assert!(
            error
                .hint
                .as_deref()
                .is_some_and(|hint| hint.contains("brew upgrade codex"))
        );
        let error = manual_or_unknown(
            HarnessKind::Codex,
            &HarnessUpdateMethod::Manual {
                command: "npm i -g @openai/codex@latest".into(),
                reason: Some(rein_protocol::HarnessManualReason::NoPackageManager),
            },
        );
        assert!(error.message.contains("no npm"), "{}", error.message);
    }

    /// ADR-161: a missing harness's row says whether Install can run on
    /// this machine; an installed one, and the harnesses this daemon does
    /// not run, offer nothing to install.
    #[tokio::test]
    async fn a_missing_harness_offers_its_installer() {
        let rows = |install: Option<HarnessInstall>, installer: Option<&'static str>| {
            let service = HarnessVersionService::on_disk(
                catalog_with(HarnessKind::Codex, install),
                Arc::new(FixedRegistry(Some("0.169.0"))),
                Arc::new(ScriptedRunner {
                    code: 0,
                    calls: StdMutex::new(Vec::new()),
                }),
                Arc::new(Busy(false)),
            )
            .with_installers(Arc::new(move |_| installer.map(str::to_string)));
            async move { service.list().await }
        };
        let offer = |rows: &[HarnessVersionInfo], kind: HarnessKind| {
            rows.iter()
                .find(|row| row.harness == kind)
                .expect("row")
                .install
                .clone()
        };
        let missing = rows(
            None,
            Some("curl -fsSL https://example.invalid/install.sh | sh"),
        )
        .await;
        assert_eq!(
            offer(&missing, HarnessKind::Codex),
            Some(HarnessInstallOffer::Available {
                command: "curl -fsSL https://example.invalid/install.sh | sh".into()
            })
        );
        // Not in this daemon's catalog: nothing would run it.
        assert_eq!(
            offer(&missing, HarnessKind::ClaudeCode),
            Some(HarnessInstallOffer::Unknown)
        );
        let unknown = rows(None, None).await;
        assert_eq!(
            offer(&unknown, HarnessKind::Codex),
            Some(HarnessInstallOffer::Unknown)
        );
        let installed = rows(Some(install("0.168.0")), Some("anything")).await;
        assert_eq!(offer(&installed, HarnessKind::Codex), None);
    }

    #[tokio::test]
    async fn an_uninstalled_harness_cannot_be_updated() {
        let (service, _, _) = service(None, None, false);
        let error = service
            .start_update(HarnessKind::Codex)
            .await
            .expect_err("missing harness");
        assert_eq!(error.code, ProtoErrorCode::NotFound);
    }

    /// A runner whose installs end only when the test lets them.
    struct GatedRunner {
        started: StdMutex<Vec<String>>,
        gate: tokio::sync::Semaphore,
    }

    impl GatedRunner {
        fn started(&self) -> Vec<String> {
            self.started.lock().expect("started").clone()
        }
    }

    #[async_trait]
    impl UpdateRunner for GatedRunner {
        async fn run(
            &self,
            command: &UpdateCommand,
            _on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            self.started
                .lock()
                .expect("started")
                .push(command.args.last().cloned().unwrap_or_default());
            self.gate.acquire().await.expect("gate").forget();
            Ok(0)
        }
    }

    struct SwitchableBusy(std::sync::atomic::AtomicBool);

    #[async_trait]
    impl TurnBusy for SwitchableBusy {
        async fn harness_busy(&self, kind: HarnessKind) -> bool {
            kind == HarnessKind::ClaudeCode && self.0.load(Ordering::SeqCst)
        }
    }

    /// Codex and Claude Code, both npm-global copies, over a gated runner.
    fn two_harnesses() -> (
        Arc<HarnessVersionService>,
        Arc<GatedRunner>,
        Arc<SwitchableBusy>,
        broadcast::Receiver<HarnessUpdateEvent>,
    ) {
        let catalog = StaticHarnessCatalog::with(Arc::new(ProbeHarness {
            kind: HarnessKind::Codex,
            install: Some(install("0.168.0")),
        }))
        .and(Arc::new(ProbeHarness {
            kind: HarnessKind::ClaudeCode,
            install: Some(HarnessInstall {
                path: PathBuf::from("/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
                version: "2.1.0".into(),
            }),
        }));
        let runner = Arc::new(GatedRunner {
            started: StdMutex::new(Vec::new()),
            gate: tokio::sync::Semaphore::new(0),
        });
        let busy = Arc::new(SwitchableBusy(std::sync::atomic::AtomicBool::new(false)));
        let service = Arc::new(HarnessVersionService::on_disk(
            Arc::new(catalog),
            Arc::new(FixedRegistry(Some("9.9.9"))),
            runner.clone(),
            busy.clone(),
        ));
        let events = service.subscribe();
        (service, runner, busy, events)
    }

    async fn next_finish(
        events: &mut broadcast::Receiver<HarnessUpdateEvent>,
    ) -> (HarnessKind, bool) {
        loop {
            if let HarnessUpdateEvent::Finished { harness, ok, .. } =
                events.recv().await.expect("event")
            {
                return (harness, ok);
            }
        }
    }

    async fn until(check: impl Fn() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(check(), "condition never held");
    }

    /// No turns, for rein's own update's count.
    struct NoTurns;

    #[async_trait]
    impl crate::host_update::ActiveTurns for NoTurns {
        async fn active_turns(&self) -> usize {
            0
        }
    }

    /// rein's own update counts the installs running or waiting here as
    /// work a restart would stop, until they finish (ADR-138).
    #[tokio::test]
    async fn rein_updates_count_running_and_waiting_installs_until_they_finish() {
        use crate::host_update::ActiveTurns;
        let (service, runner, _, mut events) = two_harnesses();
        let work = crate::host_update::RestartWork {
            turns: Arc::new(NoTurns),
            installs: service.machine_installs(),
            terminals: Arc::new(|| 0),
        };
        assert_eq!(work.running_installs().await, 0);
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        service
            .start_update(HarnessKind::ClaudeCode)
            .await
            .expect("claude code waits");
        assert_eq!(work.running_installs().await, 2);
        runner.gate.add_permits(2);
        next_finish(&mut events).await;
        next_finish(&mut events).await;
        assert_eq!(work.running_installs().await, 0);
    }

    /// A harness whose install the test moves between reads.
    struct MovableHarness {
        kind: HarnessKind,
        path: PathBuf,
        version: Arc<StdMutex<Option<String>>>,
    }

    #[async_trait]
    impl Harness for MovableHarness {
        fn kind(&self) -> HarnessKind {
            self.kind
        }

        fn detect(&self) -> Option<HarnessInstall> {
            self.version
                .lock()
                .expect("version")
                .clone()
                .map(|version| HarnessInstall {
                    path: self.path.clone(),
                    version,
                })
        }

        async fn start_session(
            &self,
            _spec: SessionSpec,
        ) -> Result<Box<dyn HarnessSession>, HarnessError> {
            Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "sessions".into(),
            })
        }
    }

    /// A registry whose answer the test changes.
    struct MovableRegistry(StdMutex<Option<String>>);

    #[async_trait]
    impl RegistryClient for MovableRegistry {
        async fn latest(&self, _package: &str) -> Option<String> {
            self.0.lock().expect("latest").clone()
        }
    }

    type Answer = Box<dyn Fn(&UpdateCommand) -> (Vec<&'static str>, i32) + Send + Sync>;

    /// A runner that answers each command from a closure and logs them.
    struct AnswerRunner {
        answer: Answer,
        calls: StdMutex<Vec<UpdateCommand>>,
    }

    #[async_trait]
    impl UpdateRunner for AnswerRunner {
        async fn run(
            &self,
            command: &UpdateCommand,
            on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            self.calls.lock().expect("calls").push(command.clone());
            let (lines, code) = (self.answer)(command);
            for line in lines {
                on_line(UpdateLine {
                    stream: HarnessOutputStream::Stdout,
                    text: line.into(),
                });
            }
            Ok(code)
        }
    }

    struct Moving {
        service: Arc<HarnessVersionService>,
        version: Arc<StdMutex<Option<String>>>,
        registry: Arc<MovableRegistry>,
        runner: Arc<AnswerRunner>,
        events: broadcast::Receiver<HarnessUpdateEvent>,
    }

    /// Codex at `path`, 0.168.0, with a registry at 0.169.0; no install
    /// changes what is detected unless the test (or `answer`) moves it.
    fn moving(path: &str, answer: Answer) -> Moving {
        moving_by(path, |_| answer)
    }

    /// [`moving`], with an answer that can move the detected version.
    fn moving_by(
        path: &str,
        answer: impl FnOnce(Arc<StdMutex<Option<String>>>) -> Answer,
    ) -> Moving {
        let version = Arc::new(StdMutex::new(Some("0.168.0".to_string())));
        let answer = answer(Arc::clone(&version));
        let catalog = StaticHarnessCatalog::with(Arc::new(MovableHarness {
            kind: HarnessKind::Codex,
            path: PathBuf::from(path),
            version: Arc::clone(&version),
        }));
        let registry = Arc::new(MovableRegistry(StdMutex::new(Some("0.169.0".into()))));
        let runner = Arc::new(AnswerRunner {
            answer,
            calls: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(HarnessVersionService::new(
            Arc::new(catalog),
            registry.clone(),
            runner.clone(),
            Arc::new(Busy(false)),
        ));
        let events = service.subscribe();
        Moving {
            service,
            version,
            registry,
            runner,
            events,
        }
    }

    async fn finished_with(
        events: &mut broadcast::Receiver<HarnessUpdateEvent>,
    ) -> (
        bool,
        Option<HarnessUpdateOutcome>,
        Option<HarnessUpdateReason>,
        String,
    ) {
        loop {
            if let HarnessUpdateEvent::Finished {
                ok,
                outcome,
                reason,
                message,
                ..
            } = events.recv().await.expect("event")
            {
                return (ok, outcome, reason, message);
            }
        }
    }

    /// ADR-161: the page saw 0.168.0 with 0.169.0 available, and another
    /// tool updated Codex to 0.170.0 before the update's turn came. It is
    /// read again once the update holds the slot: nothing older is pinned
    /// and nothing runs.
    #[tokio::test]
    async fn an_update_never_installs_an_older_version_than_is_there_now() {
        let mut moving = moving(
            "/home/me/.local/share/pnpm/codex",
            Box::new(|_| (vec!["11.1.0"], 0)),
        );
        // The listing the page read: 0.169.0 available.
        moving.service.list().await;
        // Another update holds the machine.
        let ticket = moving.service.installs.admit().expect("open");
        let slot = ticket.try_slot().expect("free");
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        *moving.version.lock().unwrap() = Some("0.170.0".into());
        drop(slot);
        drop(ticket);
        let (ok, outcome, _, message) = finished_with(&mut moving.events).await;
        assert!(ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::AlreadyCurrent));
        assert!(message.contains("0.170.0"), "{message}");
        assert!(
            moving.runner.calls.lock().unwrap().is_empty(),
            "no package manager ran"
        );
    }

    /// The pin is what the registry says once the update runs, not what a
    /// listing cached earlier.
    #[tokio::test]
    async fn a_pnpm_pin_is_read_fresh_when_the_update_runs() {
        let mut moving = moving(
            "/home/me/.local/share/pnpm/codex",
            Box::new(|command| {
                if command.args == ["--version"] {
                    (vec!["10.6.0"], 0)
                } else {
                    (vec![], 0)
                }
            }),
        );
        moving.service.list().await;
        *moving.registry.0.lock().unwrap() = Some("0.171.0".into());
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (_, _, _, _) = finished_with(&mut moving.events).await;
        let calls = moving.runner.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .last()
                .expect("the add")
                .args
                .last()
                .map(String::as_str),
            Some("@openai/codex@0.171.0")
        );
    }

    /// GPT r2 P1-2: with no registry answer, pnpm's own `latest` (a mirror,
    /// its cache, its release age) may be older than what is installed. pnpm
    /// does not run, and the update ends retryable.
    #[tokio::test]
    async fn pnpm_never_runs_without_a_newer_version_rein_read_itself() {
        let mut moving = moving(
            "/home/me/.local/share/pnpm/codex",
            Box::new(|_| (vec!["11.28.12"], 0)),
        );
        *moving.registry.0.lock().unwrap() = None;
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, reason, message) = finished_with(&mut moving.events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::Failed));
        assert_eq!(reason, Some(HarnessUpdateReason::LatestUnknown));
        assert!(
            moving.runner.calls.lock().unwrap().is_empty(),
            "pnpm did not run"
        );
    }

    /// A package manager that leaves an older version did not update it.
    #[tokio::test]
    async fn a_run_that_leaves_an_older_version_is_a_failure() {
        let mut moving = moving_by("/home/me/.local/share/pnpm/codex", |version| {
            Box::new(move |command| {
                if command.args == ["--version"] {
                    (vec!["11.28.12"], 0)
                } else {
                    *version.lock().unwrap() = Some("0.167.0".into());
                    (vec![], 0)
                }
            })
        });
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, reason, message) = finished_with(&mut moving.events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::Failed));
        assert_eq!(reason, Some(HarnessUpdateReason::Downgraded));
        assert!(!message.contains("Updated"), "{message}");
    }

    /// ADR-161: a client's hold closes admission with its count, ends on
    /// release or by itself, and never reopens what a host update's commit
    /// closed.
    #[tokio::test]
    async fn a_restart_hold_closes_admission_until_released_or_expired() {
        let installs = MachineInstalls::new();
        let ticket = installs.admit().unwrap();
        assert_eq!(
            installs.hold_for_restart("h".into(), Duration::from_secs(60)),
            Err(1)
        );
        drop(ticket);
        installs
            .hold_for_restart("h".into(), Duration::from_secs(60))
            .unwrap();
        assert!(installs.admit().is_err());
        // A commit closes it too; releasing the hold leaves the commit's.
        installs.close_for_restart(false).unwrap();
        installs.release_hold("h");
        installs.release_hold("h");
        assert!(installs.admit().is_err(), "the commit still holds it");
        installs.reopen();
        assert!(installs.admit().is_ok());

        // Never released: it ends by itself.
        installs
            .hold_for_restart("lost".into(), Duration::from_millis(100))
            .unwrap();
        assert!(installs.admit().is_err());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(installs.admit().is_ok(), "expired");
    }

    /// GPT r3 nit: the same release read another way ("0.168" after
    /// "0.168.0") is no update.
    #[tokio::test]
    async fn the_same_release_written_another_way_is_not_an_update() {
        let mut moving = moving_by("/usr/lib/node_modules/@openai/codex/bin/codex", |version| {
            Box::new(move |_| {
                *version.lock().unwrap() = Some("0.168".into());
                (vec![], 0)
            })
        });
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, _reason, message) = finished_with(&mut moving.events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::StillOutdated));
        assert!(!message.contains("Updated"), "{message}");
    }

    /// With no registry answer, an update that changed nothing proves
    /// nothing: it is not "up to date".
    #[tokio::test]
    async fn no_change_with_an_unknown_newest_is_not_up_to_date() {
        let mut moving = moving(
            "/usr/lib/node_modules/@openai/codex/bin/codex",
            Box::new(|_| (vec![], 0)),
        );
        *moving.registry.0.lock().unwrap() = None;
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, reason, message) = finished_with(&mut moving.events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::StillOutdated));
        assert_eq!(reason, Some(HarnessUpdateReason::LatestUnknown));
        assert_eq!(moving.runner.calls.lock().unwrap().len(), 1, "npm ran");
    }

    /// A pnpm 11 that waits for a release to age says so, as "still needs
    /// an update", not as a broken machine.
    #[tokio::test]
    async fn pnpm_waiting_for_a_release_to_age_still_needs_the_update() {
        let mut moving = moving(
            "/home/me/.local/share/pnpm/codex",
            Box::new(|command| {
                if command.args == ["--version"] {
                    (vec!["11.28.12"], 0)
                } else {
                    (
                        vec![
                            " ERR_PNPM_NO_MATURE_MATCHING_VERSION  1 version does not meet the minimumReleaseAge constraint:",
                        ],
                        1,
                    )
                }
            }),
        );
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, reason, _) = finished_with(&mut moving.events).await;
        assert!(!ok);
        assert_eq!(outcome, Some(HarnessUpdateOutcome::StillOutdated));
        assert_eq!(reason, Some(HarnessUpdateReason::PnpmReleaseAge));
    }

    fn running_as_root() -> bool {
        #[cfg(unix)]
        {
            // SAFETY: `geteuid` reads process state and cannot fail.
            unsafe { libc::geteuid() == 0 }
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Homebrew trailing npm: `brew upgrade` exits 0 and changes nothing.
    /// That is "still needs an update", with the reason, never "updated";
    /// and a CLI gone after the command is "not found", never "updated".
    #[tokio::test]
    async fn a_homebrew_update_that_changes_nothing_is_not_reported_as_updated() {
        if running_as_root() {
            return; // Homebrew rows are manual under root.
        }
        let path = "/opt/homebrew/Cellar/codex/0.168.0/bin/codex";
        let mut moving = moving(path, Box::new(|_| (vec![], 0)));
        moving
            .service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, reason, message) = finished_with(&mut moving.events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::StillOutdated));
        assert_eq!(reason, Some(HarnessUpdateReason::HomebrewBehind));
        assert!(!message.contains("Updated"), "{message}");

        // The CLI is gone once the upgrade ran.
        let version = Arc::new(StdMutex::new(Some("0.168.0".to_string())));
        let gone = Arc::clone(&version);
        let service = Arc::new(HarnessVersionService::new(
            Arc::new(StaticHarnessCatalog::with(Arc::new(MovableHarness {
                kind: HarnessKind::Codex,
                path: PathBuf::from(path),
                version,
            }))),
            Arc::new(FixedRegistry(Some("0.169.0"))),
            Arc::new(AnswerRunner {
                answer: Box::new(move |command| {
                    if command.args.first().is_some_and(|arg| arg == "upgrade") {
                        *gone.lock().unwrap() = None;
                    }
                    (vec![], 0)
                }),
                calls: StdMutex::new(Vec::new()),
            }),
            Arc::new(Busy(false)),
        ));
        let mut events = service.subscribe();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, _, message) = finished_with(&mut events).await;
        assert!(!ok, "{message}");
        assert_eq!(outcome, Some(HarnessUpdateOutcome::NotFound));
    }

    /// A Homebrew upgrade runs with curl's stall limit from rein's data
    /// folder, so a dead download ends with Homebrew's own error (ADR-227).
    #[tokio::test]
    async fn a_homebrew_upgrade_gets_a_download_stall_limit() {
        if running_as_root() || std::env::var_os("HOMEBREW_CURLRC").is_some() {
            return; // Homebrew rows are manual under root; theirs would win.
        }
        let data = tempfile::tempdir().expect("tempdir");
        let path = "/opt/homebrew/Cellar/codex/0.168.0/bin/codex";
        let runner = Arc::new(AnswerRunner {
            answer: Box::new(|_| {
                (
                    vec![
                        "curl: (28) Operation too slow. Less than 1 bytes/sec transferred the last 120 seconds",
                    ],
                    1,
                )
            }),
            calls: StdMutex::new(Vec::new()),
        });
        let service = Arc::new(
            HarnessVersionService::new(
                Arc::new(StaticHarnessCatalog::with(Arc::new(MovableHarness {
                    kind: HarnessKind::Codex,
                    path: PathBuf::from(path),
                    version: Arc::new(StdMutex::new(Some("0.168.0".to_string()))),
                }))),
                Arc::new(FixedRegistry(Some("0.169.0"))),
                runner.clone(),
                Arc::new(Busy(false)),
            )
            .with_data_dir(data.path().to_path_buf()),
        );
        let mut events = service.subscribe();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, _, reason, message) = finished_with(&mut events).await;
        assert!(!ok, "{message}");
        assert_eq!(reason, Some(HarnessUpdateReason::RegistryUnreachable));
        let calls = runner.calls.lock().expect("calls").clone();
        let upgrade = calls
            .iter()
            .find(|command| command.args.first().is_some_and(|arg| arg == "upgrade"))
            .expect("brew upgrade ran");
        let curlrc = data
            .path()
            .join(rein_harness::versions::HOMEBREW_CURLRC_FILE);
        assert!(
            upgrade
                .env
                .contains(&("HOMEBREW_CURLRC".to_string(), curlrc.display().to_string())),
            "{:?}",
            upgrade.env
        );
        assert!(
            std::fs::read_to_string(&curlrc)
                .expect("written")
                .contains("speed-time")
        );
    }

    /// A Homebrew row offers what Homebrew would install, not npm's newer
    /// version it cannot deliver yet.
    #[tokio::test]
    async fn a_homebrew_row_offers_homebrews_own_version() {
        if running_as_root() {
            return;
        }
        let moving = moving(
            "/opt/homebrew/Cellar/codex/0.168.0/bin/codex",
            Box::new(|command| {
                if command.args.first().is_some_and(|arg| arg == "info") {
                    (
                        vec![
                            r#"{"formulae":[{"name":"codex","versions":{"stable":"0.168.5"}}],"casks":[]}"#,
                        ],
                        0,
                    )
                } else {
                    (vec![], 0)
                }
            }),
        );
        let rows = moving.service.list().await;
        let row = rows
            .iter()
            .find(|row| row.harness == HarnessKind::Codex)
            .expect("codex");
        assert_eq!(row.latest.as_deref(), Some("0.168.5"));
        assert!(row.update_available);
    }

    /// rein's own update, ready to install whenever asked.
    struct ReadyBackend;

    #[async_trait]
    impl crate::host_update::Backend for ReadyBackend {
        fn capability(&self) -> crate::host_update::Capability {
            crate::host_update::Capability {
                method: rein_protocol::SelfUpdateMethod::Daemon,
                blocked: None,
                not_applied_version: None,
            }
        }

        async fn prepare(
            &self,
            _request_id: &str,
            _progress: crate::host_update::Progress,
        ) -> rein_protocol::HostUpdateStage {
            rein_protocol::HostUpdateStage::ReadyToInstall {
                target_version: "9.9.9".into(),
            }
        }

        async fn commit(
            &self,
            _request_id: &str,
            _progress: crate::host_update::Progress,
        ) -> Result<String, crate::host_update::Failure> {
            Ok("9.9.9".into())
        }

        async fn cancel(&self, _request_id: &str) {}
    }

    async fn setup_finished(
        events: &mut broadcast::Receiver<crate::harness_setup::SetupBroadcast>,
    ) -> rein_protocol::HarnessSetupOutcome {
        loop {
            if let rein_protocol::HarnessSetupEvent::Finished { outcome, .. } =
                events.recv().await.expect("setup event").event
            {
                return outcome;
            }
        }
    }

    /// ADR-161: an install from Settings and a harness update share this
    /// machine. The install waits for the running update (two global npm
    /// operations never overlap), both count when rein is asked to restart
    /// without the person's yes, and once a restart goes ahead nothing new
    /// is admitted.
    #[tokio::test]
    async fn vendor_installs_and_updates_share_one_slot_and_close_for_a_restart() {
        use crate::host_update::{HostUpdateService, RestartSignal, RestartWork};
        let (versions, runner, _, mut updates) = two_harnesses();
        let installs = versions.machine_installs();
        let (setup, setup_runner, mut setup_events) =
            crate::harness_setup::tests::setup_sharing(Arc::clone(&installs), false);
        let host = HostUpdateService::new(
            Arc::new(ReadyBackend),
            Arc::new(RestartWork {
                turns: Arc::new(NoTurns),
                installs: Arc::clone(&installs),
                terminals: Arc::new(|| 0),
            }),
            Arc::new(RestartSignal::default()),
        );
        let mut host_events = host.subscribe();
        assert_eq!(host.prepare("r1".into()), None);
        while !matches!(
            host_events.recv().await.expect("host event").state,
            rein_protocol::HostUpdateStage::ReadyToInstall { .. }
        ) {}

        versions
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        setup
            .start_install(
                HarnessKind::ClaudeCode,
                &crate::harness_setup::tests::admin(),
            )
            .await
            .expect("the install is accepted");
        loop {
            if let rein_protocol::HarnessSetupEvent::Output { line, .. } =
                setup_events.recv().await.expect("setup event").event
                && line.starts_with("Waiting for another install or update")
            {
                break;
            }
        }
        assert!(setup_runner.commands().is_empty(), "it waits its turn");
        assert_eq!(installs.in_flight(), 2);

        assert_eq!(
            host.commit("r1".into(), false, false).await,
            Some(rein_protocol::HostUpdateFailure::ActiveTurns {
                count: 2,
                terminals: None
            })
        );

        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut updates).await, (HarnessKind::Codex, true));
        assert_eq!(
            setup_finished(&mut setup_events).await,
            rein_protocol::HarnessSetupOutcome::Done
        );
        assert_eq!(setup_runner.commands().len(), 1);
        until(|| installs.in_flight() == 0).await;

        // Nothing runs now: the restart goes ahead and closes the machine.
        assert_eq!(host.commit("r1".into(), false, false).await, None);
        let refused = versions
            .start_update(HarnessKind::ClaudeCode)
            .await
            .expect_err("no update starts while rein restarts");
        assert_eq!(refused.code, ProtoErrorCode::Conflict);
        assert!(installs.admit().is_err(), "nor any install");
    }

    /// A cancelled install that was waiting for the slot stops counting.
    #[tokio::test]
    async fn a_cancelled_waiting_install_stops_counting() {
        let (versions, runner, _, _updates) = two_harnesses();
        let installs = versions.machine_installs();
        let (setup, setup_runner, mut setup_events) =
            crate::harness_setup::tests::setup_sharing(Arc::clone(&installs), false);
        versions
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        setup
            .start_install(
                HarnessKind::ClaudeCode,
                &crate::harness_setup::tests::admin(),
            )
            .await
            .expect("accepted");
        assert_eq!(installs.in_flight(), 2);
        setup.cancel(HarnessKind::ClaudeCode).expect("cancel");
        assert_eq!(
            setup_finished(&mut setup_events).await,
            rein_protocol::HarnessSetupOutcome::Cancelled
        );
        until(|| installs.in_flight() == 1).await;
        assert!(setup_runner.commands().is_empty());
        runner.gate.add_permits(1);
    }

    /// A restart that does not happen opens the machine again.
    #[test]
    fn a_restart_that_did_not_happen_reopens_the_machine() {
        let installs = MachineInstalls::new();
        let ticket = installs.admit().expect("open");
        assert_eq!(installs.close_for_restart(false), Err(1));
        assert!(installs.admit().is_ok(), "a refused restart closes nothing");
        assert_eq!(installs.close_for_restart(true), Ok(()));
        assert!(installs.admit().is_err());
        drop(ticket);
        installs.reopen();
        assert!(installs.admit().is_ok());
    }

    #[tokio::test]
    async fn a_second_request_for_the_same_harness_joins_the_running_update() {
        let (service, runner, _, mut events) = two_harnesses();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("first update starts");
        until(|| runner.started().len() == 1).await;
        // Another device, or this one after a reconnect, asks again.
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("the second request joins the first");
        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(runner.started().len(), 1, "installed once");
    }

    #[tokio::test]
    async fn a_second_device_starting_another_harness_waits_for_the_running_install() {
        let (service, runner, _, mut events) = two_harnesses();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        service
            .start_update(HarnessKind::ClaudeCode)
            .await
            .expect("claude code is accepted and waits");
        tokio::time::sleep(Duration::from_millis(20)).await;
        // One package-manager install at a time on this machine.
        assert_eq!(runner.started(), vec!["@openai/codex@latest".to_string()]);
        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        until(|| runner.started().len() == 2).await;
        assert!(runner.started()[1].contains("claude-code"));
        runner.gate.add_permits(1);
        assert_eq!(
            next_finish(&mut events).await,
            (HarnessKind::ClaudeCode, true)
        );
    }

    #[tokio::test]
    async fn a_waiting_update_is_refused_when_a_turn_started_meanwhile() {
        let (service, runner, busy, mut events) = two_harnesses();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        service
            .start_update(HarnessKind::ClaudeCode)
            .await
            .expect("claude code waits");
        busy.0.store(true, Ordering::SeqCst);
        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        assert_eq!(
            next_finish(&mut events).await,
            (HarnessKind::ClaudeCode, false)
        );
        assert_eq!(runner.started().len(), 1);
    }

    /// A runner whose installs never end, and that notes when one is dropped.
    struct HangingRunner {
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    struct DropFlag(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl UpdateRunner for HangingRunner {
        async fn run(
            &self,
            _command: &UpdateCommand,
            _on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            let _flag = DropFlag(self.dropped.clone());
            std::future::pending::<()>().await;
            Ok(0)
        }
    }

    #[tokio::test]
    async fn a_hung_install_is_stopped_finished_and_frees_the_machine() {
        let catalog = StaticHarnessCatalog::with(Arc::new(ProbeHarness {
            kind: HarnessKind::Codex,
            install: Some(install("0.168.0")),
        }));
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let service = Arc::new(
            HarnessVersionService::on_disk(
                Arc::new(catalog),
                Arc::new(FixedRegistry(Some("9.9.9"))),
                Arc::new(HangingRunner {
                    dropped: dropped.clone(),
                }),
                Arc::new(Busy(false)),
            )
            .with_install_limits(Duration::from_millis(10), Duration::from_millis(50)),
        );
        let mut events = service.subscribe();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        let mut still_running = false;
        let message = loop {
            match events.recv().await.expect("event") {
                HarnessUpdateEvent::Output { line, .. } if line.contains("still running") => {
                    still_running = true;
                }
                HarnessUpdateEvent::Finished {
                    harness,
                    ok,
                    message,
                    ..
                } => {
                    assert_eq!(harness, HarnessKind::Codex);
                    assert!(!ok);
                    break message;
                }
                _ => {}
            }
        };
        assert!(still_running, "the log said it was still running first");
        assert!(message.contains("did not finish"), "{message}");
        assert!(!service.gate.updating(HarnessKind::Codex));
        // The run was dropped (the real runner kills its tree then), and
        // the slot and the harness are free for the next request.
        assert!(dropped.load(Ordering::SeqCst));
        assert!(service.installs.slot.try_lock().is_ok());
        assert_eq!(service.installs.in_flight(), 0);
        assert!(!service.running.lock().await.contains(&HarnessKind::Codex));
    }

    /// A busy check that waits for the test, then answers `busy`.
    struct GatedBusy {
        calls: std::sync::atomic::AtomicUsize,
        gate: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl TurnBusy for GatedBusy {
        async fn harness_busy(&self, _kind: HarnessKind) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.gate.acquire().await.expect("gate").forget();
            true
        }
    }

    #[tokio::test]
    async fn a_request_never_joins_an_install_that_was_refused() {
        let catalog = StaticHarnessCatalog::with(Arc::new(ProbeHarness {
            kind: HarnessKind::Codex,
            install: Some(install("0.168.0")),
        }));
        let busy = Arc::new(GatedBusy {
            calls: std::sync::atomic::AtomicUsize::new(0),
            gate: tokio::sync::Semaphore::new(0),
        });
        let runner = Arc::new(GatedRunner {
            started: StdMutex::new(Vec::new()),
            gate: tokio::sync::Semaphore::new(0),
        });
        let service = Arc::new(HarnessVersionService::on_disk(
            Arc::new(catalog),
            Arc::new(FixedRegistry(Some("9.9.9"))),
            runner.clone(),
            busy.clone(),
        ));
        // Two devices ask at once; a turn is running on Codex.
        let first = tokio::spawn({
            let service = service.clone();
            async move { service.start_update(HarnessKind::Codex).await }
        });
        until(|| busy.calls.load(Ordering::SeqCst) == 1).await;
        let second = tokio::spawn({
            let service = service.clone();
            async move { service.start_update(HarnessKind::Codex).await }
        });
        // The second is checked too, not acknowledged as joined.
        until(|| busy.calls.load(Ordering::SeqCst) == 2).await;
        busy.gate.add_permits(2);
        let first = first.await.expect("first");
        let second = second.await.expect("second");
        assert_eq!(first.expect_err("refused").code, ProtoErrorCode::Conflict);
        assert_eq!(second.expect_err("refused").code, ProtoErrorCode::Conflict);
        assert!(runner.started().is_empty());
        assert!(service.running.lock().await.is_empty());
    }

    /// One Codex install over a gated runner, with the given limits.
    fn gated_codex(
        busy: Arc<dyn TurnBusy>,
        notice: Duration,
    ) -> (
        Arc<HarnessVersionService>,
        Arc<GatedRunner>,
        broadcast::Receiver<HarnessUpdateEvent>,
    ) {
        let catalog = StaticHarnessCatalog::with(Arc::new(ProbeHarness {
            kind: HarnessKind::Codex,
            install: Some(install("0.168.0")),
        }));
        let runner = Arc::new(GatedRunner {
            started: StdMutex::new(Vec::new()),
            gate: tokio::sync::Semaphore::new(0),
        });
        let service = Arc::new(
            HarnessVersionService::on_disk(
                Arc::new(catalog),
                Arc::new(FixedRegistry(Some("9.9.9"))),
                runner.clone(),
                busy,
            )
            .with_install_limits(notice, Duration::from_secs(60)),
        );
        let events = service.subscribe();
        (service, runner, events)
    }

    /// An install that outlives the notice is not killed partway (t3code
    /// #42171): it holds the machine's slot and finishes as an update.
    #[tokio::test]
    async fn a_slow_install_is_never_stopped_partway() {
        let (service, runner, mut events) =
            gated_codex(Arc::new(Busy(false)), Duration::from_millis(20));
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        let line = tokio::time::timeout(Duration::from_secs(5), async {
            match events.recv().await.expect("event") {
                HarnessUpdateEvent::Output { line, .. } => line,
                HarnessUpdateEvent::Finished { message, .. } => {
                    panic!("the install was ended at the notice: {message}")
                }
            }
        })
        .await
        .expect("a still-running line");
        assert!(line.contains("still running"), "{line}");
        assert!(
            line.contains("leaves it running") && line.contains("stops it only after 1 minute"),
            "the line names the ceiling it is stopped at: {line}"
        );
        // Still installing: the slot and the harness stay taken.
        assert!(service.installs.slot.try_lock().is_err());
        assert_eq!(service.installs.in_flight(), 1);
        assert!(service.gate.updating(HarnessKind::Codex));

        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        assert!(!service.gate.updating(HarnessKind::Codex));
        assert_eq!(service.installs.in_flight(), 0);
    }

    /// The gate is closed for exactly the harness being installed, and only
    /// while its package manager runs (ADR-227).
    #[tokio::test]
    async fn the_update_gate_is_closed_only_while_the_installer_runs() {
        let (service, runner, mut events) =
            gated_codex(Arc::new(Busy(false)), Duration::from_secs(60));
        let gate = service.update_gate();
        assert!(!gate.updating(HarnessKind::Codex));
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("codex starts");
        until(|| runner.started().len() == 1).await;
        assert!(gate.updating(HarnessKind::Codex));
        assert!(!gate.updating(HarnessKind::ClaudeCode));
        assert!(
            !gate
                .wait_until_done(HarnessKind::Codex, Duration::from_millis(20))
                .await
        );
        assert!(
            gate.wait_until_done(HarnessKind::ClaudeCode, Duration::from_millis(20))
                .await,
            "another harness never waits"
        );
        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move {
                gate.wait_until_done(HarnessKind::Codex, Duration::from_secs(10))
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        runner.gate.add_permits(1);
        assert!(
            waiter.await.expect("waiter"),
            "the wait ends with the install"
        );
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        assert!(!gate.updating(HarnessKind::Codex));
    }

    /// Busy from its `from`-th question on.
    struct BusyFrom {
        calls: std::sync::atomic::AtomicUsize,
        from: usize,
    }

    #[async_trait]
    impl TurnBusy for BusyFrom {
        async fn harness_busy(&self, _kind: HarnessKind) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst) >= self.from
        }
    }

    /// A turn that started after the update took the slot, but before the
    /// gate closed, is seen by the check made after closing it: the update is
    /// refused and the gate opens again.
    #[tokio::test]
    async fn a_turn_that_starts_as_the_gate_closes_refuses_the_update() {
        // Asked when the request arrives, when the slot is taken, and once
        // the gate is closed: the turn starts between the last two.
        let busy = Arc::new(BusyFrom {
            calls: std::sync::atomic::AtomicUsize::new(0),
            from: 2,
        });
        let (service, runner, mut events) = gated_codex(busy.clone(), Duration::from_secs(60));
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let reason = loop {
            if let HarnessUpdateEvent::Finished { ok, reason, .. } =
                events.recv().await.expect("event")
            {
                assert!(!ok);
                break reason;
            }
        };
        assert_eq!(reason, Some(HarnessUpdateReason::TurnRunning));
        assert!(runner.started().is_empty(), "nothing was installed");
        assert_eq!(busy.calls.load(Ordering::SeqCst), 3);
        assert!(!service.update_gate().updating(HarnessKind::Codex));
    }

    /// A session launch still in flight (its turn may already be settled by
    /// a Stop) refuses the update: the CLI is not replaced under a process
    /// that is about to start (ADR-227, Astra P0 WP52 r1). Once the launch
    /// has ended, the update runs.
    #[tokio::test]
    async fn an_update_waits_out_no_launch_and_is_refused_during_one() {
        let (service, runner, mut events) =
            gated_codex(Arc::new(Busy(false)), Duration::from_secs(60));
        let launch = service
            .update_gate()
            .try_launch(HarnessKind::Codex)
            .expect("nothing is updating yet");
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, _, reason, message) = finished_with(&mut events).await;
        assert!(!ok);
        assert_eq!(reason, Some(HarnessUpdateReason::TurnRunning), "{message}");
        assert!(message.contains("starting a session"), "{message}");
        assert!(runner.started().is_empty(), "nothing was installed");
        assert!(!service.update_gate().updating(HarnessKind::Codex));

        // A launch of another harness does not hold this one.
        let other = service
            .update_gate()
            .try_launch(HarnessKind::ClaudeCode)
            .expect("claude");
        drop(launch);
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        until(|| runner.started().len() == 1).await;
        // While it installs, no launch of Codex is granted.
        assert!(
            service
                .update_gate()
                .try_launch(HarnessKind::Codex)
                .is_none()
        );
        runner.gate.add_permits(1);
        assert_eq!(next_finish(&mut events).await, (HarnessKind::Codex, true));
        assert!(
            service
                .update_gate()
                .try_launch(HarnessKind::Codex)
                .is_some()
        );
        drop(other);
    }

    /// Found once by [`a_start_detection`].
    static START_DETECTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// A session start's look for a CLI, counted: it finds this test binary.
    fn a_start_detection(_budget: Duration) -> rein_harness::versions::Probed {
        START_DETECTS.fetch_add(1, Ordering::SeqCst);
        rein_harness::versions::Probed::plain(rein_harness::Detection::Installed(HarnessInstall {
            path: std::env::current_exe().expect("this test binary"),
            version: "1.0.0".into(),
        }))
    }

    /// A session that waited for an update reads the CLI again when the gate
    /// opens, not the install a start remembered before the update (Opus P2
    /// WP52 r1): the remembered one is forgotten before anyone is woken.
    #[tokio::test]
    async fn the_gate_opens_only_after_start_detections_are_forgotten() {
        // A kind no other test starts sessions of through detection.
        let kind = HarnessKind::Antigravity;
        rein_harness::versions::detect_for_start(kind, None, a_start_detection)
            .await
            .expect("found");
        let gate = UpdateGate::new();
        let updating = gate.close(kind);
        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move {
                assert!(gate.wait_until_done(kind, Duration::from_secs(10)).await);
                let before = START_DETECTS.load(Ordering::SeqCst);
                rein_harness::versions::detect_for_start(kind, None, a_start_detection)
                    .await
                    .expect("found");
                START_DETECTS.load(Ordering::SeqCst) - before
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(updating);
        assert_eq!(
            waiter.await.expect("waiter"),
            1,
            "the first start after the update asks the CLI again"
        );
    }

    /// Panics inside its run.
    struct PanickingRunner;

    #[async_trait]
    impl UpdateRunner for PanickingRunner {
        async fn run(
            &self,
            _command: &UpdateCommand,
            _on_line: &(dyn Fn(UpdateLine) + Send + Sync),
        ) -> Result<i32, String> {
            panic!("the runner broke");
        }
    }

    /// A panic inside an update still ends it: its `finished` is sent, the
    /// harness leaves `running` and the gate opens, so a later request
    /// starts a new update instead of joining a dead one.
    #[tokio::test]
    async fn a_panicking_update_still_finishes_and_frees_the_harness() {
        let service = Arc::new(HarnessVersionService::on_disk(
            Arc::new(StaticHarnessCatalog::with(Arc::new(ProbeHarness {
                kind: HarnessKind::Codex,
                install: Some(install("0.168.0")),
            }))),
            Arc::new(FixedRegistry(Some("9.9.9"))),
            Arc::new(PanickingRunner),
            Arc::new(Busy(false)),
        ));
        let mut events = service.subscribe();
        service
            .start_update(HarnessKind::Codex)
            .await
            .expect("accepted");
        let (ok, outcome, _, message) = finished_with(&mut events).await;
        assert!(!ok);
        assert_eq!(outcome, Some(HarnessUpdateOutcome::Failed));
        assert!(message.contains("internal error"), "{message}");
        until(|| service.installs.in_flight() == 0).await;
        assert!(service.running.lock().await.is_empty());
        assert!(!service.update_gate().updating(HarnessKind::Codex));
    }

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(span(Duration::from_secs(15 * 60)), "15 minutes");
        assert_eq!(span(Duration::from_secs(60)), "1 minute");
        assert_eq!(span(Duration::from_millis(10)), "1 minute");
        assert_eq!(span(Duration::from_secs(60 * 60)), "1 hour");
        assert_eq!(span(INSTALL_CEILING), "2 hours");
        assert_eq!(span(Duration::from_secs(90 * 60)), "90 minutes");
        let line = still_running(HarnessKind::Codex, INSTALL_NOTICE_AFTER, INSTALL_CEILING);
        assert!(line.contains("after 15 minutes"), "{line}");
        assert!(line.contains("stops it only after 2 hours"), "{line}");
    }

    #[test]
    fn the_wait_notice_is_told_apart_from_failures() {
        for kind in [HarnessKind::ClaudeCode, HarnessKind::Codex] {
            assert!(is_update_wait_notice(&update_wait_notice(kind)));
            let (failure, _) = update_wait_failed(kind);
            assert!(!is_update_wait_notice(&failure));
        }
        assert!(!is_update_wait_notice(
            " is being updated on this computer. This turn starts once the update finishes."
        ));
        assert!(!is_update_wait_notice("Codex could not be updated"));
    }
}
