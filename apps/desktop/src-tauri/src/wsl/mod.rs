//! WSL management for the Windows desktop shell (ADR-164).
//!
//! Owns:
//! - Bounded WSL detection and distribution listing (`parse`, `runner`)
//! - Per-distribution stable loopback port allocation (`store`)
//! - One-click headless `reind` installation into every WSL distribution using
//!   the canonical `install.sh` (plus a dev-only local binary override)
//! - Process supervision for distributions without systemd while the desktop runs
//! - "Use WSL only" mode (like T3 Code's `wslOnly`), with clean fallback to
//!   the Windows sidecar and a one-line notice when WSL is unavailable
//! - Windows-to-WSL path translation (`paths`, `wslpath -u`)

pub mod parse;
pub mod paths;
pub mod runner;
pub mod scripts;
pub mod store;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::daemon::{DaemonEndpoint, EndpointKind};
use crate::diagnostics;
use crate::platform;

use self::parse::{WslDistroInfo, default_computer_name, is_version_older};
use self::runner::{
    CONFIGURE_TIMEOUT, INSTALL_TIMEOUT, PROBE_TIMEOUT, SystemWslRunner, WslRunner, sha256_hex,
};
use self::scripts::{
    DistroProbe, build_configure_script, build_install_local_binary_script,
    build_install_via_install_sh, build_probe_script, build_systemd_restart_script,
    parse_probe_output,
};
use self::store::{
    FILE_NAME, WslConfig, WslFallbackNotice, allocate_port, load_from, resolve_wsl_only_target,
    save_to,
};

/// Tauri event emitted whenever WSL status changes (install progress, updates,
/// fallback notices, WSL-only changes).
pub const EVENT_WSL_STATE: &str = "rein://wsl-state";

/// How long to wait for a newly started WSL daemon to answer `/healthz`.
const WSL_START_TIMEOUT: Duration = Duration::from_secs(20);
const WSL_POLL_INTERVAL: Duration = Duration::from_millis(200);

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

/// Runtime state for one distribution in memory.
#[derive(Clone, Debug, Default)]
struct DistroRuntime {
    installing: bool,
    error: Option<String>,
    probe: Option<DistroProbe>,
    healthy: bool,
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
}

/// Injectable WSL manager (tested directly with a fake [`WslRunner`]).
pub struct WslManager {
    runner: Arc<dyn WslRunner>,
    config_path: PathBuf,
    desktop_version: String,
    windows_host: String,
    signed_release: bool,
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
    /// stopped distribution that rein does not manage).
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
        let to_probe: Vec<(WslDistroInfo, Option<u16>, bool)> = {
            let mut inner = self.lock();
            inner.available = available;
            inner.discovered = discovered.clone();
            discovered
                .iter()
                .map(|d| {
                    let managed = inner.config.distros.get(&d.name);
                    let port = managed.map(|m| m.port).filter(|p| *p > 0);
                    let installed = managed.is_some_and(|m| m.installed);
                    (d.clone(), port, installed)
                })
                .collect()
        };

        let mut results: Vec<(String, bool, Option<DistroProbe>)> = Vec::new();
        for (distro, port, _installed) in to_probe {
            let healthy = port.is_some_and(|p| self.runner.is_port_healthy(p));
            // Only shell into distros that are already running (or whose port
            // answers), so refresh never boots a user's stopped distribution.
            let probe = if distro.running || healthy {
                self.probe_distro(&distro.name)
            } else {
                None
            };
            results.push((distro.name, healthy, probe));
        }

        let mut inner = self.lock();
        let mut config_dirty = false;
        for (name, healthy, probe) in results {
            if let Some(version) = probe.as_ref().and_then(|p| p.reind_version.as_ref()) {
                if let Some(managed) = inner.config.distros.get_mut(&name) {
                    if managed.version.as_deref() != Some(version.as_str()) {
                        managed.version = Some(version.clone());
                        config_dirty = true;
                    }
                }
            }
            let rt = inner.runtime.entry(name).or_default();
            rt.healthy = healthy;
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
        let port = managed.map(|m| m.port).filter(|p| *p > 0);
        let installed_version = probe
            .and_then(|p| p.reind_version.clone())
            .or_else(|| managed.and_then(|m| m.version.clone()));
        let is_installed = probe.and_then(|p| p.reind_path.as_ref()).is_some()
            || managed.is_some_and(|m| m.installed);
        let healthy = rt.is_some_and(|r| r.healthy);
        let installing = rt.is_some_and(|r| r.installing);
        let error = rt.and_then(|r| r.error.clone());
        let update_available = installed_version
            .as_deref()
            .is_some_and(|v| is_version_older(v, &self.desktop_version));

        let state = if installing {
            DistroInstallState::Installing
        } else if error.is_some() {
            DistroInstallState::Failed
        } else if !is_installed {
            DistroInstallState::NotInstalled
        } else if update_available {
            DistroInstallState::UpdateAvailable
        } else if healthy {
            DistroInstallState::Running
        } else {
            DistroInstallState::Stopped
        };

        let (ws_url, token) = if healthy {
            let url = port.map(|p| format!("ws://127.0.0.1:{p}/ws"));
            let tok = probe.and_then(|p| p.token.clone());
            (url, tok)
        } else {
            (None, None)
        };

        WslDistroStatus {
            name: info.name.clone(),
            is_default: info.is_default,
            running: info.running || healthy,
            wsl_version: info.wsl_version,
            state,
            installed_version,
            port,
            systemd: probe.is_some_and(|p| p.systemd),
            error,
            ws_url,
            token,
            journal_id: probe.and_then(|p| p.journal_id.clone()),
        }
    }

    fn probe_distro(&self, distro: &str) -> Option<DistroProbe> {
        let output = self
            .runner
            .run_script(distro, &build_probe_script(), PROBE_TIMEOUT)
            .ok()?;
        if !output.success() {
            return None;
        }
        Some(parse_probe_output(&output.stdout))
    }

    /// Installs (or updates/starts) `reind` in one distribution. Idempotent: if
    /// `reind` is already at `desktop_version` (or newer) and running on its
    /// assigned port, nothing is downloaded or restarted.
    pub fn install_distro(
        &self,
        distro: &str,
        on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync),
    ) -> Result<WslDistroStatus, String> {
        // Ensure we have an up-to-date distro list and allocate a stable port.
        let port = {
            let mut inner = self.lock();
            if inner.discovered.is_empty() && inner.available {
                if let Ok(list) = self.runner.list_distros() {
                    inner.discovered = list;
                }
            }
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.installing = true;
            rt.error = None;
            let port = allocate_port(&mut inner.config, distro, |p| self.runner.is_port_free(p))
                .ok_or_else(|| "no loopback port available for WSL distribution".to_owned())?;
            let cfg = inner.config.clone();
            let _ = self.persist(&cfg);
            let snap = self.build_snapshot(&inner);
            drop(inner);
            on_change(&snap);
            port
        };

        let outcome = self.install_distro_inner(distro, port);

        let snap = {
            let mut inner = self.lock();
            let rt = inner.runtime.entry(distro.to_owned()).or_default();
            rt.installing = false;
            match &outcome {
                Ok((probe, healthy)) => {
                    rt.error = None;
                    rt.healthy = *healthy;
                    rt.probe = Some(probe.clone());
                    let managed = inner.config.distros.entry(distro.to_owned()).or_default();
                    managed.port = port;
                    managed.installed = true;
                    managed.desktop_supervised = !probe.systemd;
                    managed.version = probe.reind_version.clone();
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

    fn install_distro_inner(&self, distro: &str, port: u16) -> Result<(DistroProbe, bool), String> {
        let initial_probe = self.probe_distro(distro).unwrap_or_default();
        let needs_binary = !matches!(
            initial_probe.reind_version.as_deref(),
            Some(ver) if !is_version_older(ver, &self.desktop_version)
        );
        let mut upgraded_binary = false;

        if needs_binary {
            self.install_binary(distro)?;
            upgraded_binary = true;
        }

        let probe_after_install = self.probe_distro(distro).ok_or_else(|| {
            format!("could not verify installed reind inside WSL distribution {distro}")
        })?;
        let reind_bin = probe_after_install.reind_path.clone().ok_or_else(|| {
            format!("reind binary was not found inside WSL distribution {distro} after install")
        })?;

        let desired_name = if probe_after_install.has_custom_name {
            None
        } else {
            Some(default_computer_name(distro, &self.windows_host))
        };

        let already_healthy = self.runner.is_port_healthy(port);

        if already_healthy
            && !upgraded_binary
            && desired_name.is_none()
            && (!probe_after_install.systemd || probe_after_install.service_active)
        {
            return Ok((probe_after_install, true));
        }

        if probe_after_install.systemd {
            if upgraded_binary && already_healthy {
                let restart = build_systemd_restart_script(&reind_bin, port);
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
                let configure =
                    build_configure_script(&reind_bin, port, desired_name.as_deref(), true);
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
        } else {
            let configure =
                build_configure_script(&reind_bin, port, desired_name.as_deref(), false);
            let out = self
                .runner
                .run_script(distro, &configure, CONFIGURE_TIMEOUT)?;
            if !out.success() {
                return Err(format!(
                    "could not configure reind in {distro}: {}",
                    out.failure_reason()
                ));
            }
            if upgraded_binary && already_healthy {
                self.stop_supervised_one(distro);
            }
            if !self.runner.is_port_healthy(port) {
                let child = self.runner.spawn_daemon(distro, &reind_bin, port)?;
                let mut inner = self.lock();
                if let Some(mut old) = inner.supervised.insert(distro.to_owned(), child) {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }
        }

        let healthy = self.wait_for_port_health(port, WSL_START_TIMEOUT);
        if !healthy {
            return Err(format!(
                "reind did not answer on 127.0.0.1:{port} inside {distro}"
            ));
        }

        // Re-probe to pick up the final token and journal id after startup.
        let final_probe = self.probe_distro(distro).unwrap_or(probe_after_install);
        Ok((final_probe, true))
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

    fn wait_for_port_health(&self, port: u16, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.runner.is_port_healthy(port) {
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
    /// desktop's version.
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
    /// Returns `None` when WSL-only is off OR when WSL fell back to Windows (in
    /// which case `fallback_notice` is recorded so the UI explains why).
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

        match self.install_distro(&target.name, on_change) {
            Ok(status) => {
                let port = status.port?;
                let token = status.token.unwrap_or_default();
                let journal_id = status.journal_id.clone();
                let snap = {
                    let mut inner = self.lock();
                    inner.active_primary_distro = Some(status.name.clone());
                    inner.active_primary_journal = journal_id;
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
    /// reboot or desktop relaunch).
    pub fn ensure_managed_running(&self, on_change: &(dyn Fn(&WslStatusSnapshot) + Send + Sync)) {
        let managed: Vec<(String, u16)> = {
            let inner = self.lock();
            if !inner.available {
                return;
            }
            let active_primary = inner.active_primary_distro.clone();
            let discovered_names: Vec<String> =
                inner.discovered.iter().map(|d| d.name.clone()).collect();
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
                        && active_primary
                            .as_deref()
                            .is_none_or(|p| !p.eq_ignore_ascii_case(name))
                })
                .map(|(name, rec)| (name.clone(), rec.port))
                .collect()
        };

        for (distro, port) in managed {
            if !self.runner.is_port_healthy(port) {
                let _ = self.install_distro(&distro, on_change);
            }
        }
    }

    /// The journal id of the active WSL-only primary daemon, if WSL-only mode
    /// is serving as "this computer" in this session.
    pub fn active_primary_journal_id(&self) -> Option<String> {
        let inner = self.lock();
        let distro = inner.active_primary_distro.clone()?;
        if let Some(id) = inner.active_primary_journal.clone() {
            return Some(id);
        }
        drop(inner);
        let probe = self.probe_distro(&distro)?;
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
            let _ = self.install_distro(distro, on_change);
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
                Some(DaemonEndpoint {
                    kind: EndpointKind::Wsl,
                    host_label: d.name.clone(),
                    ws_url: format!("ws://127.0.0.1:{port}/ws"),
                    token: d.token.unwrap_or_default(),
                    online: d.state == DistroInstallState::Running
                        || (d.state == DistroInstallState::UpdateAvailable && d.ws_url.is_some()),
                    distro: Some(d.name),
                })
            })
            .collect()
    }

    fn stop_supervised_one(&self, distro: &str) {
        let child = self.lock().supervised.remove(distro);
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stops every desktop-supervised non-systemd WSL daemon on quit.
    pub fn stop_supervised(&self) {
        let children: Vec<(String, Child)> = {
            let mut inner = self.lock();
            std::mem::take(&mut inner.supervised).into_iter().collect()
        };
        for (distro, mut child) in children {
            let _ = child.kill();
            let _ = child.wait();
            diagnostics::info(&format!("stopped desktop-supervised reind in WSL {distro}"));
        }
    }
}

/// Tauri managed state wrapping [`WslManager`].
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

/// Spawns a background task at startup to keep desktop-managed WSL distros
/// running and refresh initial WSL state.
pub fn spawn_background_reconcile(app: AppHandle) {
    let manager = app.state::<WslState>().manager.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let snap = manager.refresh();
        emit_state(&app, &snap);
        manager.ensure_managed_running(&|next| emit_state(&app, next));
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

    struct FakeWslRunner {
        available: Mutex<bool>,
        distros: Mutex<Vec<WslDistroInfo>>,
        installed: Mutex<HashMap<String, String>>,
        systemd: Mutex<HashSet<String>>,
        healthy_ports: Mutex<HashSet<u16>>,
        fail_install: Mutex<HashSet<String>>,
        scripts_run: Mutex<Vec<(String, String)>>,
    }

    impl FakeWslRunner {
        fn new(distros: Vec<WslDistroInfo>) -> Arc<Self> {
            Arc::new(Self {
                available: Mutex::new(true),
                distros: Mutex::new(distros),
                installed: Mutex::new(HashMap::new()),
                systemd: Mutex::new(HashSet::new()),
                healthy_ports: Mutex::new(HashSet::new()),
                fail_install: Mutex::new(HashSet::new()),
                scripts_run: Mutex::new(Vec::new()),
            })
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
                let out = match version {
                    Some(ver) => format!(
                        "reind_path=/home/user/.local/bin/reind\n\
                         reind_version=reind {ver}\n\
                         journal_id=jrn_{distro}\n\
                         token=tok_{distro}\n\
                         systemd={}\n\
                         service_active=yes\n\
                         has_custom_name=no\n",
                        if has_systemd { "yes" } else { "no" }
                    ),
                    None => format!(
                        "reind_path=\n\
                         systemd={}\n\
                         service_active=no\n\
                         has_custom_name=no\n",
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

            if script.contains("service install") {
                if let Some(pos) = script.find("127.0.0.1:") {
                    let rest = &script[pos + 10..];
                    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(port) = digits.parse::<u16>() {
                        self.healthy_ports.lock().unwrap().insert(port);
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
            _distro: &str,
            _reind_bin: &str,
            port: u16,
        ) -> Result<Child, String> {
            self.healthy_ports.lock().unwrap().insert(port);
            // Spawn a short harmless process (`true` on Unix, `cmd /c exit 0` on Windows)
            // so the test does not leave background processes running.
            #[cfg(unix)]
            let child = std::process::Command::new("true").spawn();
            #[cfg(windows)]
            let child = std::process::Command::new("cmd.exe")
                .args(["/c", "exit", "0"])
                .spawn();
            child.map_err(|e| e.to_string())
        }

        fn is_port_free(&self, port: u16) -> bool {
            !self.healthy_ports.lock().unwrap().contains(&port)
        }

        fn is_port_healthy(&self, port: u16) -> bool {
            self.healthy_ports.lock().unwrap().contains(&port)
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
    fn install_all_assigns_distinct_ports_and_is_idempotent() {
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

        // Re-running install skips download because version already matches.
        let before_scripts = runner.scripts_run.lock().unwrap().len();
        let _ = mgr.install_distro("rein-test-1", &|_| {}).unwrap();
        let added = &runner.scripts_run.lock().unwrap()[before_scripts..];
        assert!(
            added.iter().all(|(_, s)| !s.contains("REIN_VERSION=")),
            "idempotent re-install must not re-download matching version"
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
        let dir = tempfile::tempdir().unwrap();
        let mgr = WslManager::new(
            runner.clone(),
            dir.path().join(FILE_NAME),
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
    }
}
