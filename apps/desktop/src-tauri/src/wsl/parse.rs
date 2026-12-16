//! Pure parsing and formatting helpers for WSL distributions (ADR-164).
//!
//! Kept free of OS calls so every rule runs under unit tests on Linux, macOS
//! and Windows alike.

use semver::Version;
use serde::{Deserialize, Serialize};

/// One user WSL distribution reported by `wsl.exe -l -v`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistroInfo {
    pub name: String,
    pub is_default: bool,
    pub running: bool,
    pub wsl_version: u8,
}

/// Decodes `wsl.exe` output, which is UTF-16LE on most Windows builds and
/// UTF-8 on a few, stripping any leading UTF-8/UTF-16 BOM.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    let has_utf16_bom = bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe;
    let likely_utf16 = has_utf16_bom
        || (bytes.len() >= 2 && bytes.iter().filter(|byte| **byte == 0).count() > bytes.len() / 4);
    let text = if likely_utf16 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// Whether `name` is an internal container or VM helper distribution rather
/// than a user Linux distribution.
///
/// Mirrors `rein_daemon::hosts::is_internal_wsl_distro` so the daemon and
/// desktop shell agree on every distribution.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_internal_distro(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "docker-desktop"
        || lower.starts_with("docker-desktop-")
        || lower == "rancher-desktop"
        || lower.starts_with("rancher-desktop-")
        || lower == "podman-machine"
        || lower.starts_with("podman-machine-")
}

/// Whether `name` is a safe WSL distribution name (no path separators, control
/// characters, or `.`/`..` traversal segments).
pub fn is_valid_distro_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.starts_with(' ') || name.ends_with(' ') {
        return false;
    }
    name.chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | ' '))
}

/// Parses `wsl.exe -l -v` output into user distributions.
///
/// Skips the localized header line (`NAME  STATE  VERSION`), filters out
/// internal helper distributions (`docker-desktop`, `rancher-desktop*`,
/// `podman-machine*`) and invalid names, and records default, running state
/// and WSL version (`1` or `2`).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_wsl_list_verbose(bytes: &[u8]) -> Vec<WslDistroInfo> {
    let text = decode_wsl_output(bytes);
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.trim_matches(|ch: char| ch == '\0' || ch == '\r' || ch == '\u{feff}'))
        .filter(|line| !line.trim().is_empty())
        .collect();

    let mut distros = Vec::new();
    for line in &lines {
        let trimmed_start = line.trim_start();
        if trimmed_start.to_ascii_lowercase().starts_with("wsl:") {
            continue;
        }
        let (is_default, rest) = match trimmed_start.strip_prefix('*') {
            Some(after) => (true, after.trim()),
            None => (false, trimmed_start.trim()),
        };

        let fields = split_columns(rest);
        if fields.len() < 3 {
            continue;
        }
        let name = fields[0].trim();
        let state = fields[fields.len() - 2].trim();
        let version_str = fields[fields.len() - 1].trim();
        let Ok(wsl_version) = version_str.parse::<u8>() else {
            continue;
        };
        if wsl_version != 1 && wsl_version != 2 {
            continue;
        }
        if !is_valid_distro_name(name) || is_internal_distro(name) {
            continue;
        }
        let running = state.eq_ignore_ascii_case("running");
        distros.push(WslDistroInfo {
            name: name.to_owned(),
            is_default,
            running,
            wsl_version,
        });
    }
    distros
}

/// Splits a `wsl.exe -l -v` row on runs of two or more spaces so distro names
/// containing single spaces (like `Ubuntu 24.04`) stay intact.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_columns(line: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b' ' {
            let space_start = i;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            if i - space_start >= 2 {
                let piece = line[start..space_start].trim();
                if !piece.is_empty() {
                    fields.push(piece);
                }
                start = i;
            }
        } else {
            i += 1;
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        fields.push(tail);
    }
    fields
}

/// Extracts the semver string from `reind --version` output (e.g. `reind 2.7.0`).
pub fn parse_reind_version(output: &str) -> Option<String> {
    let line = output.lines().find(|line| !line.trim().is_empty())?.trim();
    let candidate = line.split_whitespace().last()?.trim_start_matches('v');
    Version::parse(candidate).ok().map(|v| v.to_string())
}

/// Whether `installed` is strictly older than `target` as semver.
pub fn is_version_older(installed: &str, target: &str) -> bool {
    let (Ok(installed), Ok(target)) = (
        Version::parse(installed.trim_start_matches('v')),
        Version::parse(target.trim_start_matches('v')),
    ) else {
        return false;
    };
    installed < target
}

/// Default computer name for a WSL distribution installed by the Windows
/// desktop app (ADR-141): `<distro> (<windows_host>)`, bounded to 64 Unicode
/// scalar values and 120 UTF-8 bytes with no control characters.
pub fn default_computer_name(distro: &str, windows_host: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let distro = clean(distro);
    let host = clean(windows_host);
    let raw = if host.is_empty() || host.eq_ignore_ascii_case("this machine") || host == distro {
        distro
    } else {
        format!("{distro} ({host})")
    };
    truncate_computer_name(&raw)
}

fn truncate_computer_name(name: &str) -> String {
    let mut out = String::new();
    for (chars, ch) in name.chars().enumerate() {
        if chars >= 64 || out.len() + ch.len_utf8() > 120 {
            break;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_utf16_verbose_list_and_skips_internal_distros() {
        let sample = "\
wsl: Unknown key 'wsl2.autoMemoryReclaim' in C:\\Users\\alice\\.wslconfig:12\r\n\
  NAME                   STATE           VERSION\r\n\
* Debian                 Running         2\r\n\
  docker-desktop         Stopped         2\r\n\
  docker-desktop-data    Stopped         2\r\n\
  rancher-desktop        Running         2\r\n\
  rancher-desktop-data   Stopped         2\r\n\
  podman-machine-default Stopped         2\r\n\
  Ubuntu 24.04           Stopped         2\r\n\
  Legacy                 Stopped         1\r\n";
        let distros = parse_wsl_list_verbose(&utf16le_with_bom(sample));
        assert_eq!(
            distros,
            vec![
                WslDistroInfo {
                    name: "Debian".into(),
                    is_default: true,
                    running: true,
                    wsl_version: 2,
                },
                WslDistroInfo {
                    name: "Ubuntu 24.04".into(),
                    is_default: false,
                    running: false,
                    wsl_version: 2,
                },
                WslDistroInfo {
                    name: "Legacy".into(),
                    is_default: false,
                    running: false,
                    wsl_version: 1,
                },
            ]
        );
    }

    #[test]
    fn parses_utf8_verbose_list_and_empty_list() {
        let sample = "  NAME   STATE   VERSION\n* Ubuntu   Running   2\n";
        let distros = parse_wsl_list_verbose(sample.as_bytes());
        assert_eq!(distros.len(), 1);
        assert_eq!(distros[0].name, "Ubuntu");
        assert!(distros[0].is_default);
        assert!(distros[0].running);

        assert!(
            parse_wsl_list_verbose(
                b"Windows Subsystem for Linux has no installed distributions.\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn rejects_unsafe_distro_names() {
        assert!(!is_valid_distro_name(""));
        assert!(!is_valid_distro_name("."));
        assert!(!is_valid_distro_name(".."));
        assert!(!is_valid_distro_name("a/b"));
        assert!(!is_valid_distro_name("a\\b"));
        assert!(!is_valid_distro_name("Ubuntu;rm -rf"));
        assert!(is_valid_distro_name("Ubuntu-24.04"));
        assert!(is_valid_distro_name("rein-test-1"));
        assert!(is_valid_distro_name("Ubuntu 24.04"));
    }

    #[test]
    fn parses_and_compares_reind_versions() {
        assert_eq!(
            parse_reind_version("reind 2.7.0\n").as_deref(),
            Some("2.7.0")
        );
        assert_eq!(
            parse_reind_version("h4rnd 2.6.1\r\n").as_deref(),
            Some("2.6.1")
        );
        assert_eq!(parse_reind_version("not a version"), None);
        assert!(is_version_older("2.6.9", "2.7.0"));
        assert!(!is_version_older("2.7.0", "2.7.0"));
        assert!(!is_version_older("2.8.0", "2.7.0"));
    }

    #[test]
    fn formats_default_computer_name_within_limits() {
        assert_eq!(
            default_computer_name("Ubuntu", "WORKSTATION"),
            "Ubuntu (WORKSTATION)"
        );
        assert_eq!(default_computer_name("Ubuntu", "This machine"), "Ubuntu");
        let long = default_computer_name(&"a".repeat(50), &"b".repeat(50));
        assert!(long.chars().count() <= 64);
        assert!(long.len() <= 120);
    }
}
