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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::daemon::{DaemonEndpoint, EndpointKind};
use crate::diagnostics;
use crate::platform;

use self::parse::{WslDistroInfo, default_computer_name, is_version_older};
use self::runner::{
    CONFIGURE_TIMEOUT, FAST_PROBE_TIMEOUT, HealthInfo, INSTALL_TIMEOUT, LOGIN_PATH_TIMEOUT,
    PROBE_TIMEOUT, ProofOutcome, SystemWslRunner, WslRunner, sha256_hex,
};
use self::scripts::{
    DistroProbe, OwnedProcess, build_configure_script, build_install_local_binary_script,
    build_install_via_install_sh, build_login_path_script, build_minimal_identity_probe_script,
    build_owner_probe_script, build_probe_script, build_stop_daemon_script,
    build_systemd_restart_script, parse_login_path_output, parse_probe_output,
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
    /// Used on explicit install/update and idle background upgrades: downloads
    /// the matching `desktop_version` (checking `active_turns == 0` before
    /// restarting a running daemon).
    InstallOrUpgrade,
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
    /// `update_available`, GPT P1-9).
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
/// every automatic redial (GPT P0-4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WslVerifiedEndpoint {
    pub distro: String,
    pub port: u16,
    pub ws_url: String,
    pub token: String,
    pub journal_id: String,
}

/// One OS-dropped file or directory delivered over `rein://native-drop`,
/// carrying `is_dir` from the OS filesystem so the composer distinguishes
/// typeless Explorer folders from genuine 0-byte empty files (GPT P2-12).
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
/// instead of giving up permanently (GPT P2-11, Opus P2-5).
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
    /// Version staged on disk (when a binary download completed but restart
    /// was deferred because turns or harness installs were active).
    staged_version: Option<String>,
    /// Exact Linux process identity owned by rein for fail-closed shutdown.
    owned_process: Option<OwnedProcess>,
    /// True only when Windows loopback verified THIS distro's `reind` (via
    /// HMAC `/loopback-proof`, or legacy `/healthz` + `/proc` owner fallback on
    /// HTTP 404) AND both token and journal id are non-empty.
    verified_healthy: bool,
    backoff: RestartBackoff,
}

struct Inner {
    available: bool,
    config: WslConfig,
    /// The distro serving as the desktop's primary daemon in this session, if
    /// WSL-only mode succeeded at launch.
    active_primary_distro: Option<String>,
    /// The journal id of the active WSL-only primary daemon, if known.
    active_primary_journal: Option<String>,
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

/// Returns `true` only when `probe` carries a non-empty token & journal id AND
/// `proof` cryptographically proved this distro owns the loopback listener (or,
/// on legacy pre-proof 2.7.0 daemons answering 404, `probe.listening_pid` +
/// valid `/healthz` confirm ownership).
fn resolve_verified_health(
    runner: &dyn WslRunner,
    port: u16,
    probe: &DistroProbe,
) -> Option<HealthInfo> {
    let token = probe
        .token
        .as_deref()
        .map(str::trim)
        .filter(|tok| !tok.is_empty())?;
    let journal = probe
        .journal_id
        .as_deref()
        .map(str::trim)
        .filter(|jid| !jid.is_empty())?;
    if probe.listening_pid.is_none() {
        return None;
    }
    match runner.verify_loopback_proof(port, token, journal) {
        ProofOutcome::Verified(health) => Some(health),
        // Legacy fallback only when `/loopback-proof` returned HTTP 404.
        ProofOutcome::Unsupported => runner.probe_port_health(port),
        // Any failed proof (e.g. Windows process shadowing the same port in
        // NAT mode) MUST fail closed even when Linux `listening_pid` is set!
        ProofOutcome::Failed => None,
    }
}

/// Injectable WSL manager (tested directly with a fake [`WslRunner`]).
pub struct WslManager {
    runner: Arc<dyn WslRunner>,
    config_path: PathBuf,
    desktop_version: String,
    windows_host: String,
    signed_release: bool,
    stopping: AtomicBool,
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
        let available = runner.is_available();
        Self {
            runner,
            config_path,
            desktop_version,
            windows_host,
            signed_release,
            stopping: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                available,
                config,
                active_primary_distro: None,
                active_primary_journal: None,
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
        let available = self.runner.is_available();
        let discovered = if available {
            match self.runner.list_distros() {
                Ok(list) => list,
                Err(error) => {
                    diagnostics::warn(&format!("could not list WSL distributions: {error}"));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        // Decide which distros to probe without booting stopped unknown distros.
        let to_probe: Vec<(WslDistroInfo, Option<u16>)> = {
            let mut inner = self.lock();
            inner.available = available;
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

        let mut results: Vec<(
            String,
            Option<HealthInfo>,
            Option<DistroProbe>,
            Option<u16>,
            bool,
        )> = Vec::new();
        for (distro, port) in to_probe {
            // Only shell into distros that are already running so refresh never
            // boots a user's stopped distribution. Notice we do NOT boot a
            // stopped distro just because an unrelated process answers on its
            // saved port!
            let probe = if distro.running {
                self.probe_distro(&distro.name, port).ok()
            } else {
                None
            };
            let verified_health = match (port, probe.as_ref()) {
                (Some(p), Some(pr)) => resolve_verified_health(self.runner.as_ref(), p, pr),
                _ => None,
            };
            let verified = verified_health.is_some();
            results.push((distro.name, verified_health, probe, port, verified));
        }

        let now = Instant::now();
        let mut inner = self.lock();
        let mut config_dirty = false;
        for (name, health, probe, port, verified) in results {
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
            rt.health = health;
            rt.verified_healthy = verified;
            if verified {
                rt.backoff.note_healthy(now);
            } else {
                rt.backoff.note_unhealthy();
            }
            if let Some(probe) = probe {
                if let Some(p) = port {
                    if let Some(owned) = probe.owned_process(p) {
                        rt.owned_process = Some(owned);
                    }
                }
                if let Some(disk_ver) = probe.reind_version.clone() {
                    rt.staged_version = Some(disk_ver);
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
        Ok(parse_probe_output(&output.stdout))
    }

    /// Probes a distribution and, if the full identity probe fails or times
    /// out, retries once with a minimal bounded identity probe (no systemd, no
    /// login profile) before failing closed so an inconclusive probe is NEVER
    /// mistaken for an absent binary (GPT P1-8).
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
                    Ok(out) if out.success() => Ok(parse_probe_output(&out.stdout)),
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

    /// Lightweight `/proc`-only owner refresh (no login shell, no `reind` exec).
    fn probe_owner_only(&self, distro: &str, port: u16) -> Option<OwnedProcess> {
        let out = self
            .runner
            .run_script(distro, &build_owner_probe_script(port), FAST_PROBE_TIMEOUT)
            .ok()?;
        if !out.success() {
            return None;
        }
        parse_probe_output(&out.stdout).owned_process(port)
    }

    /// Captures the distro's login-shell `PATH` only right before configuring
    /// or spawning `reind` (never on steady-state probes or healthy supervisor
    /// ticks, Opus P1-1 / Opus P2-3).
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
        self.apply_distro(distro, InstallPolicy::InstallOrUpgrade, on_change)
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
        self.apply_distro(distro, InstallPolicy::StartOnly, on_change)
    }

    fn apply_distro(
        &self,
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
            let allocated =
                allocate_port(&mut inner.config, distro, |p| self.runner.is_port_free(p));
            match allocated {
                Some(port) => {
                    let rt = inner.runtime.entry(distro.to_owned()).or_default();
                    rt.installing = true;
                    rt.error = None;
                    let cfg = inner.config.clone();
                    let _ = self.persist(&cfg);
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

        let outcome = self.apply_distro_inner(distro, port, policy);

        let snap = {
            let mut inner = self.lock();
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.installing = false;
            match &outcome {
                Ok((final_port, probe, health)) => {
                    rt.error = None;
                    rt.verified_healthy = true;
                    rt.health = Some(health.clone());
                    rt.owned_process = probe.owned_process(*final_port);
                    rt.staged_version = probe.reind_version.clone();
                    rt.probe = Some(probe.clone());
                    // Explicit user actions (Install / Retry / Update) reset
                    // restart backoff immediately; automatic supervisor starts
                    // preserve restart history until sustained health (GPT P2-11).
                    if policy == InstallPolicy::InstallOrUpgrade {
                        rt.backoff.reset();
                    } else {
                        rt.backoff.note_healthy(Instant::now());
                    }
                    let managed = inner.config.distros.entry(distro.to_owned()).or_default();
                    managed.port = *final_port;
                    managed.installed = true;
                    managed.desktop_supervised = !probe.systemd;
                    managed.version = Some(health.version.clone());
                    let cfg = inner.config.clone();
                    let _ = self.persist(&cfg);
                }
                Err(reason) => {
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

    fn apply_distro_inner(
        &self,
        distro: &str,
        initial_port: u16,
        policy: InstallPolicy,
    ) -> Result<(u16, DistroProbe, HealthInfo), String> {
        let mut port = initial_port;
        // Distinguish inconclusive probe failure from confirmed absence
        // (GPT P1-8): retry once with a minimal bounded identity probe, and on
        // failure return Err WITHOUT installing, rewriting the persisted port,
        // or restarting anything!
        let initial_probe = self.probe_distro_with_retry(distro, Some(port))?;
        let initial_verified_health =
            resolve_verified_health(self.runner.as_ref(), port, &initial_probe);
        let initial_verified = initial_verified_health.is_some();

        // Security check (GPT P0-2, GPT P0-4): if our persisted port is NOT
        // verified as THIS distro's `reind` (either nothing in Linux owns it, OR
        // a Windows process is shadowing the port in NAT mode so cryptographic
        // proof failed!) AND something is holding Windows `127.0.0.1:<port>`,
        // NEVER disclose the token or adopt that listener — reallocate a free
        // port or fail closed!
        if !initial_verified && !self.runner.is_port_free(port) {
            let new_port = {
                let mut inner = self.lock();
                let next = reallocate_port(&mut inner.config, distro, port, |p| {
                    self.runner.is_port_free(p)
                });
                if next.is_some() {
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
            InstallPolicy::InstallOrUpgrade => !matches!(
                initial_probe.reind_version.as_deref(),
                Some(ver) if !is_version_older(ver, &self.desktop_version)
            ),
        };
        let serving_needs_restart = policy == InstallPolicy::InstallOrUpgrade
            && initial_verified_health
                .as_ref()
                .is_some_and(|h| is_version_older(&h.version, &self.desktop_version));

        // Prepare phase (GPT P1-7, Opus P2-2): download & atomically stage the
        // new binary on disk BEFORE stopping/restarting any running daemon so
        // offline/download failures leave the existing daemon running and
        // untouched.
        let mut upgraded_binary = false;
        if disk_needs_download {
            self.install_binary(distro)?;
            upgraded_binary = true;
            let mut inner = self.lock();
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.staged_version = Some(self.desktop_version.clone());
        }

        let probe_after_install = if upgraded_binary {
            self.probe_distro_with_retry(distro, Some(port))?
        } else {
            initial_probe.clone()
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

        let current_verified_health =
            resolve_verified_health(self.runner.as_ref(), port, &probe_after_install);
        let already_verified = current_verified_health.is_some();
        let needs_upgrade_commit = upgraded_binary || serving_needs_restart;

        // Fast path: already verified healthy, no pending upgrade commit, and
        // (for systemd) service is active -> adopt immediately without
        // restarting, spawning a login shell, or interrupting anything.
        if already_verified
            && !needs_upgrade_commit
            && (policy == InstallPolicy::StartOnly || desired_name.is_none())
            && (!probe_after_install.systemd || probe_after_install.service_active)
        {
            if probe_after_install.systemd {
                self.ensure_keepalive(distro);
            }
            if let Some(health) = current_verified_health {
                return Ok((port, probe_after_install, health));
            }
        }

        // Commit-time idle check (GPT P1-7, Opus P2-2): re-check fresh health
        // RIGHT BEFORE committing a restart/shutdown of a running daemon (after
        // download finished!). Defer on active turns, running harness installs,
        // or unknown health (never interrupt active work; staged binary stays
        // on disk and retries when idle).
        if needs_upgrade_commit && (initial_verified || probe_after_install.listening_pid.is_some())
        {
            let commit_health =
                resolve_verified_health(self.runner.as_ref(), port, &probe_after_install);
            match commit_health {
                None => {
                    return Err(format!(
                        "cannot restart {distro} while daemon health is unknown; update is staged and will retry when idle"
                    ));
                }
                Some(h) if h.active_turns > 0 || h.running_installs > 0 => {
                    // Keep the serving daemon marked verified & UpdateAvailable so
                    // it stays connected and retries automatically once idle.
                    let mut inner = self.lock();
                    let rt = inner.runtime.entry(distro.to_owned()).or_default();
                    rt.verified_healthy = true;
                    rt.health = Some(h.clone());
                    rt.staged_version = expected_version.clone();
                    rt.probe = Some(probe_after_install.clone());
                    return Err(format!(
                        "cannot update {distro} while {} turn(s) and {} install(s) are active; update is staged and will retry when idle",
                        h.active_turns, h.running_installs
                    ));
                }
                Some(_) => {}
            }
        }

        // Capture login-shell PATH ONLY right here before configuring or
        // spawning `reind` (Opus P1-1 / Opus P2-3).
        let login_path = self.capture_login_path(distro);

        if probe_after_install.systemd {
            if needs_upgrade_commit && already_verified {
                let restart = build_systemd_restart_script(&reind_bin, port, login_path.as_deref());
                let out = self
                    .runner
                    .run_script(distro, &restart, CONFIGURE_TIMEOUT)?;
                if !out.success() {
                    return Err(format!(
                        "could not restart reind service in {distro}: {}",
                        out.failure_reason()
                    ));
                }
            } else {
                let configure = build_configure_script(
                    &reind_bin,
                    port,
                    desired_name.as_deref(),
                    true,
                    login_path.as_deref(),
                );
                let out = self
                    .runner
                    .run_script(distro, &configure, CONFIGURE_TIMEOUT)?;
                if !out.success() {
                    return Err(format!(
                        "could not install reind service in {distro}: {}",
                        out.failure_reason()
                    ));
                }
            }
            // Hold the distro open while the desktop runs so WSL never
            // idle-terminates the distro and its user systemd service (Opus P1-4).
            self.ensure_keepalive(distro);
        } else {
            let configure = build_configure_script(
                &reind_bin,
                port,
                desired_name.as_deref(),
                false,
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
            if needs_upgrade_commit
                && (already_verified || probe_after_install.listening_pid.is_some())
            {
                // Strict fail-closed Linux shutdown (GPT P0-5, GPT P1-6): only
                // signal the exact verified owned process (PID + start ticks +
                // exact executable + listening socket).
                let owned = probe_after_install.owned_process(port).or_else(|| {
                    self.lock()
                        .runtime
                        .get(distro)
                        .and_then(|rt| rt.owned_process.clone())
                        .filter(|o| o.port == port)
                });
                let Some(owned) = owned else {
                    return Err(format!(
                        "refusing to stop reind in {distro} on 127.0.0.1:{port}: process ownership could not be verified"
                    ));
                };
                self.stop_supervised_one(distro, Some(&owned));
                if !self.wait_for_port_stopped(port, WSL_STOP_WAIT_TIMEOUT) {
                    return Err(format!(
                        "previous reind in {distro} did not release 127.0.0.1:{port} before upgrade"
                    ));
                }
            }
            let still_running =
                resolve_verified_health(self.runner.as_ref(), port, &probe_after_install).is_some();
            if !still_running {
                let child =
                    self.runner
                        .spawn_daemon(distro, &reind_bin, port, login_path.as_deref())?;
                let mut inner = self.lock();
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
        // loopback listener against that distro's identity (GPT P0-4, GPT P1-6).
        let final_probe = self.probe_distro_with_retry(distro, Some(port))?;
        let health =
            resolve_verified_health(self.runner.as_ref(), port, &final_probe).ok_or_else(|| {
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

    fn ensure_keepalive(&self, distro: &str) {
        let needs_spawn = {
            let mut inner = self.lock();
            match inner.keepalives.get_mut(distro) {
                Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
                None => true,
            }
        };
        if !needs_spawn {
            return;
        }
        match self.runner.spawn_keepalive(distro) {
            Ok(child) => {
                let mut inner = self.lock();
                if let Some(mut old) = inner.keepalives.insert(distro.to_owned(), child) {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }
            Err(error) => {
                diagnostics::warn(&format!("could not keep WSL {distro} open: {error}"));
            }
        }
    }

    fn install_binary(&self, distro: &str) -> Result<(), String> {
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
    /// that lags `desktop_version` ONLY while it is idle (`active_turns == 0`).
    /// Never disrupts active turns or falls back to Windows on offline errors.
    pub fn upgrade_idle_managed(&self, on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync)) {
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
                    if status.state == DistroInstallState::UpdateAvailable {
                        Some((info.name.clone(), status.port))
                    } else {
                        None
                    }
                })
                .collect()
        };

        for (distro, port) in candidates {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            if let Some(p) = port {
                if let Some(health) = self.runner.probe_port_health(p) {
                    if health.active_turns > 0 || health.running_installs > 0 {
                        continue;
                    }
                }
            }
            if let Err(error) = self.install_distro(&distro, on_change) {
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
        let distros = if available {
            self.runner.list_distros().unwrap_or_default()
        } else {
            Vec::new()
        };

        let target = {
            let mut inner = self.lock();
            inner.available = available;
            inner.discovered = distros.clone();
            match resolve_wsl_only_target(available, &inner.config, &distros) {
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
                let (Some(port), Some(token), Some(journal_id)) = (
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
                    inner.active_primary_journal = Some(journal_id);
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

    /// Starts any previously desktop-managed WSL distributions whose daemons
    /// are not currently answering (for example non-systemd distros after a
    /// reboot or desktop relaunch, or a systemd distro after `wsl --terminate`).
    pub fn ensure_managed_running(&self, on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync)) {
        self.supervise_managed_once(Instant::now(), on_change);
    }

    /// One supervision pass (Opus P1-1, GPT P2-11, Opus P2-5):
    ///
    /// In the healthy steady state this performs ONLY an in-memory `try_wait`
    /// on managed children plus a cheap loopback proof/health HTTP check — ZERO
    /// `wsl.exe` spawns, ZERO login shells, and ZERO `/proc` scans. Full probes
    /// run only on state change (uptime reset, version change, missing cached
    /// identity, or restart).
    pub fn supervise_managed_once(
        &self,
        now: Instant,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) {
        struct ManagedCheck {
            distro: String,
            port: u16,
            wrapper_exited: bool,
            systemd: bool,
            cached_token: Option<String>,
            cached_journal: Option<String>,
            prev_health: Option<HealthInfo>,
            was_verified: bool,
        }

        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let managed: Vec<ManagedCheck> = {
            let mut inner = self.lock();
            if !inner.available {
                return;
            }
            let discovered_names: Vec<String> =
                inner.discovered.iter().map(|d| d.name.clone()).collect();
            let mut exited_children = Vec::new();
            for (name, child) in inner.supervised.iter_mut() {
                if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                    exited_children.push(name.clone());
                }
            }
            for name in &exited_children {
                inner.supervised.remove(name);
            }
            let mut exited_keepalives = Vec::new();
            for (name, child) in inner.keepalives.iter_mut() {
                if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                    exited_keepalives.push(name.clone());
                }
            }
            for name in &exited_keepalives {
                inner.keepalives.remove(name);
            }

            inner
                .config
                .distros
                .iter()
                .filter(|(name, rec)| {
                    rec.installed
                        && rec.port > 0
                        && discovered_names
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(name))
                })
                .map(|(name, rec)| {
                    let rt = inner.runtime.get(name);
                    let probe = rt.and_then(|r| r.probe.as_ref());
                    let wrapper_exited = exited_children.iter().any(|e| e == name)
                        || exited_keepalives.iter().any(|e| e == name);
                    ManagedCheck {
                        distro: name.clone(),
                        port: rec.port,
                        wrapper_exited,
                        systemd: probe.map(|p| p.systemd).unwrap_or(!rec.desktop_supervised),
                        cached_token: probe.and_then(|p| p.token.clone()),
                        cached_journal: probe.and_then(|p| p.journal_id.clone()),
                        prev_health: rt.and_then(|r| r.health.clone()),
                        was_verified: rt.is_some_and(|r| r.verified_healthy),
                    }
                })
                .collect()
        };

        for item in managed {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            let distro = item.distro;
            let port = item.port;

            // Cheap steady-state loopback check: zero `wsl.exe` spawns when
            // cached `(token, journal_id)` passes HMAC `/loopback-proof`!
            let verified_health = match (
                item.cached_token
                    .as_deref()
                    .filter(|t| !t.trim().is_empty()),
                item.cached_journal
                    .as_deref()
                    .filter(|j| !j.trim().is_empty()),
            ) {
                (Some(tok), Some(jid)) => match self.runner.verify_loopback_proof(port, tok, jid) {
                    ProofOutcome::Verified(h) => Some(h),
                    ProofOutcome::Unsupported => {
                        // Legacy pre-proof daemon: cheap `/healthz` check; only
                        // refresh `/proc` owner when health changes.
                        let h = self.runner.probe_port_health(port);
                        match h {
                            Some(health) if item.was_verified => {
                                let changed = item.prev_health.as_ref().is_none_or(|prev| {
                                    health.uptime_ms < prev.uptime_ms
                                        || health.version != prev.version
                                });
                                if changed {
                                    if let Some(owned) = self.probe_owner_only(&distro, port) {
                                        let mut inner = self.lock();
                                        let rt = inner.runtime.entry(distro.clone()).or_default();
                                        rt.owned_process = Some(owned);
                                        Some(health)
                                    } else {
                                        None
                                    }
                                } else {
                                    Some(health)
                                }
                            }
                            Some(health) => {
                                if let Some(owned) = self.probe_owner_only(&distro, port) {
                                    let mut inner = self.lock();
                                    let rt = inner.runtime.entry(distro.clone()).or_default();
                                    rt.owned_process = Some(owned);
                                    Some(health)
                                } else {
                                    None
                                }
                            }
                            None => None,
                        }
                    }
                    ProofOutcome::Failed => None,
                },
                _ => {
                    // No cached token/journal yet (e.g. fresh launch): check
                    // `/healthz` first; only probe distro if port is answering.
                    if self.runner.probe_port_health(port).is_some() {
                        if let Ok(probe) = self.probe_distro_with_retry(&distro, Some(port)) {
                            let h = resolve_verified_health(self.runner.as_ref(), port, &probe);
                            if h.is_some() {
                                let mut inner = self.lock();
                                let rt = inner.runtime.entry(distro.clone()).or_default();
                                rt.owned_process = probe.owned_process(port);
                                rt.staged_version = probe.reind_version.clone();
                                rt.probe = Some(probe);
                            }
                            h
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            };

            if let Some(health) = verified_health {
                let restarted_externally = item.prev_health.as_ref().is_some_and(|prev| {
                    health.uptime_ms < prev.uptime_ms || health.version != prev.version
                });
                let refreshed_owner = if restarted_externally {
                    self.probe_owner_only(&distro, port)
                } else {
                    None
                };
                if item.systemd && item.wrapper_exited {
                    self.ensure_keepalive(&distro);
                }
                let mut inner = self.lock();
                if let Some(rt) = inner.runtime.get_mut(&distro) {
                    rt.verified_healthy = true;
                    rt.health = Some(health);
                    if let Some(owned) = refreshed_owner {
                        rt.owned_process = Some(owned);
                    }
                    rt.backoff.note_healthy(now);
                }
                continue;
            }

            // Daemon is down or failed identity proof (e.g. listener swapped!).
            let (allowed, invalidated_snap) = {
                let mut inner = self.lock();
                let rt = inner.runtime.entry(distro.clone()).or_default();
                let was_verified = rt.verified_healthy;
                rt.verified_healthy = false;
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
            diagnostics::info(&format!(
                "restarting managed WSL daemon in {distro} (wrapper_exited={})",
                item.wrapper_exited
            ));
            if let Err(error) = self.start_distro(&distro, on_change) {
                diagnostics::warn(&format!(
                    "WSL supervisor restart failed for {distro}: {error}"
                ));
            }
        }
    }

    /// Verifies right before a WebSocket connect or redial that the listener
    /// answering on `distro`'s loopback port cryptographically proves knowledge
    /// of `distro`'s `(token, journal_id)`, returning fresh connection
    /// credentials or failing closed so a swapped/foreign listener can never
    /// receive the bearer token (GPT P0-4, Opus P2-1).
    pub fn connect_endpoint(
        &self,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslVerifiedEndpoint, String> {
        let (canonical_name, port, cached_token, cached_journal) = {
            let inner = self.lock();
            let entry = inner
                .config
                .distros
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(distro))
                .map(|(name, rec)| (name.clone(), rec.port));
            let Some((name, port)) = entry.filter(|(_, p)| *p > 0) else {
                return Err(format!("WSL distribution {distro} has no assigned port"));
            };
            let probe = inner.runtime.get(&name).and_then(|rt| rt.probe.as_ref());
            (
                name,
                port,
                probe.and_then(|p| p.token.clone()),
                probe.and_then(|p| p.journal_id.clone()),
            )
        };

        let (token, journal_id) = match (
            cached_token.filter(|t| !t.trim().is_empty()),
            cached_journal.filter(|j| !j.trim().is_empty()),
        ) {
            (Some(t), Some(j)) => (t, j),
            _ => {
                let probe = self.probe_distro_with_retry(&canonical_name, Some(port))?;
                let tok = probe
                    .token
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .ok_or_else(|| {
                        format!("WSL distribution {canonical_name} has no access token")
                    })?;
                let jid = probe
                    .journal_id
                    .clone()
                    .filter(|j| !j.trim().is_empty())
                    .ok_or_else(|| {
                        format!("WSL distribution {canonical_name} has no journal id")
                    })?;
                let mut inner = self.lock();
                let rt = inner.runtime.entry(canonical_name.clone()).or_default();
                rt.owned_process = probe.owned_process(port);
                rt.probe = Some(probe);
                (tok, jid)
            }
        };

        let verified_health = match self.runner.verify_loopback_proof(port, &token, &journal_id) {
            ProofOutcome::Verified(health) => Some(health),
            ProofOutcome::Unsupported => {
                // Legacy pre-proof 2.7.0 daemon: require both `/healthz` AND a
                // fresh `/proc` owner check inside this distro's PID namespace.
                let health = self.runner.probe_port_health(port);
                let owned = self.probe_owner_only(&canonical_name, port);
                match (health, owned) {
                    (Some(h), Some(o)) => {
                        let mut inner = self.lock();
                        let rt = inner.runtime.entry(canonical_name.clone()).or_default();
                        rt.owned_process = Some(o);
                        Some(h)
                    }
                    _ => None,
                }
            }
            ProofOutcome::Failed => None,
        };

        match verified_health {
            Some(health) => {
                let mut inner = self.lock();
                let rt = inner.runtime.entry(canonical_name.clone()).or_default();
                rt.verified_healthy = true;
                rt.health = Some(health);
                Ok(WslVerifiedEndpoint {
                    distro: canonical_name,
                    port,
                    ws_url: format!("ws://127.0.0.1:{port}/ws"),
                    token,
                    journal_id,
                })
            }
            None => {
                let snap = {
                    let mut inner = self.lock();
                    let rt = inner.runtime.entry(canonical_name.clone()).or_default();
                    rt.verified_healthy = false;
                    rt.health = None;
                    rt.backoff.note_unhealthy();
                    self.build_snapshot(&inner)
                };
                on_change(&snap);
                Err(format!(
                    "listener on 127.0.0.1:{port} failed identity proof for WSL {canonical_name}"
                ))
            }
        }
    }

    /// The journal id of the active WSL-only primary daemon, if WSL-only mode
    /// is serving as "this computer" in this session.
    pub fn active_primary_journal_id(&self) -> Option<String> {
        let (distro, port, cached) = {
            let inner = self.lock();
            let distro = inner.active_primary_distro.clone()?;
            let port = inner
                .config
                .distros
                .get(&distro)
                .map(|m| m.port)
                .filter(|p| *p > 0);
            (distro, port, inner.active_primary_journal.clone())
        };
        if cached.is_some() {
            return cached;
        }
        let probe = self.probe_distro(&distro, port).ok()?;
        if let Some(id) = probe.journal_id.clone() {
            self.lock().active_primary_journal = Some(id.clone());
            return Some(id);
        }
        None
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

    fn stop_supervised_one(&self, distro: &str, owner: Option<&OwnedProcess>) {
        // Coordinated fail-closed shutdown inside the distro FIRST so ONLY the
        // exact verified owned `reind` process (PID + start ticks + exe + argv
        // + socket) is signalled; ambiguous ownership sends NO Linux signal
        // (GPT P0-5).
        if let Some(owned) = owner {
            let script = build_stop_daemon_script(owned);
            let _ = self
                .runner
                .run_script(distro, &script, Duration::from_secs(8));
        }
        let child = self.lock().supervised.remove(distro);
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stops every desktop-supervised non-systemd WSL daemon and every systemd
    /// keepalive session on quit.
    pub fn stop_supervised(&self) {
        struct SupervisedTarget {
            distro: String,
            child: Child,
            owner: Option<OwnedProcess>,
        }
        self.stopping.store(true, Ordering::SeqCst);
        let (children, keepalives) = {
            let mut inner = self.lock();
            let children: Vec<SupervisedTarget> = std::mem::take(&mut inner.supervised)
                .into_iter()
                .map(|(distro, child)| {
                    let port = inner
                        .config
                        .distros
                        .get(&distro)
                        .map(|m| m.port)
                        .filter(|p| *p > 0);
                    let owner = inner.runtime.get(&distro).and_then(|rt| {
                        rt.owned_process.clone().or_else(|| {
                            port.and_then(|p| rt.probe.as_ref().and_then(|pr| pr.owned_process(p)))
                        })
                    });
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
                let script = build_stop_daemon_script(owned);
                let _ = self
                    .runner
                    .run_script(&distro, &script, Duration::from_secs(6));
            }
            let _ = child.kill();
            let _ = child.wait();
            diagnostics::info(&format!("stopped desktop-supervised reind in WSL {distro}"));
        }
        for mut child in keepalives {
            let _ = child.kill();
            let _ = child.wait();
        }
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
        let manager = Arc::new(WslManager::new(
            runner,
            config_path,
            desktop_version,
            platform::hostname(),
            signed_release,
        ));
        Self { manager }
    }

    pub fn stop_supervised(&self) {
        self.manager.stop_supervised();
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
    tauri::async_runtime::spawn_blocking(move || {
        let snap = manager.refresh();
        emit_state(&app, &snap);
        manager.ensure_managed_running(&|next| emit_state(&app, next));
        // Only run background upgrades when the desktop is not quitting; idle
        // check inside `upgrade_idle_managed` guarantees active turns are safe.
        manager.upgrade_idle_managed(&|next| emit_state(&app, next));

        let mut tick_count: u64 = 0;
        while !manager.stopping.load(Ordering::SeqCst) {
            std::thread::sleep(SUPERVISOR_TICK);
            if manager.stopping.load(Ordering::SeqCst) {
                break;
            }
            manager.supervise_managed_once(Instant::now(), &|next| emit_state(&app, next));
            tick_count = tick_count.wrapping_add(1);
            // Retry deferred idle upgrades every ~60 seconds.
            if tick_count % 12 == 0 {
                manager.upgrade_idle_managed(&|next| emit_state(&app, next));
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
) -> Result<WslStatusSnapshot, String> {
    let manager = state.manager.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = manager.install_distro(&distro, &|snap| emit_state(&handle, snap));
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

/// Cryptographically verifies `distro`'s loopback listener right before every
/// WebSocket connect and redial, returning a fresh `{ wsUrl, token, journalId }`
/// only when the listener proves ownership (GPT P0-4).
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
            bridge::open(endpoint)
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
                uptime_ms: 1000,
            }
        }
    }

    struct FakeWslRunner {
        available: Mutex<bool>,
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
        /// Number of upcoming probe scripts to time out/fail per distro.
        fail_probes_remaining: Mutex<HashMap<String, usize>>,
        /// Optional hook invoked right when `REIN_VERSION=` download runs (lets
        /// tests start a turn or harness install DURING download!).
        on_download: Mutex<Option<Box<dyn Fn(&str) + Send>>>,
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
                available: Mutex::new(true),
                distros: Mutex::new(distros),
                installed: Mutex::new(HashMap::new()),
                systemd: Mutex::new(HashSet::new()),
                distro_listeners: Mutex::new(HashMap::new()),
                external_listeners: Mutex::new(HashMap::new()),
                empty_tokens: Mutex::new(HashSet::new()),
                fail_install: Mutex::new(HashSet::new()),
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
        fn is_available(&self) -> bool {
            *self.available.lock().unwrap()
        }

        fn list_distros(&self) -> Result<Vec<WslDistroInfo>, String> {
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
                let listener = self
                    .distro_listeners
                    .lock()
                    .unwrap()
                    .get(distro)
                    .filter(|r| expected_port.is_none_or(|p| p == r.port))
                    .cloned();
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
                         service_active={}\n\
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
                        if !pid_str.is_empty() { "yes" } else { "no" },
                    ),
                    None => format!(
                        "reind_path=\n\
                         systemd={}\n\
                         service_active=no\n\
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

            if script.contains("service install") {
                if let Some(pos) = script.find("127.0.0.1:") {
                    let rest = &script[pos + 10..];
                    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(port) = digits.parse::<u16>() {
                        let ver = self
                            .installed
                            .lock()
                            .unwrap()
                            .get(distro)
                            .cloned()
                            .unwrap_or_else(|| "2.7.0".into());
                        self.distro_listeners.lock().unwrap().insert(
                            distro.to_owned(),
                            RunningFake::new(port, 1000 + u32::from(port), &ver),
                        );
                    }
                }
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
                    running_installs: r.running_installs,
                    uptime_ms: r.uptime_ms,
                })
        }

        fn verify_loopback_proof(
            &self,
            port: u16,
            expected_token: &str,
            expected_journal_id: &str,
        ) -> ProofOutcome {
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
                    running_installs: r.running_installs,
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
                running_installs: 0,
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

    #[test]
    fn detects_and_applies_update_when_distro_is_behind_desktop() {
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
            .insert("rein-test-1".into(), RunningFake::new(47801, 888, "2.6.0"));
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
    fn same_port_in_windows_and_linux_namespaces_fails_proof_and_reallocates() {
        // GPT P0-4 / Opus P2-1: BOTH a live Linux reind in rein-test-1 AND a
        // separate Windows process bind 127.0.0.1:47801 in their respective
        // namespaces. Because the Windows listener cannot answer the HMAC
        // challenge for rein-test-1's token+journal, refresh MUST withhold the
        // token and start_distro MUST reallocate to 47802!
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
                running_installs: 0,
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

        let started = mgr.start_distro("rein-test-1", &|_| {}).unwrap();
        assert_eq!(started.port, Some(47802));
        assert!(started.verified);
        let verified_ep = mgr.connect_endpoint("rein-test-1", &|_| {}).unwrap();
        assert_eq!(verified_ep.port, 47802);
        mgr.stop_supervised();
    }

    #[test]
    fn listener_swap_between_connect_and_redial_refuses_token_and_invalidates() {
        // GPT P0-4: initial connect_endpoint succeeds; then the daemon goes down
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
                running_installs: 0,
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
        // Opus P1-1: steady-state healthy ticks must run 0 wsl.exe scripts and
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
    fn upgrade_defers_commit_when_turn_or_install_starts_during_download_and_retries_staged() {
        // GPT P1-7 / Opus P2-2: daemon is idle when download begins, then a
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

        // Harness install finishes -> commits the ALREADY-STAGED binary with 0 re-downloads!
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut("rein-test-1")
            .unwrap()
            .running_installs = 0;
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
        // GPT P1-8: timed-out/failed probes MUST NOT assume reind is absent,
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
        // GPT P2-11 / Opus P2-5: a daemon that starts, passes startup health,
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
    #[ignore = "requires throwaway rein-test-sysd and rein-test-nosysd WSL distros and REIN_WSL_LOCAL_REIND"]
    fn e2e_throwaway_distros_systemd_and_non_systemd() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let runner = Arc::new(SystemWslRunner {
            signed_release: false,
        });
        assert!(runner.is_available(), "WSL must be available on Windows");

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(FILE_NAME);
        let mgr = WslManager::new(
            runner.clone(),
            config_path.clone(),
            "2.7.0".into(),
            "WORKBOX".into(),
            false,
        );

        assert_eq!(
            std::env::var("REIN_WSL_DISTRO_FILTER").as_deref(),
            Ok("rein-test-")
        );
        assert!(std::env::var_os("REIN_WSL_LOCAL_REIND").is_some());
        // 1. Discovery sees ONLY throwaway `rein-test-*` distros (via REIN_WSL_DISTRO_FILTER).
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

        // 2b. Live HMAC `/loopback-proof` verification (GPT P0-4): verify the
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
        for ep in [&sysd_ep, &nosysd_ep] {
            let grant = bridge::open(ep.clone()).unwrap();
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
            let n = socket.read(&mut buf).unwrap();
            assert!(
                buf[..n].starts_with(b"HTTP/1.1 101"),
                "WebSocket upgrade through {} bridge failed: {n} bytes",
                ep.distro
            );
            eprintln!(
                "E2E {} WebSocket authenticated via one-shot bridge",
                ep.distro
            );
        }
        // 3. Login-shell PATH propagation (Opus P2-3): both distros' running `reind`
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

        // 4. Systemd survival + recovery after `wsl.exe --terminate rein-test-sysd` (Opus P1-4).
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

        // 5. Coordinated non-systemd shutdown with live decoy processes (GPT P0-5):
        //    spawn a text-arg decoy and a wrapper shell whose cmdline carries
        //    `reind serve --bind 127.0.0.1:<nosysd_port>`. `stop_supervised`
        //    MUST stop our owned `reind` (zero orphan listener) while leaving
        //    BOTH decoy processes untouched!
        let decoy_spawn = runner
            .run_script(
                "rein-test-nosysd",
                &format!(
                    "nohup sh -c 'sleep 120; :' _ '/home/tester/.local/bin/reind serve --bind 127.0.0.1:{nosysd_port}' >/dev/null 2>&1 </dev/null & p1=$!\n\
                     nohup sh -c 'sleep 120; :' _ 'reind' 'serve' '--bind' '127.0.0.1:{nosysd_port}' >/dev/null 2>&1 </dev/null & p2=$!\n\
                     printf '%s %s\\n' \"$p1\" \"$p2\"\n"
                ),
                Duration::from_secs(10),
            )
            .expect("spawn decoys");
        let decoy_pids: Vec<&str> = decoy_spawn.stdout.split_whitespace().collect();
        assert_eq!(
            decoy_pids.len(),
            2,
            "expected two decoy PIDs, got {:?}",
            decoy_spawn.stdout
        );
        let (decoy1, decoy2) = (decoy_pids[0].to_owned(), decoy_pids[1].to_owned());
        eprintln!("E2E spawned decoy PIDs in rein-test-nosysd: {decoy1}, {decoy2}");

        mgr.stop_supervised();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            runner.probe_port_health(nosysd_port).is_none(),
            "non-systemd reind must not remain orphaned on port {nosysd_port} after stop_supervised"
        );
        let decoy_alive = runner
            .run_script(
                "rein-test-nosysd",
                &format!(
                    "a=0; b=0; kill -0 {decoy1} 2>/dev/null && a=1; kill -0 {decoy2} 2>/dev/null && b=1; \
                     kill -9 {decoy1} {decoy2} 2>/dev/null || true; printf '%s %s\\n' \"$a\" \"$b\""
                ),
                Duration::from_secs(10),
            )
            .expect("check decoy survival");
        assert_eq!(
            decoy_alive.stdout.trim(),
            "1 1",
            "both decoy processes must survive stop_supervised untouched (got {:?})",
            decoy_alive.stdout
        );
        eprintln!("E2E verified owned reind exited cleanly while both decoys survived!");

        // 6. Listener swap between connect and redial (GPT P0-4): bind an
        //    unrelated Windows HTTP listener forging `/healthz` on `nosysd_port`.
        //    (a) Redialling via `mgr.connect_endpoint` on the ALREADY-connected
        //        manager MUST fail closed (token never disclosed, verified=false).
        //    (b) Fresh `mgr2.refresh` also refuses to disclose token, and
        //        `mgr2.start_distro` reallocates to a fresh port passing HMAC proof.
        let fake_listener =
            TcpListener::bind(("127.0.0.1", nosysd_port)).expect("bind fake listener");
        let stop_fake = Arc::new(AtomicBool::new(false));
        let stop_fake_bg = stop_fake.clone();
        fake_listener.set_nonblocking(true).unwrap();
        let fake_thread = std::thread::spawn(move || {
            while !stop_fake_bg.load(Ordering::SeqCst) {
                if let Ok((mut stream, _)) = fake_listener.accept() {
                    let mut buf = [0_u8; 256];
                    let _ = stream.read(&mut buf);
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
        let _ = fake_thread.join();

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
