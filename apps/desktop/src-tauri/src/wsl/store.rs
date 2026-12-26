//! Persisted WSL settings, per-distro port allocation, and WSL-only selection
//! rules (ADR-179).
//!
//! Every rule here is pure and tested on all platforms.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::parse::WslDistroInfo;

/// Persisted file name under the app's configuration directory.
pub const FILE_NAME: &str = "wsl.json";

/// First loopback port assigned to a WSL distribution's `reind`.
///
/// Port `47800` belongs to the native Windows `reind` sidecar, so WSL
/// distributions start at `47801` and each gets its own stable port.
pub const WSL_PORT_START: u16 = 47801;

/// Highest loopback port assigned to a WSL distribution's `reind`.
pub const WSL_PORT_END: u16 = 47899;

/// Persisted desktop WSL configuration (`<app_config_dir>/wsl.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WslConfig {
    /// When true, the desktop uses the chosen WSL distribution's `reind` as
    /// "this computer" instead of starting the Windows `reind` sidecar.
    pub wsl_only: bool,
    /// Chosen distribution for WSL-only mode; `None` uses the WSL default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wsl_only_distro: Option<String>,
    /// Per-distribution state managed by the desktop app, keyed by distro name.
    pub distros: BTreeMap<String, ManagedDistro>,
}

/// Persisted metadata for one WSL distribution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ManagedDistro {
    /// Dedicated loopback port for this distribution's `reind`.
    pub port: u16,
    /// Whether the user installed rein into this distribution via the desktop.
    pub installed: bool,
    /// True when systemd was not running in the distribution and the desktop
    /// keeps `reind serve` alive while the desktop runs.
    pub desktop_supervised: bool,
    /// Last observed `reind` version in this distribution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Why WSL-only mode fell back to the Windows daemon on launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WslFallbackNotice {
    WslUnavailable,
    NoDistros,
    DistroMissing { distro: String },
    StartFailed { distro: String, detail: String },
}

/// Reads `<path>`, falling back to defaults when missing or unreadable.
///
/// A file this version cannot use is kept beside it, so the next save cannot
/// overwrite the distributions' ports ([`crate::settings::read_json`]).
pub fn load_from(path: &Path) -> WslConfig {
    crate::settings::read_json(path).unwrap_or_default()
}

/// Persists `config` atomically to `<path>`.
pub fn save_to(path: &Path, config: &WslConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(config)
        .map_err(|error| format!("could not encode WSL settings: {error}"))?;
    crate::settings::write_atomic(path, format!("{body}\n").as_bytes())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Returns the stable loopback port for `distro`, allocating a fresh unused
/// port in `WSL_PORT_START..=WSL_PORT_END` if none is assigned yet (or if the
/// stored port collides with another distribution).
pub fn allocate_port<F>(config: &mut WslConfig, distro: &str, is_port_free: F) -> Option<u16>
where
    F: Fn(u16) -> bool,
{
    let taken_by_others: HashSet<u16> = config
        .distros
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(distro))
        .map(|(_, record)| record.port)
        .filter(|port| *port >= WSL_PORT_START && *port <= WSL_PORT_END)
        .collect();

    if let Some(existing) = config.distros.get(distro) {
        if existing.port >= WSL_PORT_START
            && existing.port <= WSL_PORT_END
            && !taken_by_others.contains(&existing.port)
        {
            return Some(existing.port);
        }
    }

    // Require a port that is neither assigned to another distro nor occupied
    // externally on Windows right now (ADR-179). Never fall back to a busy
    // port, which could hand a WSL token to an unrelated listener.
    let chosen = (WSL_PORT_START..=WSL_PORT_END)
        .find(|port| !taken_by_others.contains(port) && is_port_free(*port))?;

    let entry = config.distros.entry(distro.to_owned()).or_default();
    entry.port = chosen;
    Some(chosen)
}

/// Allocates a fresh free port for `distro`, avoiding `exclude_port` (for
/// example when a previously persisted port is now occupied by an unrelated
/// process). Returns `None` if no free port remains.
pub fn reallocate_port<F>(
    config: &mut WslConfig,
    distro: &str,
    exclude_port: u16,
    is_port_free: F,
) -> Option<u16>
where
    F: Fn(u16) -> bool,
{
    let taken_by_others: HashSet<u16> = config
        .distros
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(distro))
        .map(|(_, record)| record.port)
        .filter(|port| *port >= WSL_PORT_START && *port <= WSL_PORT_END)
        .collect();

    let chosen = (WSL_PORT_START..=WSL_PORT_END).find(|port| {
        *port != exclude_port && !taken_by_others.contains(port) && is_port_free(*port)
    })?;

    let entry = config.distros.entry(distro.to_owned()).or_default();
    entry.port = chosen;
    Some(chosen)
}

/// Resolves which WSL distribution should serve as the desktop's primary
/// daemon when `config.wsl_only` is enabled, or returns the exact fallback
/// notice explaining why Windows must be used instead.
pub fn resolve_wsl_only_target(
    wsl_available: bool,
    config: &WslConfig,
    distros: &[WslDistroInfo],
) -> Result<WslDistroInfo, WslFallbackNotice> {
    if !wsl_available {
        return Err(WslFallbackNotice::WslUnavailable);
    }
    if distros.is_empty() {
        return Err(WslFallbackNotice::NoDistros);
    }
    if let Some(wanted) = config
        .wsl_only_distro
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return distros
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(wanted))
            .cloned()
            .ok_or_else(|| WslFallbackNotice::DistroMissing {
                distro: wanted.to_owned(),
            });
    }
    distros
        .iter()
        .find(|d| d.is_default)
        .or_else(|| distros.first())
        .cloned()
        .ok_or(WslFallbackNotice::NoDistros)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distro(name: &str, is_default: bool) -> WslDistroInfo {
        WslDistroInfo {
            name: name.into(),
            is_default,
            running: false,
            wsl_version: 2,
        }
    }

    #[test]
    fn allocates_distinct_stable_ports_per_distro() {
        let mut cfg = WslConfig::default();
        let p1 = allocate_port(&mut cfg, "Debian", |_| true).unwrap();
        let p2 = allocate_port(&mut cfg, "Ubuntu", |_| true).unwrap();
        let p3 = allocate_port(&mut cfg, "Arch", |p| p != 47803).unwrap();
        assert_eq!(p1, 47801);
        assert_eq!(p2, 47802);
        assert_eq!(p3, 47804);
        // Re-allocating for an existing distro returns the same port.
        assert_eq!(allocate_port(&mut cfg, "Debian", |_| false), Some(47801));
        assert_eq!(allocate_port(&mut cfg, "Ubuntu", |_| false), Some(47802));
    }

    #[test]
    fn resolves_collision_if_corrupt_config_shared_a_port() {
        let mut cfg = WslConfig::default();
        cfg.distros.insert(
            "Debian".into(),
            ManagedDistro {
                port: 47801,
                installed: true,
                ..Default::default()
            },
        );
        cfg.distros.insert(
            "Ubuntu".into(),
            ManagedDistro {
                port: 47801,
                installed: true,
                ..Default::default()
            },
        );
        let repaired = allocate_port(&mut cfg, "Ubuntu", |_| true).unwrap();
        assert_eq!(repaired, 47802);
    }

    #[test]
    fn allocate_port_fails_closed_when_all_ports_occupied_or_assigned() {
        let mut cfg = WslConfig::default();
        // Every port occupied externally -> must return None, never a busy port.
        assert_eq!(allocate_port(&mut cfg, "Ubuntu", |_| false), None);

        // Reallocation avoids the occupied saved port.
        cfg.distros.insert(
            "Ubuntu".into(),
            ManagedDistro {
                port: 47801,
                installed: true,
                ..Default::default()
            },
        );
        let moved = reallocate_port(&mut cfg, "Ubuntu", 47801, |p| p != 47801 && p != 47802);
        assert_eq!(moved, Some(47803));
        assert_eq!(cfg.distros["Ubuntu"].port, 47803);
    }

    #[test]
    fn selects_wsl_only_target_or_exact_fallback_reason() {
        let cfg = WslConfig {
            wsl_only: true,
            wsl_only_distro: None,
            ..Default::default()
        };
        assert_eq!(
            resolve_wsl_only_target(false, &cfg, &[]),
            Err(WslFallbackNotice::WslUnavailable)
        );
        assert_eq!(
            resolve_wsl_only_target(true, &cfg, &[]),
            Err(WslFallbackNotice::NoDistros)
        );

        let list = vec![distro("Ubuntu", false), distro("Debian", true)];
        assert_eq!(
            resolve_wsl_only_target(true, &cfg, &list).unwrap().name,
            "Debian"
        );

        let named = WslConfig {
            wsl_only: true,
            wsl_only_distro: Some("ubuntu".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_wsl_only_target(true, &named, &list).unwrap().name,
            "Ubuntu"
        );

        let missing = WslConfig {
            wsl_only: true,
            wsl_only_distro: Some("Fedora".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_wsl_only_target(true, &missing, &list),
            Err(WslFallbackNotice::DistroMissing {
                distro: "Fedora".into()
            })
        );
    }

    #[test]
    fn config_round_trips_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(load_from(&path), WslConfig::default());

        let mut cfg = WslConfig {
            wsl_only: true,
            wsl_only_distro: Some("Debian".into()),
            distros: BTreeMap::new(),
        };
        allocate_port(&mut cfg, "Debian", |_| true);
        cfg.distros.get_mut("Debian").unwrap().installed = true;
        save_to(&path, &cfg).unwrap();
        assert_eq!(load_from(&path), cfg);
    }

    #[test]
    fn a_damaged_config_is_set_aside_before_the_next_save() {
        for damaged in [&b""[..], b"\0\0\0\0", b"{\"trunc", b"\xff"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(FILE_NAME);
            fs::write(&path, damaged).unwrap();
            assert_eq!(load_from(&path), WslConfig::default());
            save_to(&path, &WslConfig::default()).unwrap();
            assert_eq!(
                crate::settings::set_aside_in(dir.path()),
                [damaged.to_vec()]
            );
            assert_eq!(load_from(&path), WslConfig::default());
        }
    }

    /// Going back a version and forward again keeps the ports.
    #[test]
    fn a_newer_versions_config_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let kept = dir.path().join("wsl.unread.json");
        let newer = br#"{"wslOnly":"Debian"}"#;
        fs::write(&path, newer).unwrap();
        for _ in 0..2 {
            assert_eq!(load_from(&path), WslConfig::default());
            assert_eq!(fs::read(&kept).unwrap(), newer);
        }
        fs::write(&kept, br#"{"wslOnly":true}"#).unwrap();
        assert!(load_from(&path).wsl_only);
        assert!(path.exists() && !kept.exists());

        // Saved in between: that one is used, the other stays.
        fs::write(&kept, newer).unwrap();
        assert!(load_from(&path).wsl_only);
        assert_eq!(fs::read(&kept).unwrap(), newer);
        assert!(crate::settings::set_aside_in(dir.path()).is_empty());
    }
}
