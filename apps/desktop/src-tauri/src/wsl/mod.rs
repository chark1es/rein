//! WSL management for the Windows desktop shell (ADR-179).
//!
//! Owns:
//! - Bounded WSL detection and distribution listing (`parse`, `runner`)
//! - Per-distribution stable loopback port allocation (`store`), never falling
//!   back to an occupied port
//! - Distro-side listener identity verification before disclosing any token
//! - One-click headless `reind` installation into every WSL distribution using
//!   the canonical `install.sh` (plus a dev-only local binary override)
//! - Process supervision with bounded backoff and coordinated Linux shutdown
//!   for non-systemd distributions, plus keepalive sessions for systemd distros
//! - "Use WSL only" mode (like T3 Code's `wslOnly`), starting an installed
//!   daemon immediately without blocking on downloads/upgrades at launch, with
//!   clean fallback to the Windows sidecar and a one-line notice when WSL is
//!   unavailable
//! - Windows-to-WSL path translation (`paths`, `wslpath -u`)

#[cfg(windows)]
mod bridge;
pub mod parse;
pub mod paths;
pub mod runner;
pub mod scripts;
pub mod store;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::daemon::{DaemonEndpoint, EndpointKind};
use crate::diagnostics;
use crate::platform;
use crate::takeover::LegacyIdle;

use self::parse::{WslDistroInfo, default_computer_name, is_version_older};
use self::runner::{
    CONFIGURE_TIMEOUT, FAST_PROBE_TIMEOUT, HealthInfo, INSTALL_TIMEOUT, LOGIN_PATH_TIMEOUT,
    PROBE_TIMEOUT, ProofOutcome, SystemWslRunner, WslRunner, sha256_hex,
};
use self::scripts::{
    DistroProbe, OwnedProcess, ServiceState, build_configure_script,
    build_install_local_binary_script, build_install_via_install_sh, build_login_path_script,
    build_minimal_identity_probe_script, build_probe_script, build_stop_daemon_script,
    build_systemd_commit_script, checked_probe, parse_login_path_output,
};
use self::store::{
    FILE_NAME, WslConfig, WslFallbackNotice, allocate_port, load_from, reallocate_port,
    resolve_wsl_only_target, save_to,
};

/// Tauri event emitted whenever WSL status changes (install progress, updates,
/// fallback notices, WSL-only changes).
pub const EVENT_WSL_STATE: &str = "rein://wsl-state";

/// Tauri event emitted when the native OS drops files/folders onto the main
/// window (gives Add project real Windows paths even on Files-only folder drops).
pub const EVENT_NATIVE_DROP: &str = "rein://native-drop";

/// How long to wait for a newly started WSL daemon to answer `/healthz`.
const WSL_START_TIMEOUT: Duration = Duration::from_secs(20);
const WSL_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// How long to wait for an old daemon to release its port during coordinated stop.
const WSL_STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
/// Interval between background supervisor ticks.
const SUPERVISOR_TICK: Duration = Duration::from_secs(5);
const UPGRADE_TICKS: u32 = 12;
/// Maximum capped delay between consecutive automatic supervisor restarts
/// (never gives up forever; e.g. recovers after `wsl --update`).
const MAX_SUPERVISOR_BACKOFF_SECS: u64 = 30;
/// How long a daemon must stay continuously healthy before its restart backoff
/// resets (short-lived flapping starts keep accumulating backoff).
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(30);

/// Lifecycle state of `reind` inside one WSL distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DistroInstallState {
    NotInstalled,
    Installing,
    Running,
    Stopped,
    UpdateAvailable,
    Failed,
}

/// Whether an operation should only start an existing compatible daemon or also
/// download/upgrade to `desktop_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallPolicy {
    /// Used on WSL-only startup and background supervision: never blocks on a
    /// download or interrupts an existing compatible daemon; installs only when
    /// `reind` is completely missing.
    StartOnly,
    /// Used on explicit install/update: downloads
    /// the matching `desktop_version` (checking that a running daemon is idle
    /// before restarting it).
    InstallOrUpgrade,
    /// Requires a fresh idle report from the daemon inside WSL.
    BackgroundUpgrade,
    /// Explicit second action on a staged pre-proof daemon only.
    ConfirmLegacyRestart,
}

/// Live status of one WSL distribution, sent to the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistroStatus {
    pub name: String,
    pub is_default: bool,
    pub running: bool,
    /// True iff the loopback listener is currently verified as THIS distro's
    /// `reind` (independent of whether `state` is `running` or
    /// `update_available`).
    pub verified: bool,
    pub wsl_version: u8,
    pub state: DistroInstallState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub systemd: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal_id: Option<String>,
}

/// Freshly verified loopback connection target returned by
/// `wsl_connect_endpoint` right before every initial WebSocket connect and
/// every automatic redial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WslVerifiedEndpoint {
    #[serde(skip)]
    owner: OwnedProcess,
    pub distro: String,
    pub port: u16,
    pub ws_url: String,
    pub token: String,
    pub journal_id: String,
}

/// One OS-dropped file or directory delivered over `rein://native-drop`,
/// carrying `is_dir` from the OS filesystem so the composer distinguishes
/// typeless Explorer folders from genuine 0-byte empty files.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeDropEntry {
    pub path: String,
    pub is_dir: bool,
    pub x: f64,
    pub y: f64,
}

/// Snapshot returned by `wsl_*` commands and emitted on `rein://wsl-state`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WslStatusSnapshot {
    pub available: bool,
    pub discovery_failed: bool,
    pub wsl_only: bool,
    pub wsl_only_distro: Option<String>,
    pub active_primary_distro: Option<String>,
    pub restart_required: bool,
    pub fallback_notice: Option<WslFallbackNotice>,
    pub desktop_version: String,
    pub distros: Vec<WslDistroStatus>,
}

/// Capped exponential backoff state for supervised restarts.
///
/// Preserves restart history across short-lived starts until the daemon stays
/// continuously healthy for [`BACKOFF_RESET_AFTER`] (or an explicit manual
/// Retry resets it), and caps the delay at [`MAX_SUPERVISOR_BACKOFF_SECS`]
/// instead of giving up permanently.
#[derive(Clone, Debug, Default)]
struct RestartBackoff {
    attempts: u32,
    next_retry_at: Option<Instant>,
    healthy_since: Option<Instant>,
}

impl RestartBackoff {
    fn can_attempt(&self, now: Instant) -> bool {
        self.next_retry_at.is_none_or(|at| now >= at)
    }

    fn record_attempt(&mut self, now: Instant) {
        self.attempts = self.attempts.saturating_add(1);
        let secs = (1_u64 << self.attempts.min(5)).min(MAX_SUPERVISOR_BACKOFF_SECS);
        self.next_retry_at = Some(now + Duration::from_secs(secs));
        self.healthy_since = None;
    }

    fn note_healthy(&mut self, now: Instant) {
        match self.healthy_since {
            Some(since) if now.duration_since(since) >= BACKOFF_RESET_AFTER => {
                self.attempts = 0;
                self.next_retry_at = None;
            }
            None => self.healthy_since = Some(now),
            _ => {}
        }
    }

    fn note_unhealthy(&mut self) {
        self.healthy_since = None;
    }

    fn reset(&mut self) {
        self.attempts = 0;
        self.next_retry_at = None;
        self.healthy_since = None;
    }
}

/// Runtime state for one distribution in memory.
#[derive(Clone, Debug, Default)]
struct DistroRuntime {
    installing: bool,
    error: Option<String>,
    probe: Option<DistroProbe>,
    health: Option<HealthInfo>,
    legacy_idle: LegacyIdle,
    /// Exact Linux process identity owned by rein for fail-closed shutdown.
    owned_process: Option<OwnedProcess>,
    recheck_owner: bool,
    dial_missed: bool,
    /// True only when Windows loopback verified THIS distro's `reind` (via
    /// HMAC `/loopback-proof`, or legacy `/healthz` + `/proc` owner fallback on
    /// HTTP 404) AND both token and journal id are non-empty.
    verified_healthy: bool,
    backoff: RestartBackoff,
}

impl DistroRuntime {
    // Proofs between upgrade polls can interrupt a quiet period, but only
    // full health reports include terminals and can advance it.
    fn note_activity(&mut self, health: Option<&HealthInfo>) {
        if !health.is_some_and(|h| h.counts_idle() && h.restart_idle.is_none()) {
            self.legacy_idle = LegacyIdle::default();
        }
    }

    fn may_upgrade(&mut self, health: Option<&HealthInfo>, now: Instant) -> bool {
        self.note_activity(health);
        let Some(h) = health else {
            return false;
        };
        h.is_idle()
            || (h.restart_idle.is_none()
                && h.counts_idle()
                && self.legacy_idle.observe(
                    now,
                    SUPERVISOR_TICK * UPGRADE_TICKS,
                    &h.version,
                    h.uptime_ms,
                ))
    }
}

struct Inner {
    available: bool,
    discovery: RestartBackoff,
    seen_wsl: bool,
    config: WslConfig,
    /// The distro serving as the desktop's primary daemon in this session, if
    /// WSL-only mode succeeded at launch.
    active_primary_distro: Option<String>,
    /// True once the user toggled `wsl_only` or changed `wsl_only_distro` so it
    /// differs from the daemon currently serving this session.
    restart_required: bool,
    /// Set when WSL-only was requested at launch but fell back to Windows.
    fallback_notice: Option<WslFallbackNotice>,
    /// Last discovered user distributions from `wsl.exe -l -v`.
    discovered: Vec<WslDistroInfo>,
    /// Per-distro runtime status.
    runtime: BTreeMap<String, DistroRuntime>,
    /// Supervised `wsl.exe ... reind serve` children for non-systemd distros.
    supervised: BTreeMap<String, Child>,
    /// Lightweight keepalive `wsl.exe` sessions for systemd distros so WSL does
    /// not idle-terminate the distribution while the desktop runs.
    keepalives: BTreeMap<String, Child>,
}

impl Inner {
    fn discovery_unavailable(&mut self, available: Option<bool>, now: Instant) {
        self.seen_wsl |= available == Some(true);
        self.available = false;
        self.discovered.clear();
        if available == Some(false) {
            self.discovery.reset();
        } else {
            self.discovery.record_attempt(now);
        }
    }
}

#[derive(PartialEq, Eq)]
enum HealthFailure {
    Unreachable,
    Invalid,
}

/// Verify a health observation for a known distro process. A legacy response
/// may establish liveness but is never sufficient to authorize a restart.
fn resolve_verified_health(
    runner: &dyn WslRunner,
    port: u16,
    probe: &DistroProbe,
) -> Result<HealthInfo, HealthFailure> {
    let token = probe
        .token
        .as_deref()
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .ok_or(HealthFailure::Invalid)?;
    let journal = probe
        .journal_id
        .as_deref()
        .map(str::trim)
        .filter(|jid| !jid.is_empty())
        .ok_or(HealthFailure::Invalid)?;
    probe.owned_process(port).ok_or(HealthFailure::Invalid)?;
    match runner.verify_loopback_proof(port, token, journal) {
        ProofOutcome::Verified(health) => Ok(health),
        // Legacy fallback only when `/loopback-proof` returned HTTP 404.
        ProofOutcome::Unsupported => {
            let mut health = runner
                .probe_port_health(port)
                .ok_or(HealthFailure::Unreachable)?;
            // The legacy /healthz response is useful for liveness only.
            // A shadow listener cannot authorize interrupting real work.
            health.running_installs = None;
            Ok(health)
        }
        // Any failed proof (e.g. Windows process shadowing the same port in
        // NAT mode) MUST fail closed even when Linux `listening_pid` is set!
        ProofOutcome::Failed => Err(HealthFailure::Invalid),
        ProofOutcome::Unreachable => Err(HealthFailure::Unreachable),
    }
}

fn confirmed_health(runner: &dyn WslRunner, port: u16, probe: &DistroProbe) -> Option<HealthInfo> {
    let check = || resolve_verified_health(runner, port, probe);
    match check() {
        Err(HealthFailure::Unreachable) => check().ok(),
        result => result.ok(),
    }
}

const SERVICE_UNKNOWN: &str = "wsl_service_unknown";
const SERVICE_MIGRATION: &str = "wsl_service_migration";
const MISSING_BASH: &str = "wsl_bridge_Bash_required";
const BRIDGE_ERROR: &str = "wsl_bridge_failed";
const BRIDGE_TIMEOUT: &str = "wsl_bridge_timeout";
const LEGACY_UPGRADE: &str = "wsl_legacy_upgrade";
const LEGACY_RESTART: &str = "wsl_confirm_legacy_restart";
/// A start that began before the supervised daemons were stopped (the app
/// quits, or an update install begins) and would have spawned after it.
const SUPERVISION_STOPPED: &str =
    "rein stopped its WSL daemons while this one was starting; it was not started";

/// Injectable WSL manager (tested directly with a fake [`WslRunner`]).
pub struct WslManager {
    runner: Arc<dyn WslRunner>,
    config_path: PathBuf,
    desktop_version: String,
    windows_host: String,
    signed_release: bool,
    /// Why the administrator's policy keeps this app from putting reind in a
    /// distribution, if it does. One that is already there still starts.
    install_refusal: Option<String>,
    stopping: AtomicBool,
    /// Goes up when supervision resumes after a stop, so a supervisor loop
    /// from before the stop ends instead of running beside the new one.
    supervisor_generation: AtomicU64,
    inner: Mutex<Inner>,
}

impl WslManager {
    pub fn new(
        runner: Arc<dyn WslRunner>,
        config_path: PathBuf,
        desktop_version: String,
        windows_host: String,
        signed_release: bool,
    ) -> Self {
        let config = load_from(&config_path);
        let available = runner.is_available() == Some(true);
        Self {
            runner,
            config_path,
            desktop_version,
            windows_host,
            signed_release,
            install_refusal: None,
            stopping: AtomicBool::new(false),
            supervisor_generation: AtomicU64::new(0),
            inner: Mutex::new(Inner {
                available,
                discovery: RestartBackoff::default(),
                seen_wsl: available || !config.distros.is_empty(),
                config,
                active_primary_distro: None,
                restart_required: false,
                fallback_notice: None,
                discovered: Vec::new(),
                runtime: BTreeMap::new(),
                supervised: BTreeMap::new(),
                keepalives: BTreeMap::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn persist(&self, config: &WslConfig) -> Result<(), String> {
        save_to(&self.config_path, config)
    }

    /// Re-lists distributions and updates non-intrusive status (never boots a
    /// stopped distribution that rein does not manage, and never trusts an
    /// unverified listener on a persisted port).
    pub fn refresh(&self) -> WslStatusSnapshot {
        self.refresh_at(Instant::now())
    }

    fn refresh_at(&self, now: Instant) -> WslStatusSnapshot {
        let available = self.runner.is_available();
        let discovered = (available == Some(true))
            .then(|| self.runner.list_distros())
            .transpose();
        let discovered = match discovered {
            Ok(Some(list)) => list,
            failure => {
                if let Err(error) = failure {
                    diagnostics::warn(&format!("could not list WSL distributions: {error}"));
                }
                let mut inner = self.lock();
                inner.discovery_unavailable(available, now);
                return self.build_snapshot(&inner);
            }
        };

        // Decide which distros to probe without booting stopped unknown distros.
        let to_probe: Vec<(WslDistroInfo, Option<u16>)> = {
            let mut inner = self.lock();
            inner.seen_wsl = true;
            inner.discovery.reset();
            inner.available = true;
            inner.discovered = discovered.clone();
            discovered
                .iter()
                .map(|d| {
                    let managed = inner.config.distros.get(&d.name);
                    let port = managed.map(|m| m.port).filter(|p| *p > 0);
                    (d.clone(), port)
                })
                .collect()
        };

        let mut results = Vec::new();
        for (distro, port) in to_probe {
            // Only shell into distros that are already running so refresh never
            // boots a user's stopped distribution. Notice we do NOT boot a
            // stopped distro just because an unrelated process answers on its
            // saved port!
            let probe = if distro.running {
                self.probe_distro_with_retry(&distro.name, port).ok()
            } else {
                None
            };
            let (health, error) = match (port, probe.as_ref()) {
                (Some(_), Some(pr)) if pr.missing_bash => (None, Some(MISSING_BASH)),
                (Some(p), Some(pr)) => {
                    let health = confirmed_health(self.runner.as_ref(), p, pr);
                    if let (Some(health), Some(owner)) = (health, pr.owned_process(p)) {
                        let check = || self.bridge_health(&distro.name, &owner);
                        match check().or_else(|_| check()) {
                            Ok(local) => {
                                if let Some(rt) = self.lock().runtime.get_mut(&distro.name) {
                                    rt.note_activity(Some(&local));
                                }
                                (Some(health), None)
                            }
                            Err(error) => (None, Some(error)),
                        }
                    } else {
                        (None, None)
                    }
                }
                _ => (None, None),
            };
            results.push((distro.name, health, probe, port, error));
        }

        let now = Instant::now();
        let mut inner = self.lock();
        let mut config_dirty = false;
        for (name, health, probe, port, bridge_error) in results {
            let verified = health.is_some();
            if inner.runtime.get(&name).is_some_and(|r| r.installing)
                || inner
                    .config
                    .distros
                    .get(&name)
                    .map(|m| m.port)
                    .filter(|p| *p > 0)
                    != port
            {
                continue;
            }
            let serving_version = health
                .as_ref()
                .filter(|_| verified)
                .map(|h| h.version.clone())
                .or_else(|| probe.as_ref().and_then(|p| p.reind_version.clone()));
            if let Some(version) = serving_version.as_ref() {
                if let Some(managed) = inner.config.distros.get_mut(&name) {
                    if managed.version.as_deref() != Some(version.as_str()) {
                        managed.version = Some(version.clone());
                        config_dirty = true;
                    }
                }
            }
            let rt = inner.runtime.entry(name).or_default();
            if let Some(error) = bridge_error {
                rt.error = Some(error.into());
            } else if matches!(
                rt.error.as_deref(),
                Some(BRIDGE_ERROR | MISSING_BASH | BRIDGE_TIMEOUT)
            ) && probe.is_some()
            {
                rt.error = None;
            }
            rt.note_activity(health.as_ref());
            rt.health = health;
            rt.verified_healthy = verified;
            if verified {
                rt.dial_missed = false;
                rt.recheck_owner = false;
                rt.backoff.note_healthy(now);
            } else {
                rt.backoff.note_unhealthy();
            }
            if let Some(probe) = probe {
                if let Some(p) = port {
                    if let Some(owned) = probe.owned_process(p) {
                        if rt.owned_process.as_ref() != Some(&owned) {
                            rt.legacy_idle = LegacyIdle::default();
                        }
                        rt.owned_process = Some(owned);
                    }
                }
                rt.probe = Some(probe);
            }
        }
        if config_dirty {
            let cfg = inner.config.clone();
            let _ = self.persist(&cfg);
        }
        self.build_snapshot(&inner)
    }

    /// Current snapshot without spawning external processes.
    pub fn snapshot(&self) -> WslStatusSnapshot {
        let inner = self.lock();
        self.build_snapshot(&inner)
    }

    fn build_snapshot(&self, inner: &Inner) -> WslStatusSnapshot {
        let distros = inner
            .discovered
            .iter()
            .map(|info| self.distro_status(inner, info))
            .collect();
        WslStatusSnapshot {
            available: inner.available,
            discovery_failed: inner.seen_wsl && inner.discovery.attempts > 0,
            wsl_only: inner.config.wsl_only,
            wsl_only_distro: inner.config.wsl_only_distro.clone(),
            active_primary_distro: inner.active_primary_distro.clone(),
            restart_required: inner.restart_required,
            fallback_notice: inner.fallback_notice.clone(),
            desktop_version: self.desktop_version.clone(),
            distros,
        }
    }

    fn distro_status(&self, inner: &Inner, info: &WslDistroInfo) -> WslDistroStatus {
        let managed = inner.config.distros.get(&info.name);
        let rt = inner.runtime.get(&info.name);
        let probe = rt.and_then(|r| r.probe.as_ref());
        let health = rt.and_then(|r| r.health.as_ref());
        let port = managed.map(|m| m.port).filter(|p| *p > 0);
        let verified_healthy = rt.is_some_and(|r| r.verified_healthy);
        // Prefer the verified serving daemon's reported version over the on-disk
        // binary so we never misreport a running old daemon as upgraded.
        let installed_version = if verified_healthy {
            health
                .map(|h| h.version.clone())
                .or_else(|| probe.and_then(|p| p.reind_version.clone()))
                .or_else(|| managed.and_then(|m| m.version.clone()))
        } else {
            probe
                .and_then(|p| p.reind_version.clone())
                .or_else(|| managed.and_then(|m| m.version.clone()))
        };
        let is_installed = probe.and_then(|p| p.reind_path.as_ref()).is_some()
            || managed.is_some_and(|m| m.installed);
        let installing = rt.is_some_and(|r| r.installing);
        let error = rt.and_then(|r| r.error.clone());
        let update_available = installed_version
            .as_deref()
            .is_some_and(|v| is_version_older(v, &self.desktop_version));

        let state = if installing {
            DistroInstallState::Installing
        } else if error.is_some() && !verified_healthy {
            DistroInstallState::Failed
        } else if !is_installed {
            DistroInstallState::NotInstalled
        } else if update_available {
            DistroInstallState::UpdateAvailable
        } else if verified_healthy {
            DistroInstallState::Running
        } else {
            DistroInstallState::Stopped
        };

        let token_opt = probe
            .and_then(|p| p.token.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let journal_opt = probe
            .and_then(|p| p.journal_id.as_deref())
            .map(str::trim)
            .filter(|j| !j.is_empty())
            .map(str::to_owned);

        // Fail closed (ADR-179): never disclose ws_url or token unless the
        // listener was verified to belong to this distro AND both token and
        // journal_id are non-empty.
        let (ws_url, token) = if verified_healthy {
            match (port, token_opt, journal_opt.as_ref()) {
                (Some(p), Some(_), Some(journal)) => {
                    // The UI uses this opaque handle for machine reconciliation. The
                    // daemon bearer stays in the shell, including during primary boot.
                    (
                        Some(format!("ws://127.0.0.1:{p}/ws")),
                        Some(format!("wsl:{}:{journal}", info.name)),
                    )
                }
                _ => (None, None),
            }
        } else {
            (None, None)
        };

        WslDistroStatus {
            name: info.name.clone(),
            is_default: info.is_default,
            running: info.running || verified_healthy,
            verified: verified_healthy,
            wsl_version: info.wsl_version,
            state,
            installed_version,
            port,
            systemd: probe.is_some_and(|p| p.systemd),
            error,
            ws_url,
            token,
            journal_id: journal_opt,
        }
    }

    fn probe_distro(
        &self,
        distro: &str,
        expected_port: Option<u16>,
    ) -> Result<DistroProbe, String> {
        let output =
            self.runner
                .run_script(distro, &build_probe_script(expected_port), PROBE_TIMEOUT)?;
        if !output.success() {
            return Err(output.failure_reason());
        }
        checked_probe(&output.stdout)
    }

    /// Probes a distribution and, if the full identity probe fails or times
    /// out, retries once with a minimal bounded identity probe (no systemd, no
    /// login profile) before failing closed so an inconclusive probe is NEVER
    /// mistaken for an absent binary.
    fn probe_distro_with_retry(
        &self,
        distro: &str,
        expected_port: Option<u16>,
    ) -> Result<DistroProbe, String> {
        match self.probe_distro(distro, expected_port) {
            Ok(probe) => Ok(probe),
            Err(first_err) => {
                let retry = self.runner.run_script(
                    distro,
                    &build_minimal_identity_probe_script(expected_port),
                    FAST_PROBE_TIMEOUT,
                );
                match retry {
                    Ok(out) if out.success() => checked_probe(&out.stdout),
                    Ok(out) => Err(format!(
                        "could not probe WSL distribution {distro} (retry failed: {})",
                        out.failure_reason()
                    )),
                    Err(err) => Err(format!(
                        "could not probe WSL distribution {distro} ({first_err}; retry: {err})"
                    )),
                }
            }
        }
    }

    fn bridge_health(
        &self,
        distro: &str,
        owner: &OwnedProcess,
    ) -> Result<HealthInfo, &'static str> {
        let output = self
            .runner
            .run_script(
                distro,
                &scripts::build_bridge_health_script(owner),
                FAST_PROBE_TIMEOUT,
            )
            .map_err(|_| BRIDGE_ERROR)?;
        if output.timed_out {
            return Err(BRIDGE_TIMEOUT);
        }
        if !output.success() {
            return Err(BRIDGE_ERROR);
        }
        runner::parse_healthz_response(&output.stdout).ok_or(BRIDGE_ERROR)
    }

    /// Captures the distro's login-shell `PATH` only right before configuring
    /// or spawning `reind` (never on steady-state probes or healthy supervisor
    /// ticks).
    fn capture_login_path(&self, distro: &str) -> Option<String> {
        let out = self
            .runner
            .run_script(distro, &build_login_path_script(), LOGIN_PATH_TIMEOUT)
            .ok()?;
        if !out.success() {
            return None;
        }
        parse_login_path_output(&out.stdout)
    }

    /// Installs (or updates/starts) `reind` in one distribution. Idempotent: if
    /// `reind` is already at `desktop_version` (or newer) and verified running
    /// on its assigned port, nothing is downloaded or restarted.
    pub fn install_distro(
        &self,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslDistroStatus, String> {
        self.lock()
            .runtime
            .entry(distro.to_owned())
            .or_default()
            .backoff
            .reset();
        self.apply_distro(
            self.generation(),
            distro,
            InstallPolicy::InstallOrUpgrade,
            on_change,
        )
    }

    /// Starts an already-installed compatible `reind` inside `distro` without
    /// downloading or upgrading it (installs synchronously only when `reind` is
    /// missing). Used by WSL-only startup and background supervision so a
    /// desktop update or offline boot never blocks startup or interrupts turns.
    pub fn start_distro(
        &self,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslDistroStatus, String> {
        self.start_distro_in(self.generation(), distro, on_change)
    }

    /// [`WslManager::start_distro`] for a supervisor pass started in
    /// `generation`: nothing starts once supervision stopped or restarted
    /// since.
    fn start_distro_in(
        &self,
        generation: u64,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslDistroStatus, String> {
        self.apply_distro(generation, distro, InstallPolicy::StartOnly, on_change)
    }

    /// Installs, updates or starts `distro`. `generation` is the supervision
    /// generation the request started in: a stop (quit, update install) or a
    /// later restart of supervision closes it to new child processes.
    fn apply_distro(
        &self,
        generation: u64,
        distro: &str,
        policy: InstallPolicy,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslDistroStatus, String> {
        // Ensure we have an up-to-date distro list and allocate a port BEFORE
        // marking `installing = true`, routing allocation failures through the
        // normal `Failed` state so the row can never stick on "Installing".
        let port = {
            let mut inner = self.lock();
            if inner.discovered.is_empty() && inner.available {
                if let Ok(list) = self.runner.list_distros() {
                    inner.discovered = list;
                }
            }
            if inner.runtime.get(distro).is_some_and(|rt| rt.installing) {
                return Err(format!(
                    "WSL distribution {distro} is already being configured"
                ));
            }
            let allocated =
                allocate_port(&mut inner.config, distro, |p| self.runner.is_port_free(p));
            match allocated {
                Some(port) => {
                    let rt = inner.runtime.entry(distro.to_owned()).or_default();
                    rt.installing = true;
                    rt.error = None;
                    let snap = self.build_snapshot(&inner);
                    drop(inner);
                    on_change(&snap);
                    port
                }
                None => {
                    let reason = "no loopback port available for WSL distribution".to_owned();
                    let rt = inner.runtime.entry(distro.to_owned()).or_default();
                    rt.installing = false;
                    rt.error = Some(reason.clone());
                    let snap = self.build_snapshot(&inner);
                    drop(inner);
                    on_change(&snap);
                    return Err(reason);
                }
            }
        };

        let outcome = self
            .apply_distro_inner(generation, distro, port, policy)
            .and_then(|result| {
                let (port, probe, _) = &result;
                self.bridge_health(distro, &probe.owned_process(*port).ok_or(BRIDGE_ERROR)?)?;
                Ok(result)
            });

        let snap = {
            let mut inner = self.lock();
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.installing = false;
            rt.legacy_idle = LegacyIdle::default();
            match &outcome {
                Ok((final_port, probe, health)) => {
                    rt.error = None;
                    rt.verified_healthy = true;
                    rt.dial_missed = false;
                    rt.recheck_owner = false;
                    rt.health = Some(health.clone());
                    rt.owned_process = probe.owned_process(*final_port);
                    rt.probe = Some(probe.clone());
                    rt.backoff.note_healthy(Instant::now());
                    let managed = inner.config.distros.entry(distro.to_owned()).or_default();
                    managed.port = *final_port;
                    managed.installed = true;
                    managed.desktop_supervised = !probe.systemd;
                    managed.version = Some(health.version.clone());
                    let cfg = inner.config.clone();
                    let _ = self.persist(&cfg);
                }
                Err(reason) => {
                    if reason == MISSING_BASH {
                        rt.verified_healthy = false;
                        rt.health = None;
                    }
                    rt.error = Some(reason.clone());
                }
            }
            self.build_snapshot(&inner)
        };
        on_change(&snap);

        match outcome {
            Ok(_) => snap
                .distros
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(distro))
                .ok_or_else(|| format!("WSL distribution {distro} is no longer listed")),
            Err(reason) => Err(reason),
        }
    }

    fn check_idle(
        &self,
        distro: &str,
        port: u16,
        probe: &DistroProbe,
        owner: &OwnedProcess,
        policy: InstallPolicy,
    ) -> Result<(), String> {
        // The socket inside the distro must have been accepted by this exact
        // process. In particular, the Windows sidecar can shadow port 47800.
        let local = self.bridge_health(distro, owner)?;
        let h = if owner.port == port {
            resolve_verified_health(self.runner.as_ref(), port, probe)
                .map_err(|_| SERVICE_UNKNOWN)?
        } else {
            local.clone()
        };
        // A pre-proof daemon has no install count. Only the per-row
        // confirmation can cover that missing count. The accepted socket
        // must still report zero turns, even after confirmation.
        let turns = h.active_turns.max(local.active_turns);
        let installs = h.running_installs.max(local.running_installs).unwrap_or(0);
        // Only its tab's X ends a terminal (ADR-258). The proof has no count,
        // the daemon's own health report does.
        let terminals = h.open_terminals.max(local.open_terminals).unwrap_or(0);
        if turns > 0 || installs > 0 || terminals > 0 {
            if owner.port != port {
                return Err(SERVICE_MIGRATION.into());
            }
            let reason = format!(
                "cannot update {distro} while {turns} turn(s), {installs} install(s) and {terminals} terminal(s) are active"
            );
            let mut inner = self.lock();
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.verified_healthy = true;
            rt.health = Some(h);
            rt.probe = Some(probe.clone());
            return Err(reason);
        }
        // The proof doesn't cover session work. Check the process inside
        // WSL again after staging, even if the first probe was idle.
        if local.restart_idle == Some(false) {
            return Err(SERVICE_UNKNOWN.into());
        }
        if policy == InstallPolicy::BackgroundUpgrade && !local.is_idle() {
            let waited = self.lock().runtime.get(distro).is_some_and(|rt| {
                rt.verified_healthy
                    && rt.owned_process.as_ref() == Some(owner)
                    && rt.legacy_idle.ready_for(&local.version, local.uptime_ms)
            });
            if !local.counts_idle() || !waited {
                return Err(SERVICE_UNKNOWN.into());
            }
        }
        if h.running_installs.is_none() || local.running_installs.is_none() {
            // A same-version pre-proof installer ignores --bind. Even
            // explicit restart confirmation cannot make it move the unit.
            if owner.port != port && local.version == self.desktop_version {
                return Err(LEGACY_UPGRADE.into());
            }
            if local.running_installs.is_some()
                || h.running_installs.is_some()
                || !is_version_older(&local.version, &self.desktop_version)
            {
                return Err(SERVICE_UNKNOWN.into());
            }
            if policy != InstallPolicy::ConfirmLegacyRestart {
                return Err(LEGACY_RESTART.into());
            }
        }
        Ok(())
    }

    fn apply_distro_inner(
        &self,
        generation: u64,
        distro: &str,
        initial_port: u16,
        policy: InstallPolicy,
    ) -> Result<(u16, DistroProbe, HealthInfo), String> {
        let mut port = initial_port;
        // An inconclusive probe cannot authorize install, port changes or restart.
        let initial_probe = self.probe_distro_with_retry(distro, Some(port))?;
        if initial_probe.missing_bash {
            return Err(MISSING_BASH.into());
        }
        let initial_verified_health =
            resolve_verified_health(self.runner.as_ref(), port, &initial_probe).ok();
        let initial_verified = initial_verified_health.is_some();
        if policy == InstallPolicy::BackgroundUpgrade {
            if let Some(rt) = self.lock().runtime.get_mut(distro) {
                rt.note_activity(initial_verified_health.as_ref());
            }
        }

        // An existing Linux daemon may be busy or shadowed by a Windows
        // listener. Never move or restart it when its identity is uncertain.
        if !initial_verified && initial_probe.listening_pid.is_some() {
            return Err(format!(
                "cannot verify the running reind in {distro} on 127.0.0.1:{port}"
            ));
        }
        if initial_probe.systemd
            && initial_probe.service == ServiceState::Unknown
            && !initial_verified
        {
            return Err(SERVICE_UNKNOWN.into());
        }
        if !initial_verified && !self.runner.is_port_free(port) {
            let new_port = {
                let mut inner = self.lock();
                let next = reallocate_port(&mut inner.config, distro, port, |p| {
                    self.runner.is_port_free(p)
                });
                if next.is_some() {
                    let rt = inner.runtime.entry(distro.to_owned()).or_default();
                    rt.verified_healthy = false;
                    rt.health = None;
                    let cfg = inner.config.clone();
                    let _ = self.persist(&cfg);
                }
                next
            };
            match new_port {
                Some(next) => {
                    diagnostics::warn(&format!(
                        "port 127.0.0.1:{port} is occupied by another listener; reallocated WSL {distro} to 127.0.0.1:{next}"
                    ));
                    port = next;
                }
                None => {
                    return Err(format!(
                        "port 127.0.0.1:{port} is occupied by another process and no free WSL loopback port remains"
                    ));
                }
            }
        }

        let has_binary = initial_probe.reind_path.is_some();
        let disk_needs_download = match policy {
            InstallPolicy::StartOnly => !has_binary,
            InstallPolicy::InstallOrUpgrade
            | InstallPolicy::BackgroundUpgrade
            | InstallPolicy::ConfirmLegacyRestart => !matches!(
                initial_probe.reind_version.as_deref(),
                Some(ver) if !is_version_older(ver, &self.desktop_version)
            ),
        };
        let serving_needs_restart = policy != InstallPolicy::StartOnly
            && initial_verified_health
                .as_ref()
                .is_some_and(|h| is_version_older(&h.version, &self.desktop_version));

        // A staged binary may already be current while the process still
        // serves an older version. Re-probe disk independently on each retry.
        let probe_after_install = if disk_needs_download {
            self.install_binary(distro)?;
            self.probe_distro_with_retry(distro, Some(port))?
        } else {
            initial_probe
        };
        let reind_bin = probe_after_install.reind_path.clone().ok_or_else(|| {
            format!("reind binary was not found inside WSL distribution {distro} after install")
        })?;
        let expected_version = probe_after_install.reind_version.clone();

        let desired_name = if probe_after_install.has_custom_name {
            None
        } else {
            Some(default_computer_name(distro, &self.windows_host))
        };

        let needs_upgrade_commit = disk_needs_download || serving_needs_restart;
        if !needs_upgrade_commit {
            if let Some(health) = initial_verified_health {
                if probe_after_install.systemd {
                    self.ensure_keepalive(generation, distro);
                }
                return Ok((port, probe_after_install, health));
            }
        }

        // Profile hooks and downloads can take seconds. Finish both before
        // deciding whether the running process is safe to interrupt.
        let login_path = self.capture_login_path(distro);
        let configure = build_configure_script(
            &reind_bin,
            desired_name.as_deref(),
            probe_after_install.systemd,
            login_path.as_deref(),
        );
        let out = self
            .runner
            .run_script(distro, &configure, CONFIGURE_TIMEOUT)?;
        if !out.success() {
            return Err(format!(
                "could not configure reind in {distro}: {}",
                out.failure_reason()
            ));
        }
        // A service can start during download, profile capture or daemon-reload.
        // The minimal retry cannot determine service state. Never use it to
        // authorize a unit write, even on what looked like a fresh install.
        let current = self.probe_distro_with_retry(distro, Some(port))?;
        if current.systemd != probe_after_install.systemd
            || current.reind_path.as_deref() != Some(&reind_bin)
        {
            return Err(SERVICE_UNKNOWN.into());
        }
        if current.systemd {
            let owner = match &current.service {
                ServiceState::Unknown => return Err(SERVICE_UNKNOWN.into()),
                ServiceState::Inactive if current.listening_pid.is_none() => None,
                ServiceState::Inactive => return Err(SERVICE_UNKNOWN.into()),
                ServiceState::Active(owner) => {
                    if current.owned_process(port).as_ref() != (owner.port == port).then_some(owner)
                    {
                        return Err(SERVICE_UNKNOWN.into());
                    }
                    if policy == InstallPolicy::StartOnly {
                        return Err(SERVICE_MIGRATION.into());
                    }
                    self.check_idle(distro, port, &current, owner, policy)?;
                    Some(owner)
                }
            };
            let commit = build_systemd_commit_script(&reind_bin, port, owner);
            let out = self.runner.run_script(distro, &commit, CONFIGURE_TIMEOUT)?;
            if !out.success() {
                return Err(format!(
                    "could not configure reind service in {distro}: {}",
                    out.failure_reason()
                ));
            }
            self.ensure_keepalive(generation, distro);
        } else {
            let running = initial_verified || current.listening_pid.is_some();
            if running {
                let owned = current.owned_process(port).ok_or_else(|| {
                    format!("could not verify the owner of port {port} in {distro}")
                })?;
                self.check_idle(distro, port, &current, &owned, policy)?;
                self.stop_supervised_one(distro, &owned)?;
                if !self.wait_for_port_stopped(port, WSL_STOP_WAIT_TIMEOUT) {
                    return Err(format!(
                        "previous reind in {distro} did not release 127.0.0.1:{port} before upgrade"
                    ));
                }
            }
            {
                // Spawned and registered under the lock `stop_supervised`
                // takes, so a stop either sees this child or this start sees
                // the stop: a start already probing when the app quits or an
                // update install begins can never leave a daemon behind.
                let mut inner = self.lock();
                if !self.supervising(generation) {
                    return Err(SUPERVISION_STOPPED.into());
                }
                let child =
                    self.runner
                        .spawn_daemon(distro, &reind_bin, port, login_path.as_deref())?;
                if let Some(mut old) = inner.supervised.insert(distro.to_owned(), child) {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }
        }

        let _initial_up = self
            .wait_for_port_health(port, WSL_START_TIMEOUT)
            .ok_or_else(|| format!("reind did not answer on 127.0.0.1:{port} inside {distro}"))?;

        // Re-probe after startup to collect the live owned PID + start ticks +
        // exe + token + journal id, then cryptographically verify the Windows
        // loopback listener against that distro's identity.
        let final_probe = self.probe_distro_with_retry(distro, Some(port))?;
        let health =
            resolve_verified_health(self.runner.as_ref(), port, &final_probe).map_err(|_| {
                format!(
                    "listener on 127.0.0.1:{port} failed identity proof for WSL distribution {distro}"
                )
            })?;
        if needs_upgrade_commit {
            if let Some(expected) = expected_version.as_deref() {
                if health.version != expected {
                    return Err(format!(
                        "reind on 127.0.0.1:{port} in {distro} is still serving version {} instead of {expected}",
                        health.version
                    ));
                }
            }
        }

        Ok((port, final_probe, health))
    }

    /// Keeps a session open in a systemd distro. Like the daemon child, the
    /// keepalive is spawned and registered under the lock `stop_supervised`
    /// takes, and only while supervision is still in `generation`.
    fn ensure_keepalive(&self, generation: u64, distro: &str) {
        let mut inner = self.lock();
        if !self.supervising(generation) {
            return;
        }
        let needs_spawn = match inner.keepalives.get_mut(distro) {
            Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => true,
        };
        if !needs_spawn {
            return;
        }
        match self.runner.spawn_keepalive(distro) {
            Ok(child) => {
                if let Some(mut old) = inner.keepalives.insert(distro.to_owned(), child) {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }
            Err(error) => {
                drop(inner);
                diagnostics::warn(&format!("could not keep WSL {distro} open: {error}"));
            }
        }
    }

    /// The same manager, refusing to download reind for this reason.
    pub fn with_install_refusal(mut self, refusal: Option<String>) -> Self {
        self.install_refusal = refusal;
        self
    }

    fn install_binary(&self, distro: &str) -> Result<(), String> {
        if let Some(refusal) = &self.install_refusal {
            return Err(refusal.clone());
        }
        // Dev-only override: install a locally built Linux reind binary instead
        // of downloading a published GitHub release. Never used in signed
        // release builds.
        if !self.signed_release {
            if let Ok(local_path) = std::env::var("REIN_WSL_LOCAL_REIND") {
                let local_path = local_path.trim();
                if !local_path.is_empty() {
                    let bytes = std::fs::read(local_path).map_err(|error| {
                        format!("could not read REIN_WSL_LOCAL_REIND at {local_path}: {error}")
                    })?;
                    let sha256 = sha256_hex(&bytes);
                    let linux_src = self.runner.wslpath_to_linux(distro, local_path);
                    let script = build_install_local_binary_script(&linux_src, &sha256);
                    let out = self.runner.run_script(distro, &script, INSTALL_TIMEOUT)?;
                    if !out.success() {
                        return Err(format!(
                            "could not install local reind into {distro}: {}",
                            out.failure_reason()
                        ));
                    }
                    return Ok(());
                }
            }
        }

        let repo_url = if self.signed_release {
            None
        } else {
            std::env::var("REIN_REPO_URL").ok()
        };
        let script = build_install_via_install_sh(&self.desktop_version, repo_url.as_deref());
        let out = self.runner.run_script(distro, &script, INSTALL_TIMEOUT)?;
        if !out.success() {
            return Err(format!(
                "could not install reind {} into {distro}: {}",
                self.desktop_version,
                out.failure_reason()
            ));
        }
        Ok(())
    }

    fn wait_for_port_health(&self, port: u16, timeout: Duration) -> Option<HealthInfo> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(health) = self.runner.probe_port_health(port) {
                return Some(health);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(WSL_POLL_INTERVAL);
        }
    }

    fn wait_for_port_stopped(&self, port: u16, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.runner.probe_port_health(port).is_none() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(WSL_POLL_INTERVAL);
        }
    }

    /// Installs `reind` in every detected user distribution (skips none; a
    /// failure in one distro does not abort the others).
    pub fn install_all(
        &self,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> WslStatusSnapshot {
        let snap = self.refresh();
        for distro in snap.distros {
            if let Err(error) = self.install_distro(&distro.name, on_change) {
                diagnostics::warn(&format!("WSL install failed for {}: {error}", distro.name));
            }
        }
        self.snapshot()
    }

    /// Updates every installed WSL distribution whose version is behind this
    /// desktop's version (skipping busy daemons with active turns without
    /// interrupting work).
    pub fn update_all(
        &self,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> WslStatusSnapshot {
        let snap = self.refresh();
        for distro in snap.distros {
            if distro.state == DistroInstallState::UpdateAvailable {
                if let Err(error) = self.install_distro(&distro.name, on_change) {
                    diagnostics::warn(&format!("WSL update failed for {}: {error}", distro.name));
                }
            }
        }
        self.snapshot()
    }

    /// Attempts a coordinated background upgrade for any managed WSL distro
    /// that lags `desktop_version` after confirmed idle or ten quiet minutes
    /// for an older daemon (ADR-304).
    /// Runs for the supervisor started in `generation` and stops once that
    /// one ends.
    fn upgrade_idle_managed_in(
        &self,
        generation: u64,
        now: impl Fn() -> Instant,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) {
        let candidates: Vec<(String, Option<u16>)> = {
            let inner = self.lock();
            if !inner.available {
                return;
            }
            inner
                .discovered
                .iter()
                .filter_map(|info| {
                    let managed = inner.config.distros.get(&info.name)?;
                    if !managed.installed {
                        return None;
                    }
                    let status = self.distro_status(&inner, info);
                    if status.verified && status.state == DistroInstallState::UpdateAvailable {
                        Some((info.name.clone(), status.port))
                    } else {
                        None
                    }
                })
                .collect()
        };

        for (distro, port) in candidates {
            if !self.supervising(generation) {
                return;
            }
            let health = port.and_then(|p| self.runner.probe_port_health(p));
            let ready = self.lock().runtime.get_mut(&distro).is_some_and(|rt| {
                rt.verified_healthy && !rt.installing && rt.may_upgrade(health.as_ref(), now())
            });
            if !ready {
                continue;
            }
            if let Err(error) = self.apply_distro(
                generation,
                &distro,
                InstallPolicy::BackgroundUpgrade,
                on_change,
            ) {
                diagnostics::warn(&format!(
                    "background WSL update deferred for {distro}: {error}"
                ));
            }
        }
    }

    /// Updates the persisted WSL-only preference and ensures the selected
    /// distribution has `reind` installed when turning WSL-only on.
    pub fn set_wsl_only(
        &self,
        enabled: bool,
        distro: Option<String>,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslStatusSnapshot, String> {
        let normalized_distro = distro
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());

        if enabled {
            let snap = self.refresh();
            if !snap.available {
                return Err("WSL is not available on this computer.".to_owned());
            }
            let target_distro = match &normalized_distro {
                Some(name) => snap
                    .distros
                    .iter()
                    .find(|d| d.name.eq_ignore_ascii_case(name))
                    .map(|d| d.name.clone())
                    .ok_or_else(|| format!("WSL distribution {name} was not found."))?,
                None => snap
                    .distros
                    .iter()
                    .find(|d| d.is_default)
                    .or_else(|| snap.distros.first())
                    .map(|d| d.name.clone())
                    .ok_or_else(|| "No WSL distributions are installed.".to_owned())?,
            };

            // Install & start the target distro before flipping WSL-only on so
            // the relaunch lands on a working daemon immediately.
            self.install_distro(&target_distro, on_change)?;
        }

        let snap = {
            let mut inner = self.lock();
            inner.config.wsl_only = enabled;
            if normalized_distro.is_some() || !enabled {
                inner.config.wsl_only_distro = normalized_distro;
            }
            if !enabled {
                inner.fallback_notice = None;
            }
            let active_matches = match (&inner.active_primary_distro, enabled) {
                (None, false) => true,
                (Some(active), true) => {
                    let wanted = inner.config.wsl_only_distro.as_deref().or_else(|| {
                        inner
                            .discovered
                            .iter()
                            .find(|d| d.is_default)
                            .or_else(|| inner.discovered.first())
                            .map(|d| d.name.as_str())
                    });
                    wanted.is_some_and(|w| w.eq_ignore_ascii_case(active))
                }
                _ => false,
            };
            inner.restart_required = !active_matches;
            let cfg = inner.config.clone();
            self.persist(&cfg)?;
            self.build_snapshot(&inner)
        };
        on_change(&snap);
        Ok(snap)
    }

    /// Resolves the primary daemon endpoint at desktop startup when WSL-only
    /// mode is enabled.
    ///
    /// Uses [`InstallPolicy::StartOnly`] so an already-installed compatible
    /// daemon starts immediately without blocking on downloads or interrupting
    /// running turns (upgrades run later through the coordinated background
    /// path). Returns `None` (recording a visible `fallback_notice`) whenever
    /// WSL is unavailable, the distro is missing, start fails, or the verified
    /// daemon fails to yield a non-empty token and journal id.
    pub fn startup_primary_endpoint(
        &self,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Option<DaemonEndpoint> {
        let wsl_only = self.lock().config.wsl_only;
        if !wsl_only {
            return None;
        }

        let available = self.runner.is_available();
        let listed = (available == Some(true))
            .then(|| self.runner.list_distros())
            .transpose();
        let distros = match listed {
            Ok(Some(distros)) => distros,
            _ => {
                let mut inner = self.lock();
                inner.discovery_unavailable(available, Instant::now());
                inner.fallback_notice = Some(WslFallbackNotice::WslUnavailable);
                inner.active_primary_distro = None;
                let snap = self.build_snapshot(&inner);
                drop(inner);
                on_change(&snap);
                return None;
            }
        };

        let target = {
            let mut inner = self.lock();
            inner.available = true;
            inner.discovery.reset();
            inner.seen_wsl = true;
            inner.discovered = distros.clone();
            match resolve_wsl_only_target(true, &inner.config, &distros) {
                Ok(target) => target,
                Err(notice) => {
                    diagnostics::warn(&format!(
                        "WSL-only mode unavailable ({notice:?}); falling back to the Windows daemon"
                    ));
                    inner.fallback_notice = Some(notice);
                    inner.active_primary_distro = None;
                    let snap = self.build_snapshot(&inner);
                    drop(inner);
                    on_change(&snap);
                    return None;
                }
            }
        };

        match self.start_distro(&target.name, on_change) {
            Ok(status) => {
                // Fail closed if port, token, or journal_id is empty/missing:
                // never hand the UI an "online" primary with an empty token!
                let (Some(port), Some(token), Some(_)) = (
                    status.port,
                    status.token.filter(|t| !t.trim().is_empty()),
                    status.journal_id.filter(|j| !j.trim().is_empty()),
                ) else {
                    let detail =
                        "daemon did not provide a verified token and journal id".to_owned();
                    diagnostics::warn(&format!(
                        "WSL-only mode could not verify {} ({detail}); falling back to the Windows daemon",
                        target.name
                    ));
                    let snap = {
                        let mut inner = self.lock();
                        inner.fallback_notice = Some(WslFallbackNotice::StartFailed {
                            distro: target.name,
                            detail,
                        });
                        inner.active_primary_distro = None;
                        self.build_snapshot(&inner)
                    };
                    on_change(&snap);
                    return None;
                };

                let snap = {
                    let mut inner = self.lock();
                    inner.active_primary_distro = Some(status.name.clone());
                    inner.fallback_notice = None;
                    inner.restart_required = false;
                    self.build_snapshot(&inner)
                };
                on_change(&snap);
                diagnostics::info(&format!(
                    "WSL-only mode active: using {} on 127.0.0.1:{port} as this computer",
                    status.name
                ));
                Some(DaemonEndpoint {
                    kind: EndpointKind::Local,
                    host_label: status.name.clone(),
                    ws_url: format!("ws://127.0.0.1:{port}/ws"),
                    token,
                    online: true,
                    distro: Some(status.name),
                })
            }
            Err(detail) => {
                diagnostics::warn(&format!(
                    "WSL-only mode could not start {} ({detail}); falling back to the Windows daemon",
                    target.name
                ));
                let snap = {
                    let mut inner = self.lock();
                    inner.fallback_notice = Some(WslFallbackNotice::StartFailed {
                        distro: target.name,
                        detail,
                    });
                    inner.active_primary_distro = None;
                    self.build_snapshot(&inner)
                };
                on_change(&snap);
                None
            }
        }
    }

    /// One supervision pass in the current generation; see
    /// [`WslManager::supervise_managed_pass`]. Also starts any previously
    /// desktop-managed WSL distributions whose daemons are not answering (for
    /// example non-systemd distros after a reboot or desktop relaunch, or a
    /// systemd distro after `wsl --terminate`).
    #[cfg(test)]
    pub fn supervise_managed_once(
        &self,
        now: Instant,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) {
        self.supervise_managed_pass(self.generation(), now, on_change);
    }

    /// One supervision pass:
    ///
    /// In the healthy steady state this performs ONLY an in-memory `try_wait`
    /// on managed children plus a cheap loopback proof/health HTTP check — ZERO
    /// `wsl.exe` spawns, ZERO login shells, and ZERO `/proc` scans. Full probes
    /// run only on state change (uptime reset, version change, missing cached
    /// identity, or restart).
    ///
    /// A pass belongs to the supervisor started in `generation`: once
    /// supervision stopped, or stopped and resumed (an update install that
    /// did not start), the pass ends and starts nothing beside the new
    /// supervisor.
    fn supervise_managed_pass(
        &self,
        generation: u64,
        now: Instant,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) {
        if !self.supervising(generation) {
            return;
        }
        let retry_discovery = {
            let inner = self.lock();
            inner.discovery.attempts > 0 && inner.discovery.can_attempt(now)
        };
        if retry_discovery {
            on_change(&self.refresh_at(now));
        }
        let managed: Vec<_> = {
            let mut inner = self.lock();
            if !inner.available {
                return;
            }
            inner
                .supervised
                .retain(|_, child| matches!(child.try_wait(), Ok(None)));
            inner
                .keepalives
                .retain(|_, child| matches!(child.try_wait(), Ok(None)));
            inner
                .config
                .distros
                .iter()
                .filter(|(name, rec)| {
                    rec.installed
                        && rec.port > 0
                        && inner
                            .discovered
                            .iter()
                            .any(|d| d.name.eq_ignore_ascii_case(name))
                })
                .map(|(name, rec)| (name.clone(), rec.port))
                .collect()
        };
        for (distro, port) in managed {
            if !self.supervising(generation) {
                return;
            }
            let cached = {
                let inner = self.lock();
                let rt = inner.runtime.get(&distro);
                if rt.is_some_and(|r| r.installing) {
                    continue;
                }
                rt.filter(|r| r.verified_healthy)
                    .and_then(|r| Some((r.probe.clone()?, r.health.clone()?)))
            };
            // An unchanged live process needs only one authenticated HTTP
            // observation. Changes go through StartOnly, subject to backoff.
            if let Some((probe, previous)) = cached {
                // A single 800 ms timeout must not invalidate every live socket.
                // Confirm a miss with a second fresh challenge before recovery.
                if let Some(health) = confirmed_health(self.runner.as_ref(), port, &probe) {
                    if health.version == previous.version && health.uptime_ms >= previous.uptime_ms
                    {
                        if probe.systemd {
                            self.ensure_keepalive(generation, &distro);
                        }
                        let mut inner = self.lock();
                        if let Some(rt) = inner.runtime.get_mut(&distro) {
                            if rt.verified_healthy && !rt.installing {
                                rt.note_activity(Some(&health));
                                rt.health = Some(health);
                                rt.dial_missed = false;
                                rt.backoff.note_healthy(now);
                            }
                        }
                        continue;
                    }
                }
            }

            // Daemon is down or failed identity proof (e.g. listener swapped!).
            let (allowed, invalidated_snap) = {
                let mut inner = self.lock();
                let rt = inner.runtime.entry(distro.clone()).or_default();
                let was_verified = rt.verified_healthy;
                rt.verified_healthy = false;
                rt.legacy_idle = LegacyIdle::default();
                rt.health = None;
                rt.backoff.note_unhealthy();

                let allowed = if rt.installing {
                    false
                } else if rt.backoff.can_attempt(now) {
                    rt.backoff.record_attempt(now);
                    true
                } else {
                    false
                };
                (allowed, was_verified.then(|| self.build_snapshot(&inner)))
            };
            if let Some(snap) = invalidated_snap {
                on_change(&snap);
            }
            if !allowed {
                continue;
            }
            if !self.supervising(generation) {
                return;
            }
            diagnostics::info(&format!("checking managed WSL daemon in {distro}"));
            if let Err(error) = self.start_distro_in(generation, &distro, on_change) {
                diagnostics::warn(&format!(
                    "WSL supervisor restart failed for {distro}: {error}"
                ));
            }
        }
    }

    #[cfg(any(windows, test))]
    fn recheck_bridge_owner(&self, distro: &str, rejected: &OwnedProcess) {
        if let Some(rt) = self.lock().runtime.get_mut(distro) {
            if rt
                .probe
                .as_ref()
                .and_then(|p| p.owned_process(rejected.port))
                .as_ref()
                == Some(rejected)
            {
                rt.recheck_owner = true;
            }
        }
    }

    /// Fetch the current assignment on every dial, including the primary.
    /// A 404 permits a legacy health check only. The socket bridge independently
    /// checks the accepted peer in the requested distro before forwarding data.
    fn connect_endpoint(
        &self,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslVerifiedEndpoint, String> {
        let (name, port, cached, recheck) = {
            let inner = self.lock();
            let (name, managed) = inner
                .config
                .distros
                .iter()
                .find(|(name, rec)| {
                    name.eq_ignore_ascii_case(distro) && rec.installed && rec.port > 0
                })
                .ok_or_else(|| format!("WSL distribution {distro} has no assigned port"))?;
            let rt = inner
                .runtime
                .get(name)
                .filter(|r| r.verified_healthy)
                .ok_or("unverified WSL listener")?;
            let probe = rt.probe.clone().ok_or("missing WSL probe")?;
            (name.clone(), managed.port, probe, rt.recheck_owner)
        };
        // A quick restart can outlive the previous uptime sample. Re-read
        // the owner only on a bridge miss, without changing the dial's identity.
        let probe = if recheck {
            self.probe_distro(&name, Some(port))?
        } else {
            cached.clone()
        };
        let health = if probe.token == cached.token && probe.journal_id == cached.journal_id {
            resolve_verified_health(self.runner.as_ref(), port, &probe)
        } else {
            Err(HealthFailure::Invalid)
        };
        let mut inner = self.lock();
        if inner
            .config
            .distros
            .get(&name)
            .is_none_or(|r| r.port != port)
        {
            return Err("WSL port changed".into());
        }
        let rt = inner.runtime.entry(name.clone()).or_default();
        if !rt.verified_healthy || rt.probe.as_ref() != Some(&cached) || rt.recheck_owner != recheck
        {
            return Err("WSL identity changed".into());
        }
        rt.note_activity(health.as_ref().ok());
        // Refuse this dial immediately. Another miss confirms an outage;
        // a successful dial, refresh or supervisor check clears the first.
        if health == Err(HealthFailure::Unreachable) && !rt.dial_missed {
            rt.dial_missed = true;
            return Err("WSL listener did not respond".into());
        }
        rt.dial_missed = false;
        if health.is_err() {
            rt.verified_healthy = false;
            rt.health = None;
            rt.backoff.note_unhealthy();
            let snapshot = self.build_snapshot(&inner);
            drop(inner);
            on_change(&snapshot);
            return Err(format!(
                "listener on 127.0.0.1:{port} failed identity proof for WSL {name}"
            ));
        }
        let owner = probe
            .owned_process(port)
            .ok_or("missing WSL listener owner")?;
        if recheck {
            rt.legacy_idle = LegacyIdle::default();
            rt.owned_process = Some(owner.clone());
            rt.probe = Some(probe.clone());
            rt.recheck_owner = false;
        }
        Ok(WslVerifiedEndpoint {
            owner,
            distro: name,
            port,
            ws_url: format!("ws://127.0.0.1:{port}/ws"),
            token: probe.token.ok_or("missing WSL token")?,
            journal_id: probe.journal_id.ok_or("missing WSL journal")?,
        })
    }

    pub fn active_primary_journal_id(&self) -> Option<String> {
        let inner = self.lock();
        let rt = inner.runtime.get(inner.active_primary_distro.as_ref()?)?;
        if !rt.verified_healthy {
            return None;
        }
        rt.probe.as_ref()?.journal_id.clone()
    }

    /// Whether WSL-only mode is active as the primary daemon in this session.
    pub fn is_wsl_only_active(&self) -> bool {
        self.lock().active_primary_distro.is_some()
    }

    /// Clears the fallback notice for this session.
    pub fn dismiss_fallback(&self) -> WslStatusSnapshot {
        let mut inner = self.lock();
        inner.fallback_notice = None;
        self.build_snapshot(&inner)
    }

    /// Translates `windows_path` to a Linux path inside `distro`.
    pub fn translate_path(&self, distro: &str, windows_path: &str) -> String {
        self.runner.wslpath_to_linux(distro, windows_path)
    }

    /// Builds `DaemonEndpoint` entries for `daemon_endpoints`, giving each WSL
    /// distribution its own dedicated port instead of sharing 47801.
    #[cfg(windows)]
    pub fn endpoints(
        &self,
        activate: Option<&str>,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Vec<DaemonEndpoint> {
        if let Some(distro) = activate {
            let _ = self.start_distro(distro, on_change);
        }
        let snap = self.refresh();
        let active_primary = snap.active_primary_distro.clone();
        snap.distros
            .into_iter()
            .filter(|d| {
                active_primary
                    .as_deref()
                    .is_none_or(|p| !p.eq_ignore_ascii_case(&d.name))
            })
            .filter_map(|d| {
                let port = d.port?;
                let verified_online = d.ws_url.is_some() && d.token.is_some();
                Some(DaemonEndpoint {
                    kind: EndpointKind::Wsl,
                    host_label: d.name.clone(),
                    ws_url: format!("ws://127.0.0.1:{port}/ws"),
                    token: if verified_online {
                        d.token.unwrap_or_default()
                    } else {
                        String::new()
                    },
                    online: verified_online,
                    distro: Some(d.name),
                })
            })
            .collect()
    }

    fn stop_owned_process(&self, distro: &str, owner: &OwnedProcess) -> Result<(), String> {
        let out = self.runner.run_script(
            distro,
            &build_stop_daemon_script(owner),
            Duration::from_secs(8),
        )?;
        if !out.success() {
            return Err(format!(
                "could not confirm the supervised process in {distro}: {}",
                out.failure_reason()
            ));
        }
        Ok(())
    }

    fn stop_supervised_one(&self, distro: &str, owner: &OwnedProcess) -> Result<(), String> {
        self.stop_owned_process(distro, owner)?;
        if let Some(mut child) = self.lock().supervised.remove(distro) {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }

    /// Stops every desktop-supervised non-systemd WSL daemon and every systemd
    /// keepalive session on quit.
    pub fn stop_supervised(&self) {
        struct SupervisedTarget {
            distro: String,
            child: Child,
            owner: Option<OwnedProcess>,
        }
        let (children, keepalives) = {
            // Under the lock every spawn takes: a start that has not
            // registered its child yet sees `stopping` and spawns nothing.
            let mut inner = self.lock();
            self.stopping.store(true, Ordering::SeqCst);
            let children: Vec<SupervisedTarget> = std::mem::take(&mut inner.supervised)
                .into_iter()
                .map(|(distro, child)| {
                    let owner = inner
                        .runtime
                        .get(&distro)
                        .and_then(|rt| rt.owned_process.clone());
                    SupervisedTarget {
                        distro,
                        child,
                        owner,
                    }
                })
                .collect();
            let keepalives: Vec<Child> = std::mem::take(&mut inner.keepalives)
                .into_values()
                .collect();
            (children, keepalives)
        };
        for SupervisedTarget {
            distro,
            mut child,
            owner,
        } in children
        {
            if let Some(owned) = owner.as_ref() {
                if let Err(error) = self.stop_owned_process(&distro, owned) {
                    diagnostics::warn(&error);
                }
            }
            // This is our own wsl.exe child, never a PID from the distro.
            let _ = child.kill();
            let _ = child.wait();
        }
        for mut child in keepalives {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl WslManager {
    /// Undoes [`WslManager::stop_supervised`]: an update install that stopped
    /// the supervised daemons did not start. The caller starts a new
    /// supervisor ([`spawn_background_reconcile`]), which brings them back;
    /// the old one ends on its next tick.
    pub fn resume_supervised(&self) {
        // Under the spawn lock, like `stop_supervised`: a start from before
        // the stop is in an older generation and still spawns nothing.
        let _inner = self.lock();
        self.supervisor_generation.fetch_add(1, Ordering::SeqCst);
        self.stopping.store(false, Ordering::SeqCst);
    }

    /// The current supervision generation; see [`WslManager::supervising`].
    fn generation(&self) -> u64 {
        self.supervisor_generation.load(Ordering::SeqCst)
    }

    /// Whether a supervisor started in `generation` should keep going.
    fn supervising(&self, generation: u64) -> bool {
        !self.stopping.load(Ordering::SeqCst)
            && self.supervisor_generation.load(Ordering::SeqCst) == generation
    }
}

/// Tauri managed state wrapping [`WslState`].
pub struct WslState {
    pub manager: Arc<WslManager>,
}

impl WslState {
    pub fn new(app: &AppHandle) -> Self {
        let config_path = app
            .path()
            .app_config_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(FILE_NAME);
        let desktop_version = app.package_info().version.to_string();
        let signed_release = is_signed_release(app);
        let runner = Arc::new(SystemWslRunner::new(signed_release));
        let install_refusal = crate::managed_updates::rules().wsl_install_refusal(&desktop_version);
        let manager = Arc::new(
            WslManager::new(
                runner,
                config_path,
                desktop_version,
                platform::hostname(),
                signed_release,
            )
            .with_install_refusal(install_refusal),
        );
        Self { manager }
    }

    pub fn stop_supervised(&self) {
        self.manager.stop_supervised();
    }

    pub fn resume_supervised(&self) {
        self.manager.resume_supervised();
    }
}

/// Whether this build has a real updater public key (mirrors `updates.rs`).
fn is_signed_release(app: &AppHandle) -> bool {
    let key = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|config| config.get("pubkey"))
        .and_then(|key| key.as_str())
        .unwrap_or_default()
        .trim();
    !key.is_empty() && !key.starts_with("__")
}

fn emit_state(app: &AppHandle, snapshot: &WslStatusSnapshot) {
    let _ = app.emit_to(
        tauri::EventTarget::webview(crate::main_view::MAIN),
        EVENT_WSL_STATE,
        snapshot,
    );
}

/// Emits native OS dropped file/folder entries (including `is_dir` from the OS
/// filesystem) to the main webview so Add project and WSL composers can handle
/// Files-only Explorer folder drops without misclassifying genuine 0-byte files.
pub fn emit_native_drop(app: &AppHandle, paths: &[PathBuf], x: f64, y: f64) {
    let entries: Vec<NativeDropEntry> = paths
        .iter()
        .filter_map(|p| {
            let path = p.to_string_lossy().into_owned();
            if path.is_empty() {
                return None;
            }
            Some(NativeDropEntry {
                path,
                is_dir: p.is_dir(),
                x,
                y,
            })
        })
        .collect();
    if entries.is_empty() {
        return;
    }
    let _ = app.emit_to(
        tauri::EventTarget::webview(crate::main_view::MAIN),
        EVENT_NATIVE_DROP,
        entries,
    );
}

/// Called by `daemon::bootstrap` and `daemon::local_endpoint` so WSL-only mode
/// can take over as the primary daemon before the Windows sidecar ever starts.
pub async fn primary_endpoint(app: &AppHandle) -> Option<DaemonEndpoint> {
    let manager = app.state::<WslState>().manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        manager.startup_primary_endpoint(&|snap| emit_state(&handle, snap))
    })
    .await
    .ok()
    .flatten()
}

/// Called by `daemon::local_journal_id` so `own_daemon` proves the active
/// WSL-only daemon is "this computer".
pub async fn primary_journal_id(app: &AppHandle) -> Option<String> {
    let manager = app.state::<WslState>().manager.clone();
    tauri::async_runtime::spawn_blocking(move || manager.active_primary_journal_id())
        .await
        .ok()
        .flatten()
}

/// Whether WSL-only mode is active in this session.
pub fn is_wsl_only_active(app: &AppHandle) -> bool {
    app.state::<WslState>().manager.is_wsl_only_active()
}

/// Spawns the background WSL reconciler & supervisor loop at startup:
/// 1. Refreshes WSL distro status and ensures managed distros are running.
/// 2. Coordinates idle background upgrades for managed distros lagging the
///    desktop version (never interrupting active turns).
/// 3. Periodically monitors managed children (both non-systemd wrappers and
///    systemd keepalives) with bounded backoff until the app quits.
pub fn spawn_background_reconcile(app: AppHandle) {
    let manager = app.state::<WslState>().manager.clone();
    // Every pass of this supervisor belongs to the generation it started in:
    // after a stop (quit, update install) or a stop and resume, it starts
    // nothing more.
    let generation = manager.generation();
    tauri::async_runtime::spawn_blocking(move || {
        let snap = manager.refresh();
        emit_state(&app, &snap);
        manager.supervise_managed_pass(generation, Instant::now(), &|next| emit_state(&app, next));
        // A distro may already qualify for an upgrade at launch.
        manager.upgrade_idle_managed_in(generation, Instant::now, &|next| emit_state(&app, next));

        let mut tick_count: u32 = 0;
        while manager.supervising(generation) {
            std::thread::sleep(SUPERVISOR_TICK);
            if !manager.supervising(generation) {
                break;
            }
            manager
                .supervise_managed_pass(generation, Instant::now(), &|next| emit_state(&app, next));
            tick_count = tick_count.wrapping_add(1);
            // Retry deferred idle upgrades every ~60 seconds.
            if tick_count % UPGRADE_TICKS == 0 {
                manager.upgrade_idle_managed_in(generation, Instant::now, &|next| {
                    emit_state(&app, next)
                });
            }
        }
    });
}

/// WSL endpoints for `daemon_endpoints`, each with its own port.
#[cfg(windows)]
pub async fn wsl_endpoints(app: &AppHandle, activate: Option<&str>) -> Vec<DaemonEndpoint> {
    let manager = app.state::<WslState>().manager.clone();
    let handle = app.clone();
    let activate = activate.map(str::to_owned);
    tauri::async_runtime::spawn_blocking(move || {
        manager.endpoints(activate.as_deref(), &|snap| emit_state(&handle, snap))
    })
    .await
    .unwrap_or_default()
}

#[cfg(not(windows))]
pub async fn wsl_endpoints(_app: &AppHandle, _activate: Option<&str>) -> Vec<DaemonEndpoint> {
    Vec::new()
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn wsl_state(
    app: AppHandle,
    state: State<'_, WslState>,
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let snap = tauri::async_runtime::spawn_blocking(move || manager.refresh())
        .await
        .map_err(|error| format!("WSL probe interrupted: {error}"))?;
    emit_state(&app, &snap);
    Ok(snap)
}

#[tauri::command]
pub async fn wsl_install_all(
    app: AppHandle,
    state: State<'_, WslState>,
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        manager.install_all(&|snap| emit_state(&handle, snap))
    })
    .await
    .map_err(|error| format!("WSL install interrupted: {error}"))
}

#[tauri::command]
pub async fn wsl_install_distro(
    app: AppHandle,
    state: State<'_, WslState>,
    distro: String,
    confirm_legacy_restart: Option<bool>,
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let on_change = |snap: &WslStatusSnapshot| emit_state(&handle, snap);
        if confirm_legacy_restart == Some(true) {
            let _ = manager.apply_distro(
                manager.generation(),
                &distro,
                InstallPolicy::ConfirmLegacyRestart,
                &on_change,
            );
        } else {
            let _ = manager.install_distro(&distro, &on_change);
        }
        manager.snapshot()
    })
    .await
    .map_err(|error| format!("WSL install interrupted: {error}"))
}

#[tauri::command]
pub async fn wsl_update_all(
    app: AppHandle,
    state: State<'_, WslState>,
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        manager.update_all(&|snap| emit_state(&handle, snap))
    })
    .await
    .map_err(|error| format!("WSL update interrupted: {error}"))
}

#[tauri::command]
pub async fn wsl_set_only(
    app: AppHandle,
    state: State<'_, WslState>,
    enabled: bool,
    distro: Option<String>,
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        manager.set_wsl_only(enabled, distro, &|snap| emit_state(&handle, snap))
    })
    .await
    .map_err(|error| format!("WSL setting interrupted: {error}"))?
}

#[tauri::command]
pub async fn wsl_relaunch(app: AppHandle) -> Result<(), String> {
    diagnostics::info("relaunching rein to apply WSL mode change");
    let handle = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        handle.state::<WslState>().stop_supervised();
        handle
            .state::<crate::daemon::DaemonState>()
            .stop_and_wait(Instant::now() + crate::shutdown::QUIT_STOP_BUDGET);
    })
    .await;
    app.restart()
}

#[tauri::command]
pub async fn wsl_translate_path(
    state: State<'_, WslState>,
    distro: String,
    path: String,
) -> Result<String, String> {
    let manager = state.manager.clone();
    tauri::async_runtime::spawn_blocking(move || manager.translate_path(&distro, &path))
        .await
        .map_err(|error| format!("WSL path translation interrupted: {error}"))
}

#[tauri::command]
pub fn wsl_dismiss_fallback(app: AppHandle, state: State<'_, WslState>) -> WslStatusSnapshot {
    let snap = state.manager.dismiss_fallback();
    emit_state(&app, &snap);
    snap
}

/// Return a single-use bridge for a verified distro. No daemon bearer crosses IPC.
#[tauri::command]
pub async fn wsl_connect_endpoint(
    app: AppHandle,
    state: State<'_, WslState>,
    distro: String,
) -> Result<WslVerifiedEndpoint, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let endpoint = manager.connect_endpoint(&distro, &|snap| emit_state(&handle, snap))?;
        #[cfg(windows)]
        {
            bridge::open(endpoint, manager)
        }
        #[cfg(not(windows))]
        {
            let _ = endpoint;
            Err("WSL requires Windows".to_owned())
        }
    })
    .await
    .map_err(|error| format!("WSL endpoint verification interrupted: {error}"))?
}

#[cfg(test)]
mod tests {
    use self::runner::ScriptOutput;
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[derive(Clone, Debug)]
    struct RunningFake {
        port: u16,
        pid: u32,
        start_ticks: u64,
        version: String,
        active_turns: u64,
        running_installs: u64,
        restart_idle: Option<bool>,
        uptime_ms: u64,
    }

    impl RunningFake {
        fn new(port: u16, pid: u32, version: &str) -> Self {
            Self {
                port,
                pid,
                start_ticks: 100_000 + u64::from(pid),
                version: version.to_owned(),
                active_turns: 0,
                running_installs: 0,
                restart_idle: Some(true),
                uptime_ms: 1000,
            }
        }
    }

    type DownloadHook = Box<dyn Fn(&str) + Send>;
    struct FakeWslRunner {
        available: Mutex<Option<bool>>,
        list_error: AtomicBool,
        proof_timeout: AtomicBool,
        distros: Mutex<Vec<WslDistroInfo>>,
        installed: Mutex<HashMap<String, String>>,
        systemd: Mutex<HashSet<String>>,
        /// Per-distro running reind process inside that distro's PID namespace.
        distro_listeners: Mutex<HashMap<String, RunningFake>>,
        /// Unrelated external listeners occupying Windows loopback ports (even
        /// if a Linux distro also listens on the same port in NAT mode!).
        external_listeners: Mutex<HashMap<u16, Option<HealthInfo>>>,
        /// Distros configured to return an empty token.
        empty_tokens: Mutex<HashSet<String>>,
        fail_install: Mutex<HashSet<String>>,
        legacy: AtomicBool,
        bridge_unavailable: AtomicBool,
        bridge_timeout: AtomicBool,
        /// Number of upcoming probe scripts to time out/fail per distro.
        fail_probes_remaining: Mutex<HashMap<String, usize>>,
        /// Optional hook invoked right when `REIN_VERSION=` download runs (lets
        /// tests start a turn or harness install DURING download!).
        on_download: Mutex<Option<DownloadHook>>,
        /// Simulates an old Linux process surviving the stop script on a port.
        sticky_ports: Mutex<HashSet<u16>>,
        /// If true, all ports appear busy externally.
        all_ports_busy: Mutex<bool>,
        scripts_run: Mutex<Vec<(String, String)>>,
        spawned_login_paths: Mutex<Vec<(String, Option<String>)>>,
        keepalives_spawned: Mutex<Vec<String>>,
    }

    impl FakeWslRunner {
        fn new(distros: Vec<WslDistroInfo>) -> Arc<Self> {
            Arc::new(Self {
                available: Mutex::new(Some(true)),
                list_error: AtomicBool::new(false),
                proof_timeout: AtomicBool::new(false),
                distros: Mutex::new(distros),
                installed: Mutex::new(HashMap::new()),
                systemd: Mutex::new(HashSet::new()),
                distro_listeners: Mutex::new(HashMap::new()),
                external_listeners: Mutex::new(HashMap::new()),
                empty_tokens: Mutex::new(HashSet::new()),
                fail_install: Mutex::new(HashSet::new()),
                legacy: AtomicBool::new(false),
                bridge_unavailable: AtomicBool::new(false),
                bridge_timeout: AtomicBool::new(false),
                fail_probes_remaining: Mutex::new(HashMap::new()),
                on_download: Mutex::new(None),
                sticky_ports: Mutex::new(HashSet::new()),
                all_ports_busy: Mutex::new(false),
                scripts_run: Mutex::new(Vec::new()),
                spawned_login_paths: Mutex::new(Vec::new()),
                keepalives_spawned: Mutex::new(Vec::new()),
            })
        }

        fn spawn_dummy_child() -> Result<Child, String> {
            use std::process::Stdio;
            #[cfg(unix)]
            let child = std::process::Command::new("true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            #[cfg(windows)]
            let child = std::process::Command::new("cmd.exe")
                .args(["/c", "exit", "0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            child.map_err(|e| e.to_string())
        }
    }

    impl WslRunner for FakeWslRunner {
        fn is_available(&self) -> Option<bool> {
            *self.available.lock().unwrap()
        }

        fn list_distros(&self) -> Result<Vec<WslDistroInfo>, String> {
            if self.list_error.load(Ordering::SeqCst) {
                return Err("list failed".into());
            }
            Ok(self.distros.lock().unwrap().clone())
        }

        fn run_script(
            &self,
            distro: &str,
            script: &str,
            _timeout: Duration,
        ) -> Result<ScriptOutput, String> {
            self.scripts_run
                .lock()
                .unwrap()
                .push((distro.to_owned(), script.to_owned()));

            if script.contains("REIN_BRIDGE") {
                assert_eq!(_timeout, FAST_PROBE_TIMEOUT);
                assert!(!script.contains("for p in /proc"));
                let listeners = self.distro_listeners.lock().unwrap();
                let live = &listeners[distro];
                assert!(script.contains(&format!(
                    "-- {} {} {}",
                    live.port, live.pid, live.start_ticks
                )));
                let mut health = serde_json::json!({
                    "status": "ok",
                    "version": live.version,
                    "active_turns": live.active_turns,
                    "running_installs": (!self.legacy.load(Ordering::SeqCst)).then_some(live.running_installs),
                    "uptime_ms": live.uptime_ms
                });
                if let Some(idle) = live.restart_idle {
                    health["restart_idle"] = idle.into();
                }
                return Ok(ScriptOutput {
                    timed_out: self.bridge_timeout.swap(false, Ordering::SeqCst),
                    code: Some(if self.bridge_unavailable.load(Ordering::SeqCst) {
                        1
                    } else {
                        0
                    }),
                    stdout: format!("HTTP/1.1 200 OK\r\n\r\n{health}"),
                    ..Default::default()
                });
            }
            if script.contains("login_path=") && !script.contains("reind_path=") {
                return Ok(ScriptOutput {
                    code: Some(0),
                    stdout: "login_path=__REIN_PATH_START__/home/user/.nvm/bin:/usr/bin__REIN_PATH_END__\n"
                        .to_owned(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }

            if script.contains("reind_path=") || script.contains("listening_start_ticks=") {
                let should_fail = {
                    let mut map = self.fail_probes_remaining.lock().unwrap();
                    if let Some(rem) = map.get_mut(distro) {
                        if *rem > 0 {
                            *rem -= 1;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if should_fail {
                    return Ok(ScriptOutput {
                        code: None,
                        stdout: String::new(),
                        stderr: "probe timed out\n".into(),
                        timed_out: true,
                    });
                }

                let version = self.installed.lock().unwrap().get(distro).cloned();
                let has_systemd = self.systemd.lock().unwrap().contains(distro);
                let empty_tok = self.empty_tokens.lock().unwrap().contains(distro);
                let expected_port = script.lines().find_map(|line| {
                    line.strip_prefix("port=")
                        .and_then(|p| p.trim().parse::<u16>().ok())
                });
                let live = self.distro_listeners.lock().unwrap().get(distro).cloned();
                let service = if has_systemd && script.contains("service_identity()") {
                    live.as_ref().map_or_else(
                        || "inactive".into(),
                        |r| {
                            format!(
                                "{} {} {} /home/user/.local/bin/reind",
                                r.pid, r.start_ticks, r.port
                            )
                        },
                    )
                } else {
                    "unknown".into()
                };
                let listener = live.filter(|r| expected_port == Some(r.port));
                let (pid_str, ticks_str, exe_str) = match listener {
                    Some(r) => (
                        r.pid.to_string(),
                        r.start_ticks.to_string(),
                        "/home/user/.local/bin/reind".to_owned(),
                    ),
                    None => (String::new(), String::new(), String::new()),
                };
                let out = match version {
                    Some(ver) => format!(
                        "reind_path=/home/user/.local/bin/reind\n\
                         reind_version=reind {ver}\n\
                         journal_id=jrn_{distro}\n\
                         token={}\n\
                         systemd={}\n\
                         service={service}\n\
                         linger=yes\n\
                         has_custom_name=no\n\
                         listening_pid={pid_str}\n\
                         listening_start_ticks={ticks_str}\n\
                         listening_exe={exe_str}\n",
                        if empty_tok {
                            String::new()
                        } else {
                            format!("tok_{distro}")
                        },
                        if has_systemd { "yes" } else { "no" },
                    ),
                    None => format!(
                        "reind_path=\n\
                         systemd={}\n\
                         service={service}\n\
                         linger=no\n\
                         has_custom_name=no\n\
                         listening_pid={pid_str}\n\
                         listening_start_ticks={ticks_str}\n\
                         listening_exe={exe_str}\n",
                        if has_systemd { "yes" } else { "no" }
                    ),
                };
                return Ok(ScriptOutput {
                    code: Some(0),
                    stdout: out,
                    stderr: String::new(),
                    timed_out: false,
                });
            }

            if script.contains("REIN_VERSION=") {
                if self.fail_install.lock().unwrap().contains(distro) {
                    return Ok(ScriptOutput {
                        code: Some(1),
                        stdout: String::new(),
                        stderr: "rein install: network unreachable\n".into(),
                        timed_out: false,
                    });
                }
                self.installed
                    .lock()
                    .unwrap()
                    .insert(distro.to_owned(), "2.7.0".to_owned());
                if let Some(hook) = self.on_download.lock().unwrap().as_ref() {
                    hook(distro);
                }
                return Ok(ScriptOutput {
                    code: Some(0),
                    stdout: "Installed\n".into(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }

            if script.contains("kill -TERM") {
                let port = script.lines().find_map(|line| {
                    line.strip_prefix("port=")
                        .and_then(|p| p.trim().parse::<u16>().ok())
                });
                let expected_pid = script.lines().find_map(|line| {
                    line.strip_prefix("pid=")
                        .and_then(|p| p.trim().parse::<u32>().ok())
                });
                let expected_ticks = script.lines().find_map(|line| {
                    line.strip_prefix("expected_ticks=")
                        .and_then(|t| t.trim().parse::<u64>().ok())
                });
                if let Some(port) = port {
                    if !self.sticky_ports.lock().unwrap().contains(&port) {
                        let mut listeners = self.distro_listeners.lock().unwrap();
                        let matches_owner = listeners.get(distro).is_some_and(|r| {
                            r.port == port
                                && expected_pid.is_none_or(|p| p == r.pid)
                                && expected_ticks.is_none_or(|t| t == r.start_ticks)
                        });
                        if matches_owner {
                            listeners.remove(distro);
                        }
                    }
                }
                return Ok(ScriptOutput {
                    code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }

            if script.contains("systemctl --user restart reind.service")
                || script.contains(" service install")
            {
                let ver = self.installed.lock().unwrap().get(distro).cloned().unwrap();
                let mut listeners = self.distro_listeners.lock().unwrap();
                let identity = listeners.get(distro).map_or_else(
                    || "inactive".into(),
                    |r| {
                        format!(
                            "{} {} {} /home/user/.local/bin/reind",
                            r.pid, r.start_ticks, r.port
                        )
                    },
                );
                assert!(script.contains(&format!("= '{identity}'")));
                let port = if script.contains("service install") {
                    let (_, rest) = script.split_once("127.0.0.1:").unwrap();
                    rest.split_whitespace()
                        .next()
                        .unwrap()
                        .parse::<u16>()
                        .unwrap()
                } else {
                    let serving = &listeners[distro];
                    serving.port
                };
                listeners.insert(
                    distro.to_owned(),
                    RunningFake::new(port, 1000 + u32::from(port), &ver),
                );
            }

            Ok(ScriptOutput {
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            })
        }

        fn wslpath_to_linux(&self, distro: &str, windows_path: &str) -> String {
            paths::translate_windows_path_for_wsl(windows_path, Some(distro))
        }

        fn spawn_daemon(
            &self,
            distro: &str,
            _reind_bin: &str,
            port: u16,
            login_path: Option<&str>,
        ) -> Result<Child, String> {
            self.spawned_login_paths
                .lock()
                .unwrap()
                .push((distro.to_owned(), login_path.map(str::to_owned)));
            let ver = self
                .installed
                .lock()
                .unwrap()
                .get(distro)
                .cloned()
                .unwrap_or_else(|| "2.7.0".into());
            // If sticky_ports simulates an old process that refused to exit, keep
            // the old listener on `port` instead of replacing it.
            if !self.sticky_ports.lock().unwrap().contains(&port) {
                self.distro_listeners.lock().unwrap().insert(
                    distro.to_owned(),
                    RunningFake::new(port, 2000 + u32::from(port), &ver),
                );
            }
            Self::spawn_dummy_child()
        }

        fn spawn_keepalive(&self, distro: &str) -> Result<Child, String> {
            self.keepalives_spawned
                .lock()
                .unwrap()
                .push(distro.to_owned());
            Self::spawn_dummy_child()
        }

        fn is_port_free(&self, port: u16) -> bool {
            if *self.all_ports_busy.lock().unwrap() {
                return false;
            }
            if self.external_listeners.lock().unwrap().contains_key(&port) {
                return false;
            }
            !self
                .distro_listeners
                .lock()
                .unwrap()
                .values()
                .any(|r| r.port == port)
        }

        fn probe_port_health(&self, port: u16) -> Option<HealthInfo> {
            if let Some(ext) = self.external_listeners.lock().unwrap().get(&port) {
                return ext.clone();
            }
            self.distro_listeners
                .lock()
                .unwrap()
                .values()
                .find(|r| r.port == port)
                .map(|r| HealthInfo {
                    version: r.version.clone(),
                    active_turns: r.active_turns,
                    running_installs: Some(r.running_installs),
                    open_terminals: None,
                    restart_idle: r.restart_idle,
                    uptime_ms: r.uptime_ms,
                })
        }

        fn verify_loopback_proof(
            &self,
            port: u16,
            expected_token: &str,
            expected_journal_id: &str,
        ) -> ProofOutcome {
            if self.proof_timeout.swap(false, Ordering::SeqCst) {
                return ProofOutcome::Unreachable;
            }
            if self.legacy.load(Ordering::SeqCst) {
                return ProofOutcome::Unsupported;
            }
            // If an external Windows listener holds `port`, it shadows WSL's
            // NAT relay on Windows loopback and CANNOT prove knowledge of the
            // distro's `(token, journal_id)` even if Linux also listens!
            if self.external_listeners.lock().unwrap().contains_key(&port) {
                return ProofOutcome::Failed;
            }
            let listeners = self.distro_listeners.lock().unwrap();
            let Some((name, r)) = listeners.iter().find(|(_, r)| r.port == port) else {
                return ProofOutcome::Failed;
            };
            if self.empty_tokens.lock().unwrap().contains(name) {
                return ProofOutcome::Failed;
            }
            if expected_token == format!("tok_{name}")
                && expected_journal_id == format!("jrn_{name}")
            {
                ProofOutcome::Verified(HealthInfo {
                    version: r.version.clone(),
                    active_turns: r.active_turns,
                    running_installs: Some(r.running_installs),
                    open_terminals: None,
                    restart_idle: None,
                    uptime_ms: r.uptime_ms,
                })
            } else {
                ProofOutcome::Failed
            }
        }
    }

    fn sample_distros() -> Vec<WslDistroInfo> {
        vec![
            WslDistroInfo {
                name: "rein-test-1".into(),
                is_default: true,
                running: false,
                wsl_version: 2,
            },
            WslDistroInfo {
                name: "rein-test-2".into(),
                is_default: false,
                running: false,
                wsl_version: 2,
            },
        ]
    }

    #[test]
    fn confirmed_absence_stops_discovery_even_after_an_error_or_primary_fallback() {
        let runner = FakeWslRunner::new(sample_distros());
        *runner.available.lock().unwrap() = Some(false);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        let now = Instant::now();
        let no_retry = || {
            mgr.supervise_managed_once(now + Duration::from_secs(60), &|_| {
                panic!("unexpected discovery")
            })
        };
        assert!(!mgr.refresh_at(now).available);
        no_retry();
        *runner.available.lock().unwrap() = Some(true);
        runner.list_error.store(true, Ordering::SeqCst);
        assert!(mgr.refresh_at(now).discovery_failed);
        *runner.available.lock().unwrap() = Some(false);
        assert!(!mgr.refresh_at(now).discovery_failed);
        no_retry();
        mgr.lock().config.wsl_only = true;
        assert!(mgr.startup_primary_endpoint(&|_| {}).is_none());
        no_retry();
    }

    #[test]
    fn discovery_retries_unavailability_and_errors_but_not_empty_success() {
        let runner = FakeWslRunner::new(sample_distros());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        runner.distro_listeners.lock().unwrap().clear();
        *runner.available.lock().unwrap() = None;
        let now = Instant::now();
        assert!(mgr.refresh_at(now).discovery_failed);
        *runner.available.lock().unwrap() = Some(true);
        runner.list_error.store(true, Ordering::SeqCst);
        for seconds in [2, 6, 14, 30, 60] {
            mgr.supervise_managed_once(now + Duration::from_secs(seconds), &|_| {});
            assert!(mgr.snapshot().discovery_failed);
        }
        runner.list_error.store(false, Ordering::SeqCst);
        mgr.supervise_managed_once(now + Duration::from_secs(89), &|_| {});
        assert!(!mgr.snapshot().available);
        mgr.supervise_managed_once(now + Duration::from_secs(90), &|_| {});
        assert!(mgr.snapshot().distros[0].verified);
        runner.distros.lock().unwrap().clear();
        let empty = mgr.refresh();
        assert!(empty.available && !empty.discovery_failed && empty.distros.is_empty());
        runner.list_error.store(true, Ordering::SeqCst);
        mgr.supervise_managed_once(now + Duration::from_secs(150), &|_| {});
        assert!(mgr.snapshot().available);
        mgr.stop_supervised();
    }

    #[test]
    fn rapid_same_version_restart_recovers_on_retry_after_bridge_rejects_stale_pid() {
        let name = "rein-test-1";
        let runner = FakeWslRunner::new(sample_distros());
        runner.systemd.lock().unwrap().insert(name.into());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        mgr.install_distro(name, &|_| {}).unwrap();
        let dial = || mgr.connect_endpoint(name, &|_| {}).unwrap().owner;
        let old = dial();
        let mut new = RunningFake::new(old.port, 879, "2.7.0");
        new.uptime_ms = 3000;
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert(name.into(), new.clone());
        let scripts = || runner.scripts_run.lock().unwrap().len();
        let before = scripts();
        mgr.supervise_managed_once(Instant::now() + SUPERVISOR_TICK, &|_| {});
        let stale = dial();
        assert_eq!(stale, old);
        assert_eq!(scripts(), before);
        mgr.recheck_bridge_owner(name, &stale);
        let retry = dial();
        assert_eq!((retry.pid, retry.start_ticks), (new.pid, new.start_ticks));
        assert_eq!(scripts(), before + 1);
        // A late failure from another old connection cannot evict the new owner.
        mgr.recheck_bridge_owner(name, &stale);
        assert_eq!(dial(), retry);
        assert_eq!(scripts(), before + 1);
        mgr.stop_supervised();
    }

    #[test]
    fn one_slow_dial_refuses_only_that_grant_and_refresh_confirms_misses() {
        let mut distros = sample_distros();
        distros[0].running = true;
        let runner = FakeWslRunner::new(distros);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        let name = "rein-test-1";
        mgr.install_distro(name, &|_| {}).unwrap();
        let dial = || mgr.connect_endpoint(name, &|_| panic!("unexpected invalidation"));
        let first = dial().unwrap();
        let timeout = || runner.proof_timeout.store(true, Ordering::SeqCst);
        timeout();
        assert!(dial().is_err());
        assert!(mgr.snapshot().distros[0].verified);
        assert_eq!(dial().unwrap(), first);
        timeout();
        assert!(dial().is_err());
        timeout();
        assert!(mgr.refresh().distros[0].verified);
        timeout();
        assert!(dial().is_err());
        timeout();
        assert!(mgr.connect_endpoint(name, &|_| {}).is_err());
        assert!(!mgr.snapshot().distros[0].verified);
        mgr.stop_supervised();
    }

    #[test]
    fn supervision_resumes_after_an_install_that_did_not_start() {
        let runner = FakeWslRunner::new(sample_distros());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner,
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        let before = mgr.supervisor_generation.load(Ordering::SeqCst);
        assert!(mgr.supervising(before));
        mgr.stop_supervised();
        assert!(!mgr.supervising(before));
        mgr.resume_supervised();
        let after = mgr.supervisor_generation.load(Ordering::SeqCst);
        assert!(mgr.supervising(after), "a new supervisor runs");
        assert!(
            !mgr.supervising(before),
            "the one from before the stop ends instead of running beside it"
        );
    }

    fn one_running_distro() -> Vec<WslDistroInfo> {
        vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]
    }

    /// A manager whose download step runs `during_download` on it: the start
    /// is paused there, after its probes and before it spawns the daemon.
    fn manager_pausing_in_download(
        runner: &Arc<FakeWslRunner>,
        dir: &std::path::Path,
        during_download: fn(&WslManager),
    ) -> Arc<WslManager> {
        let mgr = Arc::new(WslManager::new(
            runner.clone(),
            dir.join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        ));
        let weak = Arc::downgrade(&mgr);
        *runner.on_download.lock().unwrap() = Some(Box::new(move |_| {
            if let Some(mgr) = weak.upgrade() {
                during_download(&mgr);
            }
        }));
        mgr
    }

    #[test]
    fn a_start_paused_across_a_stop_spawns_and_registers_nothing() {
        // The app quits (or an update install begins) while a start is
        // between its probes and its spawn.
        let runner = FakeWslRunner::new(one_running_distro());
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager_pausing_in_download(&runner, dir.path(), |mgr| mgr.stop_supervised());
        let result = mgr.install_distro("rein-test-1", &|_| {});
        assert_eq!(result.unwrap_err(), SUPERVISION_STOPPED);
        assert!(
            runner.spawned_login_paths.lock().unwrap().is_empty(),
            "no daemon is spawned after the stop"
        );
        assert!(mgr.lock().supervised.is_empty());
        assert!(runner.probe_port_health(47801).is_none());
    }

    #[test]
    fn a_start_from_before_a_stop_and_resume_spawns_nothing() {
        // An update install stopped the daemons and then failed, so
        // supervision resumed: a start that began before the stop is stale,
        // and the new supervisor starts the daemon instead.
        let runner = FakeWslRunner::new(one_running_distro());
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager_pausing_in_download(&runner, dir.path(), |mgr| {
            mgr.stop_supervised();
            mgr.resume_supervised();
        });
        let result = mgr.install_distro("rein-test-1", &|_| {});
        assert_eq!(result.unwrap_err(), SUPERVISION_STOPPED);
        assert!(runner.spawned_login_paths.lock().unwrap().is_empty());
        assert!(mgr.lock().supervised.is_empty());
        // A start in the current generation still works.
        *runner.on_download.lock().unwrap() = None;
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(runner.spawned_login_paths.lock().unwrap().len(), 1);
        mgr.stop_supervised();
    }

    #[test]
    fn a_systemd_keepalive_is_not_started_after_a_stop() {
        let runner = FakeWslRunner::new(one_running_distro());
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let generation = mgr.generation();
        mgr.stop_supervised();
        mgr.ensure_keepalive(generation, "rein-test-1");
        assert!(runner.keepalives_spawned.lock().unwrap().is_empty());
        assert!(mgr.lock().keepalives.is_empty());
    }

    #[test]
    fn a_supervisor_pass_from_before_a_stop_restarts_nothing() {
        let runner = FakeWslRunner::new(one_running_distro());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        let spawned = || runner.spawned_login_paths.lock().unwrap().len();
        assert_eq!(spawned(), 1);
        let stale = mgr.generation();
        mgr.stop_supervised();
        mgr.resume_supervised();
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .remove("rein-test-1");
        // The old supervisor's pass ends without starting anything.
        mgr.supervise_managed_pass(stale, Instant::now(), &|_| {});
        assert_eq!(spawned(), 1, "a stale pass starts no daemon");
        assert!(runner.probe_port_health(47801).is_none());
        // The new supervisor's pass brings the daemon back.
        mgr.supervise_managed_pass(mgr.generation(), Instant::now(), &|_| {});
        assert_eq!(spawned(), 2);
        assert!(runner.probe_port_health(47801).is_some());
        mgr.stop_supervised();
    }

    #[test]
    fn a_quit_during_recovery_restarts_nothing() {
        let runner = FakeWslRunner::new(one_running_distro());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        let spawned = || runner.spawned_login_paths.lock().unwrap().len();
        // The install did not start: supervision resumes and a new
        // supervisor begins recovering ...
        mgr.stop_supervised();
        mgr.resume_supervised();
        let recovering = mgr.generation();
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .remove("rein-test-1");
        // ... and the person quits before its first pass.
        mgr.stop_supervised();
        mgr.supervise_managed_pass(recovering, Instant::now(), &|_| {});
        assert_eq!(spawned(), 1, "nothing starts after the quit");
        assert!(mgr.start_distro("rein-test-1", &|_| {}).is_err());
        assert_eq!(spawned(), 1, "a start after the quit spawns nothing");
        assert!(mgr.lock().supervised.is_empty());
    }

    #[test]
    fn single_proof_timeout_keeps_sessions_and_skips_shells() {
        let runner = FakeWslRunner::new(sample_distros());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        let scripts = runner.scripts_run.lock().unwrap().len();
        runner.proof_timeout.store(true, Ordering::SeqCst);
        mgr.supervise_managed_once(Instant::now(), &|_| panic!("unexpected invalidation"));
        assert!(mgr.snapshot().distros[0].verified);
        assert_eq!(runner.scripts_run.lock().unwrap().len(), scripts);
        mgr.stop_supervised();
    }

    #[test]
    fn refresh_does_not_boot_stopped_unmanaged_distros() {
        let runner = FakeWslRunner::new(sample_distros());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let snap = mgr.refresh();
        assert!(snap.available);
        assert_eq!(snap.distros.len(), 2);
        assert_eq!(snap.distros[0].state, DistroInstallState::NotInstalled);
        assert!(
            runner.scripts_run.lock().unwrap().is_empty(),
            "stopped unmanaged distros must never be booted on refresh"
        );
    }

    #[test]
    fn install_all_assigns_distinct_ports_passes_login_path_and_is_idempotent() {
        let runner = FakeWslRunner::new(sample_distros());
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        let snap = mgr.install_all(&|_| {});
        assert_eq!(snap.distros[0].state, DistroInstallState::Running);
        assert_eq!(snap.distros[1].state, DistroInstallState::Running);
        assert_eq!(snap.distros[0].port, Some(47801));
        assert_eq!(snap.distros[1].port, Some(47802));
        assert!(snap.distros[0].systemd);
        assert!(!snap.distros[1].systemd);
        // Systemd distro received a keepalive session so WSL does not idle-stop it.
        assert!(
            runner
                .keepalives_spawned
                .lock()
                .unwrap()
                .contains(&"rein-test-1".to_owned())
        );
        // Non-systemd distro received the captured login-shell PATH.
        assert_eq!(
            runner.spawned_login_paths.lock().unwrap()[0],
            (
                "rein-test-2".into(),
                Some("/home/user/.nvm/bin:/usr/bin".into())
            )
        );

        // Re-running install skips download because version already matches.
        let before_scripts = runner.scripts_run.lock().unwrap().len();
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        {
            let scripts = runner.scripts_run.lock().unwrap();
            let added = &scripts[before_scripts..];
            assert!(
                added.iter().all(|(_, s)| !s.contains("REIN_VERSION=")),
                "idempotent re-install must not re-download matching version"
            );
        }
        mgr.stop_supervised();
    }

    #[test]
    fn wrong_listener_on_persisted_port_never_gets_token_and_reallocates() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.7.0".into());
        // Another process (even one forging rein's /healthz JSON!) occupies 47801
        // on Windows while rein-test-1 has NO `reind` listening on 47801.
        runner.external_listeners.lock().unwrap().insert(
            47801,
            Some(HealthInfo {
                version: "2.7.0".into(),
                active_turns: 0,
                running_installs: Some(0),
                open_terminals: None,
                restart_idle: None,
                uptime_ms: 9999,
            }),
        );

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: true,
                version: Some("2.7.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        // Refresh must NOT mark it Running and must NOT disclose token or ws_url!
        let snap = mgr.refresh();
        assert_eq!(snap.distros[0].state, DistroInstallState::Stopped);
        assert_eq!(snap.distros[0].token, None);
        assert_eq!(snap.distros[0].ws_url, None);

        // Starting reallocates to 47802 instead of adopting the foreign 47801 listener.
        let started = mgr.start_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(started.state, DistroInstallState::Running);
        assert_eq!(started.port, Some(47802));
        assert_eq!(started.ws_url.as_deref(), Some("ws://127.0.0.1:47802/ws"));
        assert_ne!(started.token.as_deref(), Some("tok_rein-test-1"));
        mgr.stop_supervised();
    }

    #[test]
    fn failed_bridge_preflight_blocks_running_refresh_and_primary() {
        let mut distros = sample_distros();
        distros[0].running = true;
        let runner = FakeWslRunner::new(distros);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        mgr.set_wsl_only(true, Some("rein-test-1".into()), &|_| {})
            .unwrap();
        runner.bridge_unavailable.store(true, Ordering::SeqCst);
        assert!(mgr.startup_primary_endpoint(&|_| {}).is_none());
        let snap = mgr.refresh();
        assert!(
            matches!(snap.fallback_notice,Some(WslFallbackNotice::StartFailed{detail,..}) if detail == BRIDGE_ERROR)
        );
        assert_eq!(snap.distros[0].state, DistroInstallState::Failed);
        assert_eq!(snap.distros[0].error.as_deref(), Some(BRIDGE_ERROR));
        assert!(!snap.distros[0].verified);
        runner.bridge_unavailable.store(false, Ordering::SeqCst);
        mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        runner.bridge_timeout.store(true, Ordering::SeqCst);
        let refreshed = mgr.refresh();
        assert!(refreshed.distros[0].verified);
        assert_eq!(refreshed.distros[0].error, None);
        runner
            .fail_probes_remaining
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), 1);
        assert!(mgr.refresh().distros[0].verified);
        mgr.stop_supervised();
    }

    #[test]
    fn empty_token_triggers_visible_fallback_never_online_primary() {
        let runner = FakeWslRunner::new(sample_distros());
        runner
            .empty_tokens
            .lock()
            .unwrap()
            .insert("rein-test-1".into());
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let cfg = WslConfig {
            wsl_only: true,
            wsl_only_distro: Some("rein-test-1".into()),
            distros: BTreeMap::new(),
        };
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(runner, config_path, "2.7.0".into(), "WORKBOX".into(), false);
        assert!(
            mgr.startup_primary_endpoint(&|_| {}).is_none(),
            "empty token must fail closed and fall back to Windows"
        );
        let snap = mgr.snapshot();
        assert!(matches!(
            snap.fallback_notice,
            Some(WslFallbackNotice::StartFailed { .. })
        ));
        assert!(!mgr.is_wsl_only_active());
    }

    #[test]
    fn port_exhaustion_sets_failed_state_and_retry_recovers() {
        let runner = FakeWslRunner::new(sample_distros());
        *runner.all_ports_busy.lock().unwrap() = true;
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        let err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(err.contains("no loopback port available"));
        let snap = mgr.snapshot();
        assert_eq!(
            snap.distros[0].state,
            DistroInstallState::Failed,
            "must enter Failed state, never stick on Installing"
        );

        // Once a port frees up, retry succeeds cleanly.
        *runner.all_ports_busy.lock().unwrap() = false;
        let recovered = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(recovered.state, DistroInstallState::Running);
        assert_eq!(recovered.port, Some(47801));
        mgr.stop_supervised();
    }

    #[test]
    fn wsl_only_startup_starts_installed_older_daemon_without_upgrading_or_downloading() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.6.0".into());
        // Already serving a busy phone-initiated turn on 47801, and offline!
        let mut fake = RunningFake::new(47801, 555, "2.6.0");
        fake.active_turns = 1;
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), fake);
        runner
            .fail_install
            .lock()
            .unwrap()
            .insert("rein-test-1".into());

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig {
            wsl_only: true,
            wsl_only_distro: Some("rein-test-1".into()),
            distros: BTreeMap::new(),
        };
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: false,
                version: Some("2.6.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let endpoint = mgr
            .startup_primary_endpoint(&|_| {})
            .expect("must adopt installed older daemon without falling back to Windows");
        assert_eq!(endpoint.ws_url, "ws://127.0.0.1:47801/ws");
        assert!(mgr.is_wsl_only_active());
        assert!(
            runner
                .scripts_run
                .lock()
                .unwrap()
                .iter()
                .all(|(_, s)| !s.contains("REIN_VERSION=") && !s.contains("service restart")),
            "WSL-only startup must never download or restart a running older daemon"
        );
        assert_eq!(
            mgr.snapshot().distros[0].state,
            DistroInstallState::UpdateAvailable
        );
        assert!(
            mgr.snapshot().distros[0].verified,
            "verified older daemon must report verified=true even with update_available"
        );

        // Offline download failure keeps the 2.6.0 daemon alive (no stop, no fallback).
        let offline_err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(offline_err.contains("network unreachable"));
        assert!(runner.probe_port_health(47801).is_some());
        assert!(mgr.is_wsl_only_active());

        // Once online, binary stages on disk and commit-time idle check refuses
        // to interrupt the active turn while keeping 2.6.0 serving.
        runner.fail_install.lock().unwrap().remove("rein-test-1");
        let busy_err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(busy_err.contains("turn(s)") && busy_err.contains("active"));
        assert_eq!(
            runner.probe_port_health(47801).unwrap().version,
            "2.6.0",
            "busy daemon must remain serving 2.6.0"
        );
        mgr.stop_supervised();
    }

    #[test]
    fn a_policy_refusal_downloads_nothing_and_keeps_the_running_daemon() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        )
        .with_install_refusal(Some("Example Corp manages rein updates".into()));
        mgr.refresh();

        // Nothing installed: refused before the installer runs.
        let error = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(error.contains("Example Corp"), "{error}");
        assert!(runner.installed.lock().unwrap().is_empty());

        // One that is already there and current still starts.
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.7.0".into());
        let status = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(status.state, DistroInstallState::Running);
        assert!(
            runner
                .scripts_run
                .lock()
                .unwrap()
                .iter()
                .all(|(_, script)| !script.contains("REIN_VERSION="))
        );
        mgr.stop_supervised();
    }

    #[test]
    fn old_process_surviving_wrapper_kill_fails_upgrade_instead_of_false_success() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.6.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), RunningFake::new(47801, 999, "2.6.0"));
        // Simulate old process ignoring stop and keeping 47801 open.
        runner.sticky_ports.lock().unwrap().insert(47801);

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: true,
                version: Some("2.6.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(
            err.contains("did not release 127.0.0.1:47801"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn supervisor_restarts_managed_distro_after_late_exit_with_bounded_backoff() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(mgr.snapshot().distros[0].state, DistroInstallState::Running);

        // Simulate late crash / `wsl --terminate` dropping the listener.
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .remove("rein-test-1");
        assert!(runner.probe_port_health(47801).is_none());

        mgr.supervise_managed_once(Instant::now(), &|_| {});
        assert!(
            runner.probe_port_health(47801).is_some(),
            "supervisor must restart a crashed managed daemon"
        );
        mgr.stop_supervised();
    }

    #[test]
    fn partial_failure_records_error_and_retry_recovers() {
        let runner = FakeWslRunner::new(sample_distros());
        runner
            .fail_install
            .lock()
            .unwrap()
            .insert("rein-test-2".into());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        let snap = mgr.install_all(&|_| {});
        assert_eq!(snap.distros[0].state, DistroInstallState::Running);
        assert_eq!(snap.distros[1].state, DistroInstallState::Failed);
        assert!(
            snap.distros[1]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("network unreachable")
        );

        runner.fail_install.lock().unwrap().remove("rein-test-2");
        let recovered = mgr.install_distro("rein-test-2", &|_| {}).unwrap();
        assert_eq!(recovered.state, DistroInstallState::Running);
        mgr.stop_supervised();
    }

    #[test]
    fn wsl_only_starts_primary_and_falls_back_when_distro_missing() {
        let runner = FakeWslRunner::new(sample_distros());
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mgr = WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        let snap = mgr
            .set_wsl_only(true, Some("rein-test-1".into()), &|_| {})
            .unwrap();
        assert!(snap.wsl_only);
        assert!(snap.restart_required);

        // Simulated relaunch: new manager reads persisted wsl.json.
        let relaunched = WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let endpoint = relaunched
            .startup_primary_endpoint(&|_| {})
            .expect("WSL-only primary endpoint");
        assert_eq!(endpoint.distro.as_deref(), Some("rein-test-1"));
        assert_eq!(endpoint.ws_url, "ws://127.0.0.1:47801/ws");
        assert!(relaunched.is_wsl_only_active());
        assert_eq!(
            relaunched.active_primary_journal_id().as_deref(),
            Some("jrn_rein-test-1")
        );

        // Simulate distro unregistered before next launch -> clean fallback notice.
        runner
            .distros
            .lock()
            .unwrap()
            .retain(|d| d.name != "rein-test-1");
        let after_unregister = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        assert!(after_unregister.startup_primary_endpoint(&|_| {}).is_none());
        let snap = after_unregister.snapshot();
        assert_eq!(
            snap.fallback_notice,
            Some(WslFallbackNotice::DistroMissing {
                distro: "rein-test-1".into()
            })
        );
        relaunched.stop_supervised();
    }

    fn outdated_distro(dir: &std::path::Path) -> (Arc<FakeWslRunner>, WslManager) {
        let runner = FakeWslRunner::new(one_running_distro());
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.6.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), RunningFake::new(47801, 888, "2.6.0"));
        let config_path = dir.join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: false,
                version: Some("2.6.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        (runner, mgr)
    }

    #[test]
    fn legacy_background_upgrade_waits_again_after_a_turn_between_polls() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, mgr) = outdated_distro(dir.path());
        let set_work = |idle, turns| {
            let mut listeners = runner.distro_listeners.lock().unwrap();
            let live = listeners.get_mut("rein-test-1").unwrap();
            live.restart_idle = idle;
            live.active_turns = turns;
        };
        set_work(Some(false), 0);
        mgr.refresh();
        let start = Instant::now();
        let poll = |minute: u64| {
            let now = start + Duration::from_secs(minute * 60);
            mgr.upgrade_idle_managed_in(mgr.generation(), || now, &|_| {});
            runner.probe_port_health(47801).unwrap().version
        };
        for minute in 0..=12 {
            assert_eq!(poll(minute), "2.6.0", "explicit busy never expires");
        }
        set_work(None, 0);
        for minute in 13..=20 {
            assert_eq!(poll(minute), "2.6.0");
        }
        set_work(None, 1);
        mgr.supervise_managed_once(start + Duration::from_secs(20 * 60 + 5), &|_| {});
        set_work(None, 0);
        for minute in 21..31 {
            assert_eq!(poll(minute), "2.6.0");
        }
        assert_eq!(poll(31), "2.7.0");
        mgr.stop_supervised();
    }

    #[test]
    fn a_new_wsl_process_cannot_inherit_quiet_time_during_download() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, mgr) = outdated_distro(dir.path());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut("rein-test-1")
            .unwrap()
            .restart_idle = None;
        mgr.refresh();
        let weak = Arc::downgrade(&runner);
        *runner.on_download.lock().unwrap() = Some(Box::new(move |name| {
            let runner = weak.upgrade().unwrap();
            let mut listeners = runner.distro_listeners.lock().unwrap();
            listeners.get_mut(name).unwrap().start_ticks += 1;
        }));
        let start = Instant::now();
        for minute in 0..=10 {
            let now = start + Duration::from_secs(minute * 60);
            mgr.upgrade_idle_managed_in(mgr.generation(), || now, &|_| {});
        }
        assert_eq!(runner.installed.lock().unwrap()["rein-test-1"], "2.7.0");
        assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.6.0");
        mgr.stop_supervised();
    }

    #[test]
    fn detects_and_applies_update_when_distro_is_behind_desktop() {
        let dir = tempfile::tempdir().unwrap();
        let (_runner, mgr) = outdated_distro(dir.path());
        let snap = mgr.refresh();
        assert_eq!(snap.distros[0].state, DistroInstallState::UpdateAvailable);
        assert_eq!(snap.distros[0].installed_version.as_deref(), Some("2.6.0"));

        let updated = mgr.update_all(&|_| {});
        assert_eq!(updated.distros[0].state, DistroInstallState::Running);
        assert_eq!(
            updated.distros[0].installed_version.as_deref(),
            Some("2.7.0")
        );
        mgr.stop_supervised();
    }

    #[test]
    fn shadowed_active_linux_listener_fails_closed_without_moving_or_restarting() {
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.7.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), RunningFake::new(47801, 444, "2.7.0"));
        runner.external_listeners.lock().unwrap().insert(
            47801,
            Some(HealthInfo {
                version: "2.7.0".into(),
                active_turns: 0,
                running_installs: Some(0),
                open_terminals: None,
                restart_idle: None,
                uptime_ms: 500,
            }),
        );

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: true,
                version: Some("2.7.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let snap = mgr.refresh();
        assert!(!snap.distros[0].verified);
        assert!(snap.distros[0].token.is_none());
        assert!(snap.distros[0].ws_url.is_none());
        assert!(mgr.connect_endpoint("rein-test-1", &|_| {}).is_err());

        assert!(mgr.start_distro("rein-test-1", &|_| {}).is_err());
        assert_eq!(mgr.snapshot().distros[0].port, Some(47801));
        assert!(runner.spawned_login_paths.lock().unwrap().is_empty());
        assert!(
            !runner
                .scripts_run
                .lock()
                .unwrap()
                .iter()
                .any(|(_, s)| s.contains("kill -TERM"))
        );
        mgr.stop_supervised();
    }

    #[test]
    fn listener_swap_between_connect_and_redial_refuses_token_and_invalidates() {
        // initial connect_endpoint succeeds; then the daemon goes down
        // and an unrelated listener takes over 47801. On redial, connect_endpoint
        // MUST fail closed without handing out the token and emit an invalidated
        // snapshot (`verified=false`, `token=None`).
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        let first = mgr.connect_endpoint("rein-test-1", &|_| {}).unwrap();
        assert_eq!(first.port, 47801);
        assert_eq!(first.token, "tok_rein-test-1");

        // Swap listener on 47801 between connect and redial!
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .remove("rein-test-1");
        runner.external_listeners.lock().unwrap().insert(
            47801,
            Some(HealthInfo {
                version: "2.7.0".into(),
                active_turns: 0,
                running_installs: Some(0),
                open_terminals: None,
                restart_idle: None,
                uptime_ms: 100,
            }),
        );

        let emitted = Mutex::new(Vec::<WslStatusSnapshot>::new());
        let redial = mgr.connect_endpoint("rein-test-1", &|snap| {
            emitted.lock().unwrap().push(snap.clone());
        });
        assert!(
            redial.is_err(),
            "redial must fail closed after listener swap"
        );
        let last = emitted
            .lock()
            .unwrap()
            .pop()
            .expect("emitted invalidated snap");
        assert!(!last.distros[0].verified);
        assert!(last.distros[0].token.is_none());
        assert!(last.distros[0].ws_url.is_none());
        mgr.stop_supervised();
    }

    #[test]
    fn healthy_supervisor_ticks_run_zero_wsl_scripts_or_login_shells() {
        // steady-state healthy ticks must run 0 wsl.exe scripts and
        // 0 login-shell PATH captures.
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();

        let scripts_before = runner.scripts_run.lock().unwrap().len();
        let base = Instant::now();
        for i in 1..=10 {
            mgr.supervise_managed_once(base + Duration::from_secs(i * 5), &|_| {});
        }
        let scripts_after = runner.scripts_run.lock().unwrap().len();
        assert_eq!(
            scripts_after, scripts_before,
            "10 healthy supervisor ticks must spawn 0 wsl.exe scripts / login shells"
        );
        mgr.stop_supervised();
    }

    #[test]
    fn service_on_another_port_requires_verified_idle_after_staging() {
        for timing in ["full_probe_timeout", "during_download", "busy", "idle"] {
            let runner = FakeWslRunner::new(sample_distros());
            let name = "rein-test-1";
            runner.systemd.lock().unwrap().insert(name.into());
            runner
                .installed
                .lock()
                .unwrap()
                .insert(name.into(), "2.6.0".into());
            let mut old = RunningFake::new(47800, 1234, "2.6.0");
            old.active_turns = u64::from(timing != "idle");
            if timing == "during_download" {
                let weak = Arc::downgrade(&runner);
                *runner.on_download.lock().unwrap() = Some(Box::new(move |n| {
                    weak.upgrade()
                        .unwrap()
                        .distro_listeners
                        .lock()
                        .unwrap()
                        .insert(n.into(), old.clone());
                }));
            } else {
                runner
                    .distro_listeners
                    .lock()
                    .unwrap()
                    .insert(name.into(), old);
                if timing == "full_probe_timeout" {
                    runner
                        .fail_probes_remaining
                        .lock()
                        .unwrap()
                        .insert(name.into(), 1);
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let mgr = WslManager::new(
                runner.clone(),
                dir.path().join(FILE_NAME),
                "2.7.0".into(),
                "PC".into(),
                true,
            );
            let result = mgr.install_distro(name, &|_| {});
            if timing == "idle" {
                assert_eq!(result.unwrap().port, Some(47801));
                assert!(runner.probe_port_health(47800).is_none());
            } else {
                assert!(result.is_err(), "{timing}");
                assert_eq!(runner.distro_listeners.lock().unwrap()[name].pid, 1234);
                assert!(
                    !runner
                        .scripts_run
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(_, s)| s.contains(" service install")
                            || s.contains("systemctl --user restart"))
                );
            }
            mgr.stop_supervised();
        }
    }

    #[test]
    fn same_version_legacy_service_needs_an_upgrade_before_port_migration() {
        let name = "rein-test-1";
        let runner = FakeWslRunner::new(sample_distros());
        runner.systemd.lock().unwrap().insert(name.into());
        runner
            .installed
            .lock()
            .unwrap()
            .insert(name.into(), "2.7.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert(name.into(), RunningFake::new(47800, 1234, "2.7.0"));
        runner.legacy.store(true, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        assert_eq!(
            mgr.install_distro(name, &|_| {}).unwrap_err(),
            LEGACY_UPGRADE
        );
        assert_eq!(
            mgr.snapshot().distros[0].error.as_deref(),
            Some(LEGACY_UPGRADE)
        );
        assert_eq!(
            mgr.apply_distro(
                mgr.generation(),
                name,
                InstallPolicy::ConfirmLegacyRestart,
                &|_| {}
            )
            .unwrap_err(),
            LEGACY_UPGRADE
        );
        assert_eq!(runner.distro_listeners.lock().unwrap()[name].pid, 1234);
        assert!(
            !runner
                .scripts_run
                .lock()
                .unwrap()
                .iter()
                .any(|(_, script)| script.contains("service install")
                    || script.contains("restart reind.service"))
        );
        mgr.stop_supervised();
    }

    #[test]
    fn legacy_update_requires_confirmation_and_a_fresh_idle_owner() {
        let runner = FakeWslRunner::new(sample_distros());
        let name = "rein-test-1";
        runner.systemd.lock().unwrap().insert(name.into());
        runner
            .installed
            .lock()
            .unwrap()
            .insert(name.into(), "2.6.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert(name.into(), RunningFake::new(47800, 1234, "2.6.0"));
        runner.legacy.store(true, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "PC".into(),
            true,
        );
        assert_eq!(
            mgr.install_distro(name, &|_| {}).unwrap_err(),
            LEGACY_RESTART
        );
        let confirm = || {
            mgr.apply_distro(
                mgr.generation(),
                name,
                InstallPolicy::ConfirmLegacyRestart,
                &|_| {},
            )
        };
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut(name)
            .unwrap()
            .active_turns = 1;
        assert!(confirm().is_err());
        assert_eq!(runner.distro_listeners.lock().unwrap()[name].pid, 1234);
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut(name)
            .unwrap()
            .active_turns = 0;
        runner.bridge_unavailable.store(true, Ordering::SeqCst);
        assert!(confirm().is_err());
        assert_eq!(runner.distro_listeners.lock().unwrap()[name].pid, 1234);
        runner.bridge_unavailable.store(false, Ordering::SeqCst);
        assert_eq!(confirm().unwrap().state, DistroInstallState::Running);
        assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.7.0");
        mgr.stop_supervised();
    }

    #[test]
    fn upgrade_defers_commit_when_turn_or_install_starts_during_download_and_retries_staged() {
        // daemon is idle when download begins, then a
        // phone turn (or harness install) starts DURING the download. Commit
        // MUST defer without interrupting the running 2.6.0 daemon, keep
        // UpdateAvailable + verified=true, and commit on the next retry without
        // re-downloading once idle!
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner.systemd.lock().unwrap().insert("rein-test-1".into());
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.6.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), RunningFake::new(47801, 777, "2.6.0"));

        // Hook starts a turn + harness install right during the binary download!
        let runner_for_hook = runner.clone();
        *runner.on_download.lock().unwrap() = Some(Box::new(move |distro| {
            if let Some(live) = runner_for_hook
                .distro_listeners
                .lock()
                .unwrap()
                .get_mut(distro)
            {
                live.active_turns = 1;
                live.running_installs = 1;
            }
        }));

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47801,
                installed: true,
                desktop_supervised: false,
                version: Some("2.6.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let deferred = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(deferred.contains("turn(s)") && deferred.contains("install(s)"));
        // 2.6.0 daemon was NOT restarted, still verified & still UpdateAvailable!
        assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.6.0");
        let snap = mgr.snapshot();
        assert_eq!(snap.distros[0].state, DistroInstallState::UpdateAvailable);
        assert!(snap.distros[0].verified);

        // Turn finishes, but harness install is STILL running -> still defers!
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut("rein-test-1")
            .unwrap()
            .active_turns = 0;
        let still_installing = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(still_installing.contains("1 install(s)"));
        assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.6.0");

        // A busy report or a legacy answer without ten quiet minutes
        // still prevents a background restart after staging.
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut("rein-test-1")
            .unwrap()
            .running_installs = 0;
        let restart_idle = |idle| {
            runner
                .distro_listeners
                .lock()
                .unwrap()
                .get_mut("rein-test-1")
                .unwrap()
                .restart_idle = idle;
        };
        for idle in [Some(false), None] {
            restart_idle(idle);
            assert_eq!(
                mgr.apply_distro(
                    mgr.generation(),
                    "rein-test-1",
                    InstallPolicy::BackgroundUpgrade,
                    &|_| {},
                )
                .unwrap_err(),
                SERVICE_UNKNOWN
            );
            assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.6.0");
        }
        restart_idle(Some(true));
        runner.legacy.store(true, Ordering::SeqCst);
        assert!(
            mgr.install_distro("rein-test-1", &|_| {})
                .unwrap_err()
                .contains(LEGACY_RESTART)
        );
        assert_eq!(runner.probe_port_health(47801).unwrap().version, "2.6.0");
        assert!(mgr.connect_endpoint("rein-test-1", &|_| {}).is_ok());
        runner.legacy.store(false, Ordering::SeqCst);
        let scripts_before = runner.scripts_run.lock().unwrap().len();
        let committed = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(committed.state, DistroInstallState::Running);
        assert_eq!(committed.installed_version.as_deref(), Some("2.7.0"));
        {
            let scripts = runner.scripts_run.lock().unwrap();
            assert!(
                scripts[scripts_before..]
                    .iter()
                    .all(|(_, s)| !s.contains("REIN_VERSION=")),
                "staged binary must commit without re-downloading"
            );
        }
        mgr.stop_supervised();
    }

    #[test]
    fn inconclusive_probe_never_installs_rewrites_port_or_restarts() {
        // timed-out/failed probes MUST NOT assume reind is absent,
        // trigger downloads, rewrite persisted ports, or restart daemons.
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        runner
            .installed
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), "2.7.0".into());
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), RunningFake::new(47805, 666, "2.7.0"));

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "rein-test-1".into(),
            store::ManagedDistro {
                port: 47805,
                installed: true,
                desktop_supervised: true,
                version: Some("2.7.0".into()),
            },
        );
        save_to(&config_path, &cfg).unwrap();

        let mgr = WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        // Case A: Both initial probe AND minimal retry fail -> error returned,
        // 0 downloads, persisted port 47805 preserved, 0 spawns/restarts!
        runner
            .fail_probes_remaining
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), 2);
        let err = mgr.start_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(err.contains("could not probe"));
        assert_eq!(load_from(&config_path).distros["rein-test-1"].port, 47805);
        assert!(runner.spawned_login_paths.lock().unwrap().is_empty());
        {
            let scripts = runner.scripts_run.lock().unwrap();
            assert!(
                scripts.iter().all(|(_, s)| !s.contains("REIN_VERSION=")),
                "inconclusive probe must never trigger install"
            );
        }

        // Case B: First probe fails, minimal retry succeeds -> adopts healthy
        // daemon on 47805 with 0 downloads and 0 port rewrites!
        runner
            .fail_probes_remaining
            .lock()
            .unwrap()
            .insert("rein-test-1".into(), 1);
        let ok = mgr.start_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(ok.port, Some(47805));
        assert!(ok.verified);
        assert!(runner.spawned_login_paths.lock().unwrap().is_empty());
        mgr.stop_supervised();
    }

    #[test]
    fn flapping_daemon_accumulates_backoff_across_short_lived_starts_and_never_gives_up() {
        // a daemon that starts, passes startup health,
        // and crashes 1 second later MUST accumulate backoff across attempts
        // (not reset on every StartOnly), cap delay at 30s without giving up
        // permanently after 5 attempts, and reset on explicit Retry.
        let runner = FakeWslRunner::new(vec![WslDistroInfo {
            name: "rein-test-1".into(),
            is_default: true,
            running: true,
            wsl_version: 2,
        }]);
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();

        let mut now = Instant::now();
        // Simulate 7 consecutive short-lived starts (passing health briefly then crashing):
        // Attempt 1 -> 2s, 2 -> 4s, 3 -> 8s, 4 -> 16s, 5 -> 30s, 6 -> 30s, 7 -> 30s!
        for expected_attempt in 1..=7_u32 {
            runner
                .distro_listeners
                .lock()
                .unwrap()
                .remove("rein-test-1");
            // 1 second before backoff expires: supervisor MUST NOT restart yet (for attempt > 1).
            if expected_attempt > 1 {
                mgr.supervise_managed_once(now - Duration::from_secs(1), &|_| {});
                assert!(
                    runner.probe_port_health(47801).is_none(),
                    "backoff must block early restart before attempt {expected_attempt}"
                );
            }
            mgr.supervise_managed_once(now, &|_| {});
            assert!(
                runner.probe_port_health(47801).is_some(),
                "supervisor must restart on attempt {expected_attempt} (never give up forever)"
            );
            let attempts = mgr.lock().runtime["rein-test-1"].backoff.attempts;
            assert_eq!(
                attempts, expected_attempt,
                "short-lived StartOnly must preserve backoff attempt count"
            );
            let delay_secs = (1_u64 << expected_attempt.min(5)).min(MAX_SUPERVISOR_BACKOFF_SECS);
            now += Duration::from_secs(delay_secs);
        }

        // Explicit manual Retry (`install_distro`) resets backoff immediately!
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(mgr.lock().runtime["rein-test-1"].backoff.attempts, 0);
        mgr.stop_supervised();
    }

    #[test]
    #[ignore = "requires throwaway rein-test-alpine without Bash"]
    fn alpine_primary_falls_back_before_install() {
        assert_eq!(
            std::env::var("REIN_WSL_DISTRO_FILTER").as_deref(),
            Ok("rein-test-")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        save_to(
            &path,
            &WslConfig {
                wsl_only: true,
                wsl_only_distro: Some("rein-test-alpine".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mgr = WslManager::new(
            Arc::new(SystemWslRunner {
                signed_release: false,
            }),
            path,
            "2.7.0".into(),
            "PC".into(),
            false,
        );
        assert!(mgr.startup_primary_endpoint(&|_| {}).is_none());
        assert!(
            matches!(mgr.snapshot().fallback_notice,Some(WslFallbackNotice::StartFailed{detail,..}) if detail.contains("Bash"))
        );
        assert!(!mgr.is_wsl_only_active());
    }

    #[test]
    #[ignore = "requires throwaway rein-test-sysd and rein-test-nosysd WSL distros and REIN_WSL_LOCAL_REIND"]
    fn e2e_throwaway_distros_systemd_and_non_systemd() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let runner = Arc::new(SystemWslRunner {
            signed_release: false,
        });
        assert_eq!(
            runner.is_available(),
            Some(true),
            "WSL must be available on Windows"
        );

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mgr = Arc::new(WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        ));

        assert_eq!(
            std::env::var("REIN_WSL_DISTRO_FILTER").as_deref(),
            Ok("rein-test-")
        );
        assert!(std::env::var_os("REIN_WSL_LOCAL_REIND").is_some());
        // 1. Discovery sees ONLY throwaway `rein-test-*` distros (via REIN_WSL_DISTRO_FILTER).
        let expected_names = ["rein-test-sysd", "rein-test-nosysd"];
        let selected = runner.list_distros().unwrap();
        assert_eq!(selected.len(), 2);
        assert!(
            selected
                .iter()
                .all(|d| expected_names.contains(&d.name.as_str()))
        );
        let initial = mgr.refresh();
        let names: Vec<&str> = initial.distros.iter().map(|d| d.name.as_str()).collect();
        assert!(
            names.iter().all(|n| n.starts_with("rein-test-")),
            "REIN_WSL_DISTRO_FILTER must exclude all personal distros; got {names:?}"
        );
        assert!(
            names.contains(&"rein-test-sysd") && names.contains(&"rein-test-nosysd"),
            "expected rein-test-sysd and rein-test-nosysd; got {names:?}"
        );

        // 2. One-click install_all installs both systemd and non-systemd distros on distinct ports.
        let installed = mgr.install_all(&|_| {});
        let sysd = installed
            .distros
            .iter()
            .find(|d| d.name == "rein-test-sysd")
            .expect("rein-test-sysd");
        let nosysd = installed
            .distros
            .iter()
            .find(|d| d.name == "rein-test-nosysd")
            .expect("rein-test-nosysd");
        eprintln!(
            "E2E systemd={:?} {:?}, supervised={:?} {:?}",
            sysd.state, sysd.error, nosysd.state, nosysd.error
        );
        assert_eq!(sysd.state, DistroInstallState::Running);
        assert_eq!(nosysd.state, DistroInstallState::Running);
        assert!(sysd.systemd, "rein-test-sysd must report systemd=true");
        assert!(
            !nosysd.systemd,
            "rein-test-nosysd must report systemd=false"
        );
        let sysd_port = sysd.port.expect("sysd port");
        let nosysd_port = nosysd.port.expect("nosysd port");
        assert_ne!(sysd_port, nosysd_port, "ports must be distinct");
        assert!(sysd.token.as_deref().is_some_and(|t| !t.is_empty()));
        assert!(nosysd.token.as_deref().is_some_and(|t| !t.is_empty()));
        let sysd_journal = sysd.journal_id.clone().expect("sysd journal_id");
        assert!(!sysd_journal.is_empty());
        assert!(
            sysd.verified,
            "rein-test-sysd must be cryptographically verified"
        );
        assert!(
            nosysd.verified,
            "rein-test-nosysd must be cryptographically verified"
        );

        // 2b. Live HMAC `/loopback-proof` verification: verify the
        //     freshly built Linux `reind` answers `/loopback-proof` directly
        //     with `ProofOutcome::Verified` (NOT legacy 404 fallback) and that
        //     `connect_endpoint` succeeds for both distros.
        let sysd_ep = mgr
            .connect_endpoint("rein-test-sysd", &|_| {})
            .expect("connect_endpoint rein-test-sysd");
        let nosysd_ep = mgr
            .connect_endpoint("rein-test-nosysd", &|_| {})
            .expect("connect_endpoint rein-test-nosysd");
        assert_eq!(sysd_ep.port, sysd_port);
        assert_eq!(nosysd_ep.port, nosysd_port);
        assert!(
            matches!(
                runner.verify_loopback_proof(sysd_ep.port, &sysd_ep.token, &sysd_ep.journal_id),
                ProofOutcome::Verified(_)
            ),
            "live reind in rein-test-sysd must pass /loopback-proof HMAC verification"
        );
        assert!(
            matches!(
                runner.verify_loopback_proof(
                    nosysd_ep.port,
                    &nosysd_ep.token,
                    &nosysd_ep.journal_id
                ),
                ProofOutcome::Verified(_)
            ),
            "live reind in rein-test-nosysd must pass /loopback-proof HMAC verification"
        );
        // Wrong token must fail cryptographic proof even against the real reind.
        assert!(
            matches!(
                runner.verify_loopback_proof(nosysd_ep.port, "wrong-token", &nosysd_ep.journal_id),
                ProofOutcome::Failed
            ),
            "wrong token must fail /loopback-proof"
        );

        #[cfg(windows)]
        let upgrade = |ep: &WslVerifiedEndpoint| {
            let grant = bridge::open(ep.clone(), mgr.clone()).unwrap();
            assert_ne!(grant.token, ep.token);
            let mut socket = std::net::TcpStream::connect(
                grant
                    .ws_url
                    .trim_start_matches("ws://")
                    .trim_end_matches("/ws"),
            )
            .unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            write!(socket, "GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: rein.v1, bearer, {}\r\n\r\n",grant.token).unwrap();
            let mut buf = [0u8; 1024];
            let n = socket.read(&mut buf).unwrap_or_else(|err| {
                assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset);
                0
            });
            buf[..n].to_vec()
        };
        #[cfg(windows)]
        for ep in [&sysd_ep, &nosysd_ep] {
            assert!(
                upgrade(ep).starts_with(b"HTTP/1.1 101"),
                "WebSocket upgrade through {} bridge failed",
                ep.distro
            );
            eprintln!(
                "E2E {} WebSocket authenticated via one-shot bridge",
                ep.distro
            );
        }
        #[cfg(windows)]
        {
            // The old owner must not authorize the replacement's accepted
            // socket. A redial should recover without a manual list refresh.
            let restart = runner
                .run_script(
                    &sysd_ep.distro,
                    "systemctl --user restart reind.service",
                    CONFIGURE_TIMEOUT,
                )
                .unwrap();
            assert!(restart.success(), "{}", restart.failure_reason());
            mgr.wait_for_port_health(sysd_port, WSL_START_TIMEOUT)
                .unwrap();
            assert!(upgrade(&sysd_ep).is_empty());
            let retry = mgr.connect_endpoint(&sysd_ep.distro, &|_| {}).unwrap();
            assert_ne!(retry.owner, sysd_ep.owner);
            assert!(upgrade(&retry).starts_with(b"HTTP/1.1 101"));
            eprintln!("E2E stale owner refused and retry authenticated after service restart");
        }
        // 3. Login-shell PATH propagation: both distros' running `reind`
        //    processes must see `~/.nvm/versions/node/v22.0.0/bin` in their environment PATH.
        for (distro, port) in [
            ("rein-test-sysd", sysd_port),
            ("rein-test-nosysd", nosysd_port),
        ] {
            let probe = mgr.probe_distro(distro, Some(port)).expect("probe");
            let pid = probe.listening_pid.expect("listening_pid");
            let env_out = runner
                .run_script(
                    distro,
                    &format!("tr '\\0' '\\n' < /proc/{pid}/environ | grep '^PATH=' || true"),
                    Duration::from_secs(10),
                )
                .expect("environ check");
            eprintln!(
                "E2E {distro} pid={pid} environ PATH: {}",
                env_out.stdout.trim()
            );
            assert!(
                env_out.stdout.contains(".nvm/versions/node/v22.0.0/bin"),
                "{distro} reind pid {pid} missing login-shell PATH: {}",
                env_out.stdout
            );
        }

        // 4. Systemd survival + recovery after `wsl.exe --terminate rein-test-sysd`.
        std::thread::sleep(Duration::from_secs(10));
        assert!(
            runner.probe_port_health(sysd_port).is_some(),
            "systemd distro reind must stay alive while desktop keepalive is open"
        );
        let term = std::process::Command::new("wsl.exe")
            .args(["--terminate", "rein-test-sysd"])
            .status()
            .expect("wsl --terminate");
        assert!(term.success(), "wsl --terminate rein-test-sysd failed");
        std::thread::sleep(Duration::from_secs(2));
        assert!(
            runner.probe_port_health(sysd_port).is_none(),
            "port should stop answering after wsl --terminate"
        );
        mgr.supervise_managed_once(Instant::now(), &|_| {});
        if runner.probe_port_health(sysd_port).is_none() {
            std::thread::sleep(SUPERVISOR_TICK);
            mgr.supervise_managed_once(Instant::now(), &|_| {});
        }
        let recovered_health = runner
            .probe_port_health(sysd_port)
            .expect("supervisor must recover systemd distro after wsl --terminate");
        assert_eq!(recovered_health.version, "2.7.0");
        let after_recover = mgr.refresh();
        let sysd_after = after_recover
            .distros
            .iter()
            .find(|d| d.name == "rein-test-sysd")
            .expect("sysd after recover");
        assert_eq!(sysd_after.state, DistroInstallState::Running);
        assert_eq!(
            sysd_after.journal_id.as_deref(),
            Some(sysd_journal.as_str())
        );

        // 5. Coordinated non-systemd shutdown with live decoy processes:
        //    spawn a text-arg decoy and a wrapper shell whose cmdline carries
        //    `reind serve --bind 127.0.0.1:<nosysd_port>`. `stop_supervised`
        //    MUST stop our owned `reind` (zero orphan listener) while leaving
        //    BOTH decoy processes untouched!
        // Keep a foreground WSL session for each decoy. Background processes
        // can be reaped by WSL when their launching session ends, even with nohup.
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let bind = format!("127.0.0.1:{nosysd_port}");
        let text = format!("/home/tester/.local/bin/reind serve --bind {bind}");
        let mut decoys =
            [vec![text.as_str()], vec!["reind", "serve", "--bind", &bind]].map(|args| {
                let mut child = Command::new("wsl.exe")
                    .args([
                        "-d",
                        "rein-test-nosysd",
                        "--cd",
                        "~",
                        "-e",
                        "sh",
                        "-c",
                        "echo $$; read -r line || exit 0",
                        "_",
                    ])
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut pid = String::new();
                BufReader::new(child.stdout.take().unwrap())
                    .read_line(&mut pid)
                    .unwrap();
                let pid = pid.trim().parse::<u32>().unwrap();
                assert!(child.try_wait().unwrap().is_none());
                eprintln!("E2E spawned decoy PID in rein-test-nosysd: {pid}");
                child
            });

        // A reused PID must be rejected even with the right path and socket.
        let mut stale = mgr
            .probe_distro("rein-test-nosysd", Some(nosysd_port))
            .unwrap()
            .owned_process(nosysd_port)
            .unwrap();
        stale.start_ticks += 1;
        assert!(mgr.stop_owned_process("rein-test-nosysd", &stale).is_err());
        assert!(runner.probe_port_health(nosysd_port).is_some());
        mgr.stop_supervised();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            runner.probe_port_health(nosysd_port).is_none(),
            "non-systemd reind must not remain orphaned on port {nosysd_port} after stop_supervised"
        );
        for child in &mut decoys {
            assert!(
                child.try_wait().unwrap().is_none(),
                "decoy stopped unexpectedly"
            );
            drop(child.stdin.take());
            assert!(child.wait().unwrap().success());
        }
        eprintln!("E2E verified owned reind exited cleanly while both decoys survived!");

        // 6. Listener swap between connect and redial: bind an
        //    unrelated Windows HTTP listener forging `/healthz` on `nosysd_port`.
        //    (a) Redialling via `mgr.connect_endpoint` on the ALREADY-connected
        //        manager MUST fail closed (token never disclosed, verified=false).
        //    (b) Fresh `mgr2.refresh` also refuses to disclose token, and
        //        `mgr2.start_distro` reallocates to a fresh port passing HMAC proof.
        // wslrelay can hold the Windows bind briefly after Linux has
        // stopped accepting connections. Wait only for this exact port.
        let deadline = Instant::now() + WSL_START_TIMEOUT;
        let fake_listener = loop {
            match TcpListener::bind(("127.0.0.1", nosysd_port)) {
                Ok(listener) => break listener,
                Err(e)
                    if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
                {
                    std::thread::sleep(WSL_POLL_INTERVAL);
                }
                Err(e) => panic!("bind fake listener on {nosysd_port}: {e}"),
            }
        };
        let stop_fake = Arc::new(AtomicBool::new(false));
        let stop_fake_bg = stop_fake.clone();
        fake_listener.set_nonblocking(true).unwrap();
        let fake_thread = std::thread::spawn(move || {
            while !stop_fake_bg.load(Ordering::SeqCst) {
                if let Ok((mut stream, _)) = fake_listener.accept() {
                    let mut buf = [0_u8; 1024];
                    let n = stream.read(&mut buf).unwrap_or_default();
                    assert!(!buf[..n].starts_with(b"GET /ws "));
                    let body = r#"{"status":"ok","version":"2.7.0","active_turns":0,"running_installs":0,"uptime_ms":50}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });

        // Simulate a swap after proof but before the browser upgrade. Even
        // this already-authorized dial cannot send a bearer to the impostor.
        #[cfg(windows)]
        assert!(upgrade(&nosysd_ep).is_empty());

        // (a) Redial on the original manager after listener swap MUST fail closed!
        let redial_after_swap = mgr.connect_endpoint("rein-test-nosysd", &|_| {});
        assert!(
            redial_after_swap.is_err(),
            "connect_endpoint redial MUST fail closed when a different listener takes over port {nosysd_port}"
        );
        let invalidated = mgr
            .snapshot()
            .distros
            .into_iter()
            .find(|d| d.name == "rein-test-nosysd")
            .expect("nosysd");
        assert!(!invalidated.verified);
        assert!(invalidated.token.is_none() && invalidated.ws_url.is_none());
        eprintln!(
            "E2E verified redial refused after listener swap on {nosysd_port}: {:?}",
            redial_after_swap.err()
        );

        let mgr2 = WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let snap_with_impostor = mgr2.refresh();
        let nosysd_imp = snap_with_impostor
            .distros
            .iter()
            .find(|d| d.name == "rein-test-nosysd")
            .expect("nosysd");
        assert_ne!(nosysd_imp.state, DistroInstallState::Running);
        assert!(!nosysd_imp.verified);
        assert!(
            nosysd_imp.token.is_none() && nosysd_imp.ws_url.is_none(),
            "must never disclose token or ws_url to an unverified listener"
        );

        let reallocated = mgr2
            .start_distro("rein-test-nosysd", &|_| {})
            .expect("start_distro should reallocate away from occupied port");
        let new_nosysd_port = reallocated.port.expect("reallocated port");
        assert_ne!(
            new_nosysd_port, nosysd_port,
            "must reallocate away from occupied port {nosysd_port}"
        );
        assert_eq!(reallocated.state, DistroInstallState::Running);
        assert!(reallocated.verified);
        let reallocated_ep = mgr2
            .connect_endpoint("rein-test-nosysd", &|_| {})
            .expect("connect_endpoint on reallocated port");
        assert_eq!(reallocated_ep.port, new_nosysd_port);
        eprintln!(
            "E2E reallocated rein-test-nosysd from occupied {nosysd_port} -> {new_nosysd_port} (HMAC verified)"
        );

        stop_fake.store(true, Ordering::SeqCst);
        fake_thread.join().unwrap();

        // 7. WSL-only startup on systemd distro + wslpath translation with spaces & Unicode.
        mgr2.set_wsl_only(true, Some("rein-test-sysd".into()), &|_| {})
            .expect("set_wsl_only");
        mgr2.stop_supervised();

        let mgr3 = WslManager::new(
            runner.clone(),
            config_path,
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );
        let primary = mgr3
            .startup_primary_endpoint(&|_| {})
            .expect("startup_primary_endpoint on rein-test-sysd");
        assert_eq!(primary.distro.as_deref(), Some("rein-test-sysd"));
        assert_eq!(primary.ws_url, format!("ws://127.0.0.1:{sysd_port}/ws"));
        assert!(!primary.token.is_empty());
        assert!(primary.online);
        assert!(mgr3.is_wsl_only_active());
        assert_eq!(
            mgr3.active_primary_journal_id().as_deref(),
            Some(sysd_journal.as_str())
        );

        assert_eq!(
            mgr3.translate_path("rein-test-sysd", r"C:\Users\alice\My Projects\日本語"),
            "/mnt/c/Users/alice/My Projects/日本語"
        );
        assert_eq!(
            mgr3.translate_path(
                "rein-test-sysd",
                r"\\wsl.localhost\rein-test-sysd\home\tester\my app"
            ),
            "/home/tester/my app"
        );

        mgr3.stop_supervised();
    }
}
