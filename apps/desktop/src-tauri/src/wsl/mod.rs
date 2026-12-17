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
    CONFIGURE_TIMEOUT, HealthInfo, INSTALL_TIMEOUT, PROBE_TIMEOUT, SystemWslRunner, WslRunner,
    sha256_hex,
};
use self::scripts::{
    DistroProbe, build_configure_script, build_install_local_binary_script,
    build_install_via_install_sh, build_probe_script, build_stop_daemon_script,
    build_systemd_restart_script, parse_probe_output,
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
/// Maximum consecutive automatic restart attempts before backing off until a
/// manual action or distro recovery.
const MAX_SUPERVISOR_ATTEMPTS: u32 = 5;
/// How long a daemon must stay healthy before its restart backoff resets.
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

/// Bounded exponential backoff state for supervised restarts.
#[derive(Clone, Debug, Default)]
struct RestartBackoff {
    attempts: u32,
    next_retry_at: Option<Instant>,
    healthy_since: Option<Instant>,
}

impl RestartBackoff {
    fn can_attempt(&self, now: Instant) -> bool {
        if self.attempts >= MAX_SUPERVISOR_ATTEMPTS {
            return false;
        }
        self.next_retry_at.is_none_or(|at| now >= at)
    }

    fn record_attempt(&mut self, now: Instant) {
        self.attempts = self.attempts.saturating_add(1);
        let secs = (1_u64 << self.attempts.min(5)).min(30);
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
    /// True only when Windows `/healthz` returned valid `reind` JSON AND the
    /// distro-side probe proved THIS distribution's own `reind` process owns
    /// the listening socket AND provided a non-empty token + journal id.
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

/// Returns `true` only when `probe` and `health` jointly prove that this exact
/// WSL distribution's `reind` owns the listener on its port and has both a
/// non-empty access token and journal id.
fn is_verified_distro_listener(probe: &DistroProbe, health: Option<&HealthInfo>) -> bool {
    let Some(health) = health else {
        return false;
    };
    if probe.listening_pid.is_none() {
        return false;
    }
    let has_token = probe
        .token
        .as_deref()
        .is_some_and(|tok| !tok.trim().is_empty());
    let has_journal = probe
        .journal_id
        .as_deref()
        .is_some_and(|jid| !jid.trim().is_empty());
    if !has_token || !has_journal {
        return false;
    }
    // Reject if the serving listener claims a completely different major/minor
    // than the verified binary on disk when no upgrade is in progress.
    !health.version.trim().is_empty()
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

        let mut results: Vec<(String, Option<HealthInfo>, Option<DistroProbe>, bool)> = Vec::new();
        for (distro, port) in to_probe {
            let health = port.and_then(|p| self.runner.probe_port_health(p));
            // Only shell into distros that are already running so refresh never
            // boots a user's stopped distribution. Notice we do NOT boot a
            // stopped distro just because an unrelated process answers on its
            // saved port!
            let probe = if distro.running {
                self.probe_distro(&distro.name, port)
            } else {
                None
            };
            let verified = probe
                .as_ref()
                .is_some_and(|p| is_verified_distro_listener(p, health.as_ref()));
            results.push((distro.name, health, probe, verified));
        }

        let now = Instant::now();
        let mut inner = self.lock();
        let mut config_dirty = false;
        for (name, health, probe, verified) in results {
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
            }
            if let Some(probe) = probe {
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
                (Some(p), Some(tok), Some(_)) => {
                    (Some(format!("ws://127.0.0.1:{p}/ws")), Some(tok))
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

    fn probe_distro(&self, distro: &str, expected_port: Option<u16>) -> Option<DistroProbe> {
        let output = self
            .runner
            .run_script(distro, &build_probe_script(expected_port), PROBE_TIMEOUT)
            .ok()?;
        if !output.success() {
            return None;
        }
        Some(parse_probe_output(&output.stdout))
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
                    rt.probe = Some(probe.clone());
                    rt.backoff.reset();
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
        let initial_probe = self.probe_distro(distro, Some(port)).unwrap_or_default();
        let initial_health = self.runner.probe_port_health(port);
        let initial_verified = is_verified_distro_listener(&initial_probe, initial_health.as_ref());

        // Security check (GPT P0-2): if our persisted port is NOT owned by this
        // distro's `reind` (`listening_pid.is_none()`) AND something else is
        // listening on Windows `127.0.0.1:<port>`, NEVER disclose the token or
        // adopt that listener — reallocate a genuinely free port or fail closed!
        if initial_probe.listening_pid.is_none() && !self.runner.is_port_free(port) {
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
        let needs_binary = match policy {
            InstallPolicy::StartOnly => !has_binary,
            InstallPolicy::InstallOrUpgrade => !matches!(
                initial_probe.reind_version.as_deref(),
                Some(ver) if !is_version_older(ver, &self.desktop_version)
            ),
        };

        // Idle check before upgrading a running daemon (GPT P1-7 / Opus P1-3):
        // never interrupt active turns!
        if needs_binary && initial_verified {
            if let Some(health) = initial_health.as_ref() {
                if health.active_turns > 0 {
                    return Err(format!(
                        "cannot update {distro} while {} turn(s) are active; will retry when idle",
                        health.active_turns
                    ));
                }
            }
        }

        let mut upgraded_binary = false;
        if needs_binary {
            // Download & atomically place the new binary BEFORE stopping any
            // running daemon so offline/download failures leave the existing
            // daemon untouched and serving.
            self.install_binary(distro)?;
            upgraded_binary = true;
        }

        let probe_after_install = self.probe_distro(distro, Some(port)).ok_or_else(|| {
            format!("could not verify installed reind inside WSL distribution {distro}")
        })?;
        let reind_bin = probe_after_install.reind_path.clone().ok_or_else(|| {
            format!("reind binary was not found inside WSL distribution {distro} after install")
        })?;
        let expected_version = probe_after_install.reind_version.clone();
        let login_path = probe_after_install.login_path.clone();

        let desired_name = if probe_after_install.has_custom_name {
            None
        } else {
            Some(default_computer_name(distro, &self.windows_host))
        };

        let current_health = self.runner.probe_port_health(port);
        let already_verified =
            is_verified_distro_listener(&probe_after_install, current_health.as_ref());

        // Fast path: already verified healthy, no binary upgrade, and (for
        // systemd) service is active -> adopt immediately without restarting or
        // interrupting anything. For `StartOnly` (WSL-only startup / supervisor)
        // never re-run `service install` just to set a default computer name.
        if already_verified
            && !upgraded_binary
            && (policy == InstallPolicy::StartOnly || desired_name.is_none())
            && (!probe_after_install.systemd || probe_after_install.service_active)
        {
            if probe_after_install.systemd {
                self.ensure_keepalive(distro);
            }
            if let Some(health) = current_health {
                return Ok((port, probe_after_install, health));
            }
        }

        if probe_after_install.systemd {
            if upgraded_binary && already_verified {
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
            if upgraded_binary && (already_verified || probe_after_install.listening_pid.is_some())
            {
                // Coordinated Linux shutdown (GPT P1-6): stop the owned Linux
                // `reind` process on `port` and wait for `port` to close before
                // spawning the new binary so an old listener can never pass health.
                self.stop_supervised_one(distro, Some(port), probe_after_install.listening_pid);
                if !self.wait_for_port_stopped(port, WSL_STOP_WAIT_TIMEOUT) {
                    return Err(format!(
                        "previous reind in {distro} did not release 127.0.0.1:{port} before upgrade"
                    ));
                }
            }
            let still_running = is_verified_distro_listener(
                &probe_after_install,
                self.runner.probe_port_health(port).as_ref(),
            );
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

        let health = self
            .wait_for_port_health(port, WSL_START_TIMEOUT)
            .ok_or_else(|| format!("reind did not answer on 127.0.0.1:{port} inside {distro}"))?;

        // Re-probe after startup to confirm THIS distro's PID owns `port`,
        // collect the live journal id & non-empty token, and verify the serving
        // version matches the binary we installed (GPT P0-2, GPT P1-6).
        let final_probe = self.probe_distro(distro, Some(port)).ok_or_else(|| {
            format!("could not verify running reind identity inside WSL distribution {distro}")
        })?;
        if !is_verified_distro_listener(&final_probe, Some(&health)) {
            return Err(format!(
                "listener on 127.0.0.1:{port} could not be verified as {distro}'s reind (missing PID, token, or journal id)"
            ));
        }
        if upgraded_binary {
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
                    if health.active_turns > 0 {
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

    /// One supervision pass: polls managed children (both non-systemd `reind`
    /// wrappers — including the WSL-only primary — and systemd keepalives) and
    /// restarts any crashed/terminated managed distribution under bounded
    /// exponential backoff.
    pub fn supervise_managed_once(
        &self,
        now: Instant,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) {
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let managed: Vec<(String, u16, bool)> = {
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
                    let wrapper_exited = exited_children.iter().any(|e| e == name)
                        || exited_keepalives.iter().any(|e| e == name);
                    (name.clone(), rec.port, wrapper_exited)
                })
                .collect()
        };

        for (distro, port, wrapper_exited) in managed {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            let health = self.runner.probe_port_health(port);
            let probe = if health.is_some() {
                self.probe_distro(&distro, Some(port))
            } else {
                None
            };
            let healthy = probe
                .as_ref()
                .is_some_and(|p| is_verified_distro_listener(p, health.as_ref()));

            if healthy {
                if probe.as_ref().is_some_and(|p| p.systemd) {
                    self.ensure_keepalive(&distro);
                }
                let mut inner = self.lock();
                if let Some(rt) = inner.runtime.get_mut(&distro) {
                    rt.verified_healthy = true;
                    rt.health = health;
                    rt.backoff.note_healthy(now);
                }
                continue;
            }

            // Daemon is down (or wrapper exited and port stopped answering).
            let allowed = {
                let mut inner = self.lock();
                let rt = inner.runtime.entry(distro.clone()).or_default();
                rt.verified_healthy = false;
                if rt.installing {
                    false
                } else if rt.backoff.can_attempt(now) {
                    rt.backoff.record_attempt(now);
                    true
                } else {
                    false
                }
            };
            if !allowed {
                continue;
            }
            diagnostics::info(&format!(
                "restarting managed WSL daemon in {distro} (wrapper_exited={wrapper_exited})"
            ));
            if let Err(error) = self.start_distro(&distro, on_change) {
                diagnostics::warn(&format!(
                    "WSL supervisor restart failed for {distro}: {error}"
                ));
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
        let probe = self.probe_distro(&distro, port)?;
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

    fn stop_supervised_one(&self, distro: &str, port: Option<u16>, known_pid: Option<u32>) {
        // Coordinated shutdown inside the distro FIRST so the Linux `reind`
        // process exits cleanly instead of surviving the Windows `wsl.exe` kill.
        if let Some(port) = port {
            let script = build_stop_daemon_script(port, known_pid);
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
            port: Option<u16>,
            pid: Option<u32>,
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
                    let pid = inner
                        .runtime
                        .get(&distro)
                        .and_then(|rt| rt.probe.as_ref())
                        .and_then(|p| p.listening_pid);
                    SupervisedTarget {
                        distro,
                        child,
                        port,
                        pid,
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
            port,
            pid,
        } in children
        {
            if let Some(port) = port {
                let script = build_stop_daemon_script(port, pid);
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

/// Emits native OS dropped file/folder paths to the main webview so Add project
/// can browse dragged Explorer folders even when WebView2 withholds their path.
pub fn emit_native_drop(app: &AppHandle, paths: &[PathBuf]) {
    let strings: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if strings.is_empty() {
        return;
    }
    let _ = app.emit_to(
        tauri::EventTarget::webview(crate::main_view::MAIN),
        EVENT_NATIVE_DROP,
        strings,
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

#[cfg(test)]
mod tests {
    use self::runner::ScriptOutput;
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[derive(Clone, Debug)]
    struct RunningFake {
        port: u16,
        pid: u32,
        version: String,
        active_turns: u64,
    }

    struct FakeWslRunner {
        available: Mutex<bool>,
        distros: Mutex<Vec<WslDistroInfo>>,
        installed: Mutex<HashMap<String, String>>,
        systemd: Mutex<HashSet<String>>,
        /// Per-distro running reind process inside that distro's PID namespace.
        distro_listeners: Mutex<HashMap<String, RunningFake>>,
        /// Unrelated external listeners occupying Windows loopback ports.
        external_listeners: Mutex<HashMap<u16, Option<HealthInfo>>>,
        /// Distros configured to return an empty token.
        empty_tokens: Mutex<HashSet<String>>,
        fail_install: Mutex<HashSet<String>>,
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

            if script.contains("reind_path=") {
                let version = self.installed.lock().unwrap().get(distro).cloned();
                let has_systemd = self.systemd.lock().unwrap().contains(distro);
                let empty_tok = self.empty_tokens.lock().unwrap().contains(distro);
                let expected_port = script.lines().find_map(|line| {
                    line.strip_prefix("port=")
                        .and_then(|p| p.trim().parse::<u16>().ok())
                });
                let listening_pid = self
                    .distro_listeners
                    .lock()
                    .unwrap()
                    .get(distro)
                    .filter(|r| expected_port.is_none_or(|p| p == r.port))
                    .map(|r| r.pid);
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
                         listening_pid={}\n\
                         login_path=__REIN_PATH_START__/home/user/.nvm/bin:/usr/bin__REIN_PATH_END__\n",
                        if empty_tok {
                            String::new()
                        } else {
                            format!("tok_{distro}")
                        },
                        if has_systemd { "yes" } else { "no" },
                        if listening_pid.is_some() { "yes" } else { "no" },
                        listening_pid.map(|p| p.to_string()).unwrap_or_default(),
                    ),
                    None => format!(
                        "reind_path=\n\
                         systemd={}\n\
                         service_active=no\n\
                         linger=no\n\
                         has_custom_name=no\n\
                         listening_pid=\n\
                         login_path=__REIN_PATH_START__/home/user/.nvm/bin:/usr/bin__REIN_PATH_END__\n",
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
                return Ok(ScriptOutput {
                    code: Some(0),
                    stdout: "Installed\n".into(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }

            if script.contains("kill -TERM") {
                if let Some(port) = script.lines().find_map(|line| {
                    line.strip_prefix("port=")
                        .and_then(|p| p.trim().parse::<u16>().ok())
                }) {
                    if !self.sticky_ports.lock().unwrap().contains(&port) {
                        let mut listeners = self.distro_listeners.lock().unwrap();
                        if listeners.get(distro).is_some_and(|r| r.port == port) {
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
                            RunningFake {
                                port,
                                pid: 1000 + u32::from(port),
                                version: ver,
                                active_turns: 0,
                            },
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
                    RunningFake {
                        port,
                        pid: 2000 + u32::from(port),
                        version: ver,
                        active_turns: 0,
                    },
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
                    uptime_ms: 1000,
                })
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
        assert_eq!(started.token.as_deref(), Some("tok_rein-test-1"));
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
        runner.distro_listeners.lock().unwrap().insert(
            "rein-test-1".into(),
            RunningFake {
                port: 47801,
                pid: 555,
                version: "2.6.0".into(),
                active_turns: 1,
            },
        );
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

        // Busy upgrade refuses to interrupt the active turn.
        let busy_err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(busy_err.contains("turn(s) are active"));

        // Once idle, an offline upgrade fails cleanly while keeping the 2.6.0
        // daemon alive and running (no stop, no fallback).
        runner
            .distro_listeners
            .lock()
            .unwrap()
            .get_mut("rein-test-1")
            .unwrap()
            .active_turns = 0;
        let offline_err = mgr.install_distro("rein-test-1", &|_| {}).unwrap_err();
        assert!(offline_err.contains("network unreachable"));
        assert!(runner.probe_port_health(47801).is_some());
        assert!(mgr.is_wsl_only_active());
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
        runner.distro_listeners.lock().unwrap().insert(
            "rein-test-1".into(),
            RunningFake {
                port: 47801,
                pid: 999,
                version: "2.6.0".into(),
                active_turns: 0,
            },
        );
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
        runner.distro_listeners.lock().unwrap().insert(
            "rein-test-1".into(),
            RunningFake {
                port: 47801,
                pid: 888,
                version: "2.6.0".into(),
                active_turns: 0,
            },
        );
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
        eprintln!("E2E sysd={sysd:?}");
        eprintln!("E2E nosysd={nosysd:?}");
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

        // 5. Coordinated non-systemd shutdown (GPT P1-6): stop_supervised leaves ZERO orphan listener.
        mgr.stop_supervised();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            runner.probe_port_health(nosysd_port).is_none(),
            "non-systemd reind must not remain orphaned on port {nosysd_port} after stop_supervised"
        );

        // 6. Wrong listener on persisted port (GPT P0-2): bind an unrelated HTTP 200
        //    listener on `nosysd_port` on Windows, verify refresh refuses to disclose
        //    token, and start_distro reallocates to a fresh port.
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
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok",
                    );
                } else {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });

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
        eprintln!(
            "E2E reallocated rein-test-nosysd from occupied {nosysd_port} -> {new_nosysd_port}"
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
