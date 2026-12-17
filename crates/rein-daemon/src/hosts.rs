//! Host inventory: this machine plus any WSL distributions (ADR-019).
//!
//! A daemon is scoped to one host. When it runs on Windows it can still see
//! the WSL distributions installed on the machine, and when it runs inside WSL
//! the distribution itself is the host. Each entry gets its own stable id so
//! `machine:<id>` blobatar seeds never alias the Windows host with a distro.

use std::collections::HashSet;
use std::process::Command;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use rein_harness::Detection;
use rein_protocol::{HarnessKind, HostId, HostSummary, MachineHost, MachineHostKind};
use tokio::sync::broadcast;

use crate::harnesses::HarnessCatalog;

/// Pending host-list notices per receiver. Each one says only "re-read", so a
/// handful is plenty: a lagged receiver still sees a later notice.
const HOST_CHANGE_CAPACITY: usize = 8;

/// Resolved host inventory for one daemon.
#[derive(Clone)]
pub struct HostInventory {
    local: HostSummary,
    extra: Vec<HostSummary>,
    catalog: std::sync::Arc<dyn HarnessCatalog>,
    /// Hosts the account owner switched off in Connect (ADR-057), shared by
    /// every clone so the peer sync's update reaches the server and alerts.
    disabled: Arc<RwLock<HashSet<HostId>>>,
    /// The harnesses last found installed on this host; `None` until the
    /// first detection finishes. Detection runs each CLI's `--version`, so
    /// it is remembered here rather than repeated for every host listing.
    installed: Arc<RwLock<Option<Vec<HarnessKind>>>>,
    /// Fires when a switch changes the client host list, so every connected
    /// client re-reads it without waiting for a reconnect (ADR-057).
    changes: broadcast::Sender<()>,
    /// The name a person gave this computer (ADR-141), shared by every clone.
    /// `None` names it after its own host. [`crate::computer_name`] keeps it
    /// on disk and in step with rein-connect; this is the copy clients read.
    computer_name: Arc<RwLock<Option<String>>>,
}

impl HostInventory {
    /// Detects this host and any WSL distributions.
    pub fn detect(catalog: std::sync::Arc<dyn HarnessCatalog>) -> Self {
        let now = Utc::now();
        let distro = wsl_distro_name();
        let local_platform = local_platform(distro.as_deref());
        let local_id = if distro.is_some() {
            HostId::new(format!(
                "host_wsl_{}",
                slug(&distro.clone().unwrap_or_default())
            ))
        } else {
            HostId::new(format!("host_{}", slug(&hostname())))
        };

        let local = HostSummary {
            host_id: local_id.clone(),
            name: display_host_name(distro.as_deref()),
            platform: local_platform,
            online: true,
            last_seen: now,
            // Filled in by `summaries` from the installed harnesses.
            harnesses: Vec::new(),
            latency_ms: None,
            path: None,
            enabled: true,
            harnesses_detecting: false,
        };

        let mut extra = Vec::new();
        if cfg!(windows) {
            for distro in windows_wsl_distros() {
                let host_id = HostId::new(format!("host_wsl_{}", slug(&distro)));
                if host_id == local_id {
                    continue;
                }
                extra.push(HostSummary {
                    host_id,
                    name: distro.clone(),
                    platform: format!("wsl:{distro}"),
                    // Seeing a distro in `wsl.exe -l -q` does not prove a
                    // daemon is running inside it.
                    online: false,
                    last_seen: now,
                    harnesses: Vec::new(),
                    latency_ms: None,
                    path: None,
                    enabled: true,
                    harnesses_detecting: false,
                });
            }
        }

        Self {
            local,
            extra,
            catalog,
            disabled: Arc::default(),
            installed: Arc::default(),
            changes: broadcast::channel(HOST_CHANGE_CAPACITY).0,
            computer_name: Arc::default(),
        }
    }

    /// Replaces the detected local host id and name (embedders and tests that
    /// run several daemons on one machine).
    ///
    /// The platform is reset to this process's own OS: an overridden name is
    /// the local host, not a WSL distribution entry. Connect only publishes a
    /// host's name and kind, and the peer derives the host id from them, so a
    /// leftover `wsl:<distro>` platform would make the peer's id disagree
    /// with the id this daemon reports locally.
    pub fn with_local(mut self, id: HostId, name: impl Into<String>) -> Self {
        self.local.host_id = id;
        self.local.name = name.into();
        self.local.platform = local_platform(None);
        self
    }

    /// The id of the host this daemon process runs on.
    pub fn local_id(&self) -> HostId {
        self.local.host_id.clone()
    }

    /// The name of the host this daemon runs on: its host name, or its WSL
    /// distribution's. A computer nobody named goes by it (ADR-141).
    pub fn local_name(&self) -> &str {
        &self.local.name
    }

    /// The name this computer goes by on every device (ADR-141): the one a
    /// person gave it, or else [`Self::local_name`]. Host ids never follow
    /// it: they come from the host name, so renaming the computer moves no
    /// thread, share or switch.
    pub fn computer_name(&self) -> String {
        self.custom_computer_name()
            .unwrap_or_else(|| self.local.name.clone())
    }

    /// The name a person gave this computer, if any.
    pub fn custom_computer_name(&self) -> Option<String> {
        self.computer_name
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Names this computer (`None`: after its host again) and tells every
    /// connected client when that changes what it is called. Returns whether
    /// the name changed.
    pub fn set_computer_name(&self, name: Option<String>) -> bool {
        let before = self.computer_name();
        {
            let mut current = self
                .computer_name
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *current == name {
                return false;
            }
            *current = name;
        }
        if self.computer_name() == before {
            return false;
        }
        // No client connected is not an error: the next `hello` carries it.
        let _ = self.changes.send(());
        true
    }

    /// Whether `host` is the daemon's own host.
    pub fn is_local(&self, host: &HostId) -> bool {
        &self.local.host_id == host
    }

    /// Whether `host` is a known (but not necessarily reachable) host.
    pub fn contains(&self, host: &HostId) -> bool {
        self.is_local(host) || self.extra.iter().any(|entry| &entry.host_id == host)
    }

    /// Whether a known host is a WSL distribution entry rather than this host.
    pub fn is_remote_entry(&self, host: &HostId) -> bool {
        !self.is_local(host) && self.extra.iter().any(|entry| &entry.host_id == host)
    }

    /// Every host this daemon knows, with fresh `last_seen` and harness
    /// lists and each host's switch. This is the list reported to Connect, so
    /// a switched-off distribution stays listed there and can be switched on
    /// again.
    pub fn summaries(&self) -> Vec<HostSummary> {
        let now = Utc::now();
        let disabled = self.disabled_set();
        let mut local = self.local.clone();
        let installed_known = self
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        local.online = true;
        local.last_seen = now;
        local.harnesses = self.local_harnesses();
        local.enabled = !disabled.contains(&local.host_id);
        local.harnesses_detecting = !installed_known;

        let mut summaries = Vec::with_capacity(1 + self.extra.len());
        summaries.push(local);
        summaries.extend(self.extra.iter().cloned().map(|mut entry| {
            entry.last_seen = now;
            entry.enabled = !disabled.contains(&entry.host_id);
            entry
        }));
        summaries
    }

    /// The hosts a client is shown (`hello`, `list_hosts`).
    ///
    /// A WSL distribution switched off in Connect is left out. The daemon's
    /// own host is always listed, since a client needs it to talk to the
    /// daemon at all; it carries `enabled: false` instead and clients hide
    /// it (ADR-057).
    pub fn client_summaries(&self) -> Vec<HostSummary> {
        self.summaries()
            .into_iter()
            .filter(|summary| summary.enabled || self.is_local(&summary.host_id))
            .collect()
    }

    /// Whether the account owner left `host` switched on.
    pub fn is_enabled(&self, host: &HostId) -> bool {
        !self.disabled_set().contains(host)
    }

    /// Applies Connect's switches for this daemon's own machine. Returns
    /// whether anything changed.
    ///
    /// Connect names hosts by the name and kind this daemon reported, so the
    /// match is on those rather than on a derived id.
    pub fn apply_switches(&self, hosts: &[MachineHost]) -> bool {
        let mut off = HashSet::new();
        for summary in self.summaries() {
            let wsl = summary.platform.starts_with("wsl:");
            let switched_off = hosts.iter().any(|host| {
                !host.enabled
                    && host.name == summary.name
                    && (host.kind == MachineHostKind::Wsl) == wsl
            });
            if switched_off {
                off.insert(summary.host_id);
            }
        }
        let mut disabled = self
            .disabled
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *disabled == off {
            return false;
        }
        *disabled = off;
        drop(disabled);
        // No client connected is not an error: the next `hello` carries the
        // new list anyway.
        let _ = self.changes.send(());
        true
    }

    /// Notices that the client host list changed (a host switched on or
    /// off). Each notice means "re-read `client_summaries`"; a receiver that
    /// lagged still gets the newest one.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }

    fn disabled_set(&self) -> HashSet<HostId> {
        self.disabled
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Adds a WSL distribution entry, as a Windows daemon detects them.
    #[cfg(test)]
    pub(crate) fn with_wsl_entry(mut self, distro: &str) -> Self {
        self.extra.push(HostSummary {
            host_id: host_id_for(distro, Some(distro)),
            name: distro.to_owned(),
            platform: format!("wsl:{distro}"),
            online: false,
            last_seen: Utc::now(),
            harnesses: Vec::new(),
            latency_ms: None,
            path: None,
            enabled: true,
            harnesses_detecting: false,
        });
        self
    }

    /// The harnesses this host offers: the registered adapters whose CLI was
    /// found. Nothing is offered until the first detection answers, so a
    /// client is never shown a harness that may not be installed; clients
    /// re-read the list when detection fills it in.
    fn local_harnesses(&self) -> Vec<HarnessKind> {
        let available = self.catalog.available();
        let installed = self
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match installed.as_ref() {
            Some(installed) => available
                .into_iter()
                .filter(|kind| installed.contains(kind))
                .collect(),
            None => Vec::new(),
        }
    }

    /// Records which harnesses are installed on this host, as a detection
    /// found them. Returns whether the host list changed; when it did, every
    /// connected client is told to re-read it.
    pub fn set_installed(&self, kinds: impl IntoIterator<Item = HarnessKind>) -> bool {
        let mut next: Vec<HarnessKind> = kinds.into_iter().collect();
        next.sort_by_key(|kind| kind.slug());
        next.dedup();
        let before = self.local_harnesses();
        let known_before = self
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        {
            let mut installed = self
                .installed
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if installed.as_ref() == Some(&next) {
                return false;
            }
            *installed = Some(next);
        }
        // The first answer always counts: "none installed" is news after
        // "not detected yet", even though both list nothing.
        if known_before && self.local_harnesses() == before {
            return false;
        }
        // No client connected is not an error: the next `hello` carries the
        // new list anyway.
        let _ = self.changes.send(());
        true
    }

    /// Detects which registered harnesses are installed and records them.
    ///
    /// Each detection runs the CLI's `--version`, so this blocks; call it off
    /// the async runtime (`spawn_blocking`). The harnesses are probed side by
    /// side, so it takes as long as the slowest CLI rather than their sum.
    ///
    /// A CLI that is on disk but did not answer `--version` in time may only
    /// be slow (a wrapper's first run): it keeps its place when it was listed
    /// before, or when nothing is known yet (the first detection), and is
    /// left out only when an earlier detection found it missing.
    pub fn detect_installed(&self) -> bool {
        let catalog = &self.catalog;
        let detections: Vec<(HarnessKind, Detection)> = std::thread::scope(|scope| {
            let probes: Vec<_> = catalog
                .available()
                .into_iter()
                .map(|kind| scope.spawn(move || (kind, catalog.detect_install(kind))))
                .collect();
            probes
                .into_iter()
                .filter_map(|probe| probe.join().ok())
                .collect()
        });
        let installed: Vec<HarnessKind> = detections
            .iter()
            .filter(|(_, detection)| matches!(detection, Detection::Installed(_)))
            .map(|(kind, _)| *kind)
            .collect();
        let timed_out: Vec<HarnessKind> = detections
            .iter()
            .filter(|(_, detection)| matches!(detection, Detection::TimedOut))
            .map(|(kind, _)| *kind)
            .collect();
        self.set_detected(installed, &timed_out)
    }

    /// Records a detection's answer: the harnesses found installed, and the
    /// ones on disk whose `--version` did not answer in time. A timed-out
    /// one keeps its place when it was listed before, or when nothing is
    /// known yet; it is left out only when an earlier detection found it
    /// missing. Returns whether the host list changed.
    pub fn set_detected(
        &self,
        installed: impl IntoIterator<Item = HarnessKind>,
        timed_out: &[HarnessKind],
    ) -> bool {
        let known: Option<Vec<HarnessKind>> = self
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let kept = timed_out
            .iter()
            .copied()
            .filter(|kind| known.as_ref().is_none_or(|known| known.contains(kind)));
        self.set_installed(installed.into_iter().chain(kept))
    }

    /// The harnesses installed on this host, as the last detection found
    /// them; empty until the first detection answers.
    pub fn installed_harnesses(&self) -> Vec<HarnessKind> {
        self.local_harnesses()
    }

    /// Harnesses with an adapter in this daemon, installed or not.
    pub fn available_harnesses(&self) -> Vec<HarnessKind> {
        self.catalog.available()
    }

    /// Detection information for one harness on this host.
    pub fn install(&self, kind: HarnessKind) -> Option<rein_harness::HarnessInstall> {
        self.catalog.detect(kind)
    }
}

/// The id a daemon derives for a host that another daemon reported to connect
/// (`name`, plus the distribution name for a WSL host). It mirrors
/// [`HostInventory::detect`], so both sides agree on who `to_machine` names.
pub fn host_id_for(name: &str, distro: Option<&str>) -> HostId {
    match distro {
        Some(distro) => HostId::new(format!("host_wsl_{}", slug(distro))),
        None => HostId::new(format!("host_{}", slug(name))),
    }
}

/// The name of the host a daemon here runs on: the host name, or the WSL
/// distribution's inside WSL. A computer nobody named goes by it (ADR-141).
pub fn local_host_name() -> String {
    display_host_name(wsl_distro_name().as_deref())
}

/// The daemon host name, without domain decoration.
pub fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|value| value.trim().to_owned())
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".to_owned())
}

/// The WSL distribution name when this process runs inside WSL.
pub fn wsl_distro_name() -> Option<String> {
    if let Ok(value) = std::env::var("WSL_DISTRO_NAME") {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }

    if cfg!(target_os = "linux") {
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .or_else(|_| std::fs::read_to_string("/proc/version"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if release.contains("microsoft") || release.contains("wsl") {
            return Some(distro_from_os_release().unwrap_or_else(|| "wsl".to_owned()));
        }
    }
    None
}

/// Whether the process is running inside WSL.
pub fn is_wsl() -> bool {
    wsl_distro_name().is_some()
}

/// How long `wsl.exe -l -q` may take.
const WSL_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether a WSL distribution name belongs to an internal container or VM
/// helper rather than a user Linux distribution (ADR-179).
///
/// Kept as one rule so Windows host discovery and the desktop shell skip the
/// same non-user distributions (`docker-desktop`, `docker-desktop-data`,
/// `rancher-desktop*`, `podman-machine*`).
pub fn is_internal_wsl_distro(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "docker-desktop"
        || lower.starts_with("docker-desktop-")
        || lower == "rancher-desktop"
        || lower.starts_with("rancher-desktop-")
        || lower == "podman-machine"
        || lower.starts_with("podman-machine-")
}

/// Lists installed WSL distributions via `wsl.exe -l -q` on Windows.
///
/// `wsl.exe` writes UTF-16LE on most builds and UTF-8 on some, so the decoder
/// sniffs NUL bytes instead of assuming either. Internal container helper
/// distributions are filtered out.
pub fn windows_wsl_distros() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    // Bounded (ADR-125): `wsl.exe` can wait on a WSL service that is
    // starting or wedged; past the deadline it is ended and no distros are
    // listed.
    let output = crate::process_tree::run_bounded(
        Command::new("wsl.exe").args(["-l", "-q"]),
        None,
        WSL_LIST_TIMEOUT,
        Command::spawn,
    );
    let Ok(output) = output else {
        return Vec::new();
    };
    parse_wsl_quiet_list(&output.stdout)
}

/// Parses `wsl.exe -l -q` output, skipping blank lines and internal helper
/// distributions.
pub fn parse_wsl_quiet_list(bytes: &[u8]) -> Vec<String> {
    let text = decode_wsl_output(bytes);
    text.lines()
        .map(|line| line.trim_matches(|c: char| c == '\0' || c == '\u{feff}' || c.is_whitespace()))
        .filter(|line| !line.is_empty())
        .filter(|line| !is_internal_wsl_distro(line))
        .map(str::to_owned)
        .collect()
}

/// Lists all WSL distributions relevant to this process.
///
/// On Windows this shells out; inside WSL it reports the current distro. On
/// other platforms it is empty.
pub fn wsl_distros() -> Vec<String> {
    if cfg!(windows) {
        return windows_wsl_distros();
    }
    wsl_distro_name().into_iter().collect()
}

/// Decodes `wsl.exe` output, which may be UTF-16LE or UTF-8.
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.iter().filter(|byte| **byte == 0).count() > bytes.len() / 4 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn local_platform(distro: Option<&str>) -> String {
    if let Some(distro) = distro {
        return format!("wsl:{distro}");
    }
    if cfg!(target_os = "windows") {
        "windows".to_owned()
    } else if cfg!(target_os = "macos") {
        "macos".to_owned()
    } else if cfg!(target_os = "linux") {
        "linux".to_owned()
    } else {
        std::env::consts::OS.to_owned()
    }
}

fn display_host_name(distro: Option<&str>) -> String {
    match distro {
        Some(distro) => distro.to_owned(),
        None => hostname(),
    }
}

fn distro_from_os_release() -> Option<String> {
    let contents = std::fs::read_to_string("/etc/os-release").ok()?;
    for line in contents.lines() {
        if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
            let value = value.trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn slug(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harnesses::StaticHarnessCatalog;

    #[test]
    fn slugs_are_stable_and_lowercase() {
        assert_eq!(slug("Charks-Laptop"), "charks_laptop");
        assert_eq!(slug("Ubuntu 24.04"), "ubuntu_24_04");
        assert_eq!(slug(""), "");
    }

    #[test]
    fn utf16_output_is_decoded() {
        let text = "Ubuntu\r\nDebian\r\n";
        let units: Vec<u8> = text
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        assert_eq!(decode_wsl_output(&units), text);
        assert_eq!(decode_wsl_output(b"Ubuntu\n"), "Ubuntu\n");
    }

    #[test]
    fn internal_wsl_distros_are_filtered_out() {
        for internal in [
            "docker-desktop",
            "docker-desktop-data",
            "Docker-Desktop",
            "rancher-desktop",
            "rancher-desktop-data",
            "podman-machine-default",
            "Podman-Machine-2",
        ] {
            assert!(
                is_internal_wsl_distro(internal),
                "expected internal: {internal}"
            );
        }
        for user in [
            "Ubuntu",
            "Ubuntu-24.04",
            "Debian",
            "Arch",
            "docker-dev",
            "rein-test-1",
        ] {
            assert!(
                !is_internal_wsl_distro(user),
                "expected user distro: {user}"
            );
        }
        let raw = "\u{feff}Debian\r\ndocker-desktop\r\ndocker-desktop-data\r\nUbuntu\r\nrancher-desktop\r\npodman-machine-default\r\n";
        let utf16: Vec<u8> = raw
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        assert_eq!(parse_wsl_quiet_list(&utf16), vec!["Debian", "Ubuntu"]);
    }

    #[test]
    fn local_host_is_always_present_and_online() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let inventory = HostInventory::detect(catalog);
        let hosts = inventory.summaries();
        assert!(!hosts.is_empty());
        assert!(hosts[0].online);
        assert_eq!(hosts[0].host_id, inventory.local_id());
        assert!(inventory.is_local(&inventory.local_id()));
    }

    #[test]
    fn the_local_host_lists_only_installed_harnesses_once_detected() {
        use rein_harness::FakeHarness;
        let catalog = std::sync::Arc::new(
            StaticHarnessCatalog::new()
                .and(std::sync::Arc::new(FakeHarness::new()))
                .and(std::sync::Arc::new(
                    FakeHarness::undetected().with_kind(HarnessKind::Codex),
                )),
        );
        let inventory = HostInventory::detect(catalog);
        let local = |inventory: &HostInventory| {
            let mut harnesses = inventory.summaries()[0].harnesses.clone();
            harnesses.sort_by_key(|kind| kind.slug());
            harnesses
        };
        // Before detection answers, nothing is offered: a registered adapter
        // may have no CLI behind it.
        assert!(local(&inventory).is_empty());

        let mut notices = inventory.subscribe();
        assert!(inventory.detect_installed());
        assert_eq!(local(&inventory), vec![HarnessKind::ClaudeCode]);
        assert!(
            notices.try_recv().is_ok(),
            "clients re-read the filled-in list"
        );
        // The registered adapters are still reported as such.
        assert_eq!(inventory.available_harnesses().len(), 2);

        // The same answer again changes nothing and tells no one.
        assert!(!inventory.detect_installed());
        assert!(notices.try_recv().is_err());

        // An install found later (a harness-versions listing) shows up.
        assert!(inventory.set_installed([HarnessKind::Codex, HarnessKind::ClaudeCode]));
        assert_eq!(
            local(&inventory),
            vec![HarnessKind::ClaudeCode, HarnessKind::Codex]
        );
        // A kind with no adapter is never listed.
        assert!(!inventory.set_installed([
            HarnessKind::Codex,
            HarnessKind::ClaudeCode,
            HarnessKind::Opencode,
        ]));
        assert_eq!(local(&inventory).len(), 2);
    }

    #[test]
    fn a_cli_too_slow_to_report_its_version_is_not_uninstalled() {
        use rein_harness::FakeHarness;
        let codex = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = codex.account_limits();
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::with(std::sync::Arc::new(codex)));
        let inventory = HostInventory::detect(catalog);
        // At the first detection a slow CLI on disk counts as installed.
        limits.time_out_detect(true);
        inventory.detect_installed();
        assert_eq!(inventory.installed_harnesses(), vec![HarnessKind::Codex]);
        // Detected again, still slow: it stays.
        assert!(!inventory.detect_installed());
        assert_eq!(inventory.installed_harnesses(), vec![HarnessKind::Codex]);
        // Found missing, a later timeout does not bring it back.
        inventory.set_installed([]);
        inventory.detect_installed();
        assert!(inventory.installed_harnesses().is_empty());
        limits.time_out_detect(false);
        inventory.detect_installed();
        assert_eq!(inventory.installed_harnesses(), vec![HarnessKind::Codex]);
    }

    #[test]
    fn finding_nothing_installed_is_still_news() {
        use rein_harness::FakeHarness;
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::with(std::sync::Arc::new(
            FakeHarness::undetected(),
        )));
        let inventory = HostInventory::detect(catalog);
        let mut notices = inventory.subscribe();
        // The list stays empty, but it is now known to be empty.
        assert!(inventory.detect_installed());
        assert!(inventory.summaries()[0].harnesses.is_empty());
        assert!(notices.try_recv().is_ok());
        assert!(!inventory.detect_installed());
    }

    #[test]
    fn an_overridden_local_host_is_not_a_wsl_distro() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let id = HostId::new("host_relay_share_a");
        let inventory = HostInventory::detect(catalog).with_local(id.clone(), "relay-share-a");
        let local = inventory
            .summaries()
            .into_iter()
            .next()
            .expect("local host");
        assert_eq!(local.host_id, id);
        assert_eq!(local.name, "relay-share-a");
        assert!(!local.platform.starts_with("wsl:"));
        // Connect publishes only the name and kind; the peer derives its host
        // id from them, so the two views must agree.
        assert_eq!(host_id_for(&local.name, None), id);
    }

    fn connect_host(name: &str, kind: MachineHostKind, enabled: bool) -> MachineHost {
        MachineHost {
            id: format!("id-{name}"),
            name: name.into(),
            kind,
            distro: (kind == MachineHostKind::Wsl).then(|| name.to_owned()),
            enabled,
        }
    }

    #[test]
    fn a_switched_off_distro_leaves_the_client_list_but_not_connects() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let inventory = HostInventory::detect(catalog)
            .with_local(HostId::new("host_atlas"), "atlas")
            .with_wsl_entry("Ubuntu")
            .with_wsl_entry("Debian");
        let ubuntu = host_id_for("Ubuntu", Some("Ubuntu"));
        // A clone, as the server and the peer sync each hold one.
        let server_view = inventory.clone();
        assert!(inventory.apply_switches(&[
            connect_host("atlas", MachineHostKind::Host, true),
            connect_host("Ubuntu", MachineHostKind::Wsl, false),
            connect_host("Debian", MachineHostKind::Wsl, true),
        ]));

        let shown: Vec<HostId> = server_view
            .client_summaries()
            .into_iter()
            .map(|host| host.host_id)
            .collect();
        assert!(!shown.contains(&ubuntu), "{shown:?}");
        assert_eq!(shown.len(), 2);
        assert!(!server_view.is_enabled(&ubuntu));

        // Connect still hears about it, so it can be switched back on.
        let reported = server_view.summaries();
        let entry = reported
            .iter()
            .find(|host| host.host_id == ubuntu)
            .expect("still reported");
        assert!(!entry.enabled);

        // The same answer again changes nothing; switching it on restores it.
        assert!(!inventory.apply_switches(&[connect_host("Ubuntu", MachineHostKind::Wsl, false)]));
        assert!(inventory.apply_switches(&[connect_host("Ubuntu", MachineHostKind::Wsl, true)]));
        assert_eq!(server_view.client_summaries().len(), 3);
    }

    #[test]
    fn a_switch_change_notifies_every_clone_once() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let inventory = HostInventory::detect(catalog)
            .with_local(HostId::new("host_atlas"), "atlas")
            .with_wsl_entry("Ubuntu");
        // The server's forwarders subscribe through their own clone.
        let mut server_side = inventory.clone().subscribe();
        let off = [connect_host("Ubuntu", MachineHostKind::Wsl, false)];

        assert!(inventory.apply_switches(&off));
        assert!(server_side.try_recv().is_ok(), "a change is announced");
        // The same answer again is not news.
        assert!(!inventory.apply_switches(&off));
        assert!(server_side.try_recv().is_err(), "no change, no notice");

        assert!(inventory.apply_switches(&[connect_host("Ubuntu", MachineHostKind::Wsl, true)]));
        assert!(
            server_side.try_recv().is_ok(),
            "switching back on is announced"
        );
    }

    #[test]
    fn a_switched_off_local_host_stays_listed_as_disabled() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let inventory =
            HostInventory::detect(catalog).with_local(HostId::new("host_atlas"), "atlas");
        // A distro of the same name is a different host.
        inventory.apply_switches(&[connect_host("atlas", MachineHostKind::Wsl, false)]);
        assert!(inventory.is_enabled(&inventory.local_id()));

        inventory.apply_switches(&[connect_host("atlas", MachineHostKind::Host, false)]);
        let hosts = inventory.client_summaries();
        assert_eq!(hosts.len(), 1, "the daemon never drops its own host");
        assert_eq!(hosts[0].host_id, inventory.local_id());
        assert!(!hosts[0].enabled);
    }

    #[test]
    fn host_summary_reports_harnesses_detecting_until_first_detection_settles() {
        let catalog = std::sync::Arc::new(StaticHarnessCatalog::new());
        let inventory =
            HostInventory::detect(catalog).with_local(HostId::new("host_atlas"), "atlas");
        let mut notices = inventory.subscribe();

        let before = inventory.client_summaries();
        assert_eq!(before.len(), 1);
        assert!(before[0].harnesses.is_empty());
        assert!(
            before[0].harnesses_detecting,
            "before initial detection settles, harnesses_detecting must be true"
        );

        // Even when zero harnesses are installed, the first answer clears
        // `harnesses_detecting` and broadcasts a change so clients leave their
        // loading skeleton cleanly.
        assert!(inventory.set_installed(std::iter::empty()));
        assert!(notices.try_recv().is_ok());
        let after = inventory.client_summaries();
        assert!(after[0].harnesses.is_empty());
        assert!(!after[0].harnesses_detecting);
    }
}
