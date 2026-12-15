//! What rein learns about a computer before adding it over SSH (ADR-142):
//! its OS and CPU, which harness CLIs its login shell finds, and which reind
//! it already has.
//!
//! The probe is one POSIX script sent to `sh -s` on standard input, so it
//! never depends on the person's login shell's quoting. Its output is one
//! `key value` line per fact, read by [`parse_report`].

use serde::Serialize;

/// The harness CLIs rein checks for on the host's login-shell `PATH`.
pub const HARNESS_COMMANDS: [&str; 3] = ["claude", "codex", "opencode"];

/// Where rein installs reind on a computer it adds over SSH, under `$HOME`.
pub const INSTALL_DIR: &str = ".rein/bin";

/// The first release whose reind has `pair --ssh`. An older reind on the
/// host is never kept: the plan installs a newer one, or asks the person to
/// update it.
pub const MIN_SSH_REIND: &str = "2.7.0";

/// The oldest glibc the ARM64 Linux build runs on: release.yml builds it on
/// Ubuntu 22.04, which ships glibc 2.35.
pub const MIN_AARCH64_GLIBC: (u32, u32) = (2, 35);

/// The probe script. Each harness is looked up in a login shell
/// (`sh -lc 'command -v …'`), as a daemon started from that account finds it.
pub const PROBE_SCRIPT: &str = r#"echo "rein-probe 1"
echo "os $(uname -s 2>/dev/null)"
echo "arch $(uname -m 2>/dev/null)"
for c in claude codex opencode; do
  if sh -lc "command -v $c" >/dev/null 2>&1; then echo "harness $c yes"; else echo "harness $c no"; fi
done
if [ "$(uname -s 2>/dev/null)" = Linux ]; then
  echo "libc $(getconf GNU_LIBC_VERSION 2>/dev/null)"
  if [ -d /run/systemd/system ] && command -v loginctl >/dev/null 2>&1; then
    echo "linger $(loginctl show-user "${USER:-$(id -un)}" -p Linger 2>/dev/null)"
  fi
fi
ours="$HOME/.rein/bin/reind"
if [ -x "$ours" ]; then echo "reind-ours $("$ours" --version 2>/dev/null | head -n 1)"; fi
found=$(sh -lc 'command -v reind' 2>/dev/null)
if [ -n "$found" ] && [ "$found" != "$ours" ] && [ -x "$found" ]; then
  echo "reind-path $found"
  echo "reind-path-version $("$found" --version 2>/dev/null | head -n 1)"
fi
echo "rein-probe-end"
"#;

/// A reind already on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExistingReind {
    /// Absolute path, or `None` for rein's own `~/.rein/bin/reind`.
    pub path: Option<String>,
    /// Its version, when `--version` answered.
    pub version: Option<String>,
}

/// What the probe found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HostReport {
    /// `uname -s`: `Linux`, `Darwin`, …
    pub os: String,
    /// `uname -m`: `x86_64`, `aarch64`, `arm64`, …
    pub arch: String,
    /// The release target for that OS and CPU; `None` when rein has none.
    pub target: Option<String>,
    /// Harness CLIs the login shell found.
    pub harnesses_found: Vec<String>,
    /// Harness CLIs it did not.
    pub harnesses_missing: Vec<String>,
    /// reind binaries already there, rein's own first.
    pub reind: Vec<ExistingReind>,
    /// `getconf GNU_LIBC_VERSION` on Linux (`glibc 2.35`); `None` elsewhere
    /// or where it printed nothing (musl).
    pub libc: Option<String>,
    /// Whether systemd keeps the person's services running while they are
    /// signed out (`loginctl enable-linger`). `Some(false)` means rein stops
    /// when the SSH tunnel's session ends; `None` where systemd does not
    /// manage it (macOS, a container) or it could not be read.
    pub linger: Option<bool>,
}

/// Why a probe's output could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeError {
    /// The script did not run to its end (a shell that is not POSIX, a
    /// forced command, a restricted account).
    Incomplete,
}

/// `glibc 2.31` → `(2, 31)`.
pub fn glibc_version(libc: &str) -> Option<(u32, u32)> {
    let version = libc.trim().strip_prefix("glibc ")?;
    let mut parts = version.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts
        .next()?
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()?;
    Some((major, minor))
}

/// `Linger=yes` → `Some(true)`.
pub fn parse_linger(value: &str) -> Option<bool> {
    match value.trim().strip_prefix("Linger=")?.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// The release target for this host, or `None` when no build runs there: the
/// ARM64 Linux build needs glibc [`MIN_AARCH64_GLIBC`] or newer, so an older
/// one (Debian 11, Raspberry Pi OS bullseye, Amazon Linux 2) or none (musl)
/// has no build, said up front rather than after copying it.
pub fn host_target(os: &str, arch: &str, libc: Option<&str>) -> Option<&'static str> {
    let target = release_target(os, arch)?;
    if target == "aarch64-unknown-linux-gnu" {
        let glibc = libc.and_then(glibc_version)?;
        if glibc < MIN_AARCH64_GLIBC {
            return None;
        }
    }
    Some(target)
}

/// The release target for `uname -s` and `uname -m`. x86_64 Linux takes the
/// static musl build, which runs on any distribution's C library.
pub fn release_target(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("Linux", "x86_64" | "amd64") => Some("x86_64-unknown-linux-musl"),
        ("Linux", "aarch64" | "arm64") => Some("aarch64-unknown-linux-gnu"),
        ("Darwin", "arm64" | "aarch64") => Some("aarch64-apple-darwin"),
        ("Darwin", "x86_64") => Some("x86_64-apple-darwin"),
        _ => None,
    }
}

/// `reind 2.6.0` → `2.6.0`.
pub fn reind_version(line: &str) -> Option<String> {
    let version = line.split_whitespace().nth(1)?;
    semver::Version::parse(version.trim_start_matches('v'))
        .ok()
        .map(|parsed| parsed.to_string())
}

/// Reads the probe's output.
pub fn parse_report(output: &str) -> Result<HostReport, ProbeError> {
    let mut report = HostReport::default();
    let mut started = false;
    let mut ended = false;
    let mut path: Option<String> = None;
    for line in output.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        match key {
            "rein-probe" => started = true,
            "rein-probe-end" => ended = true,
            "os" => report.os = value.to_owned(),
            "arch" => report.arch = value.to_owned(),
            "libc" => report.libc = (!value.is_empty()).then(|| value.to_owned()),
            "linger" => report.linger = parse_linger(value),
            "harness" => {
                let mut fields = value.split_whitespace();
                if let (Some(name), Some(found)) = (fields.next(), fields.next())
                    && HARNESS_COMMANDS.contains(&name)
                {
                    if found == "yes" {
                        report.harnesses_found.push(name.to_owned());
                    } else {
                        report.harnesses_missing.push(name.to_owned());
                    }
                }
            }
            "reind-ours" => report.reind.insert(
                0,
                ExistingReind {
                    path: None,
                    version: reind_version(value),
                },
            ),
            "reind-path" if value.starts_with('/') => path = Some(value.to_owned()),
            "reind-path-version" => {
                if let Some(path) = path.take() {
                    report.reind.push(ExistingReind {
                        path: Some(path),
                        version: reind_version(value),
                    });
                }
            }
            _ => {}
        }
    }
    if !started || !ended {
        return Err(ProbeError::Incomplete);
    }
    report.target =
        host_target(&report.os, &report.arch, report.libc.as_deref()).map(str::to_owned);
    Ok(report)
}

/// Which reind to run on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallPlan {
    /// Keep a reind already there: as new as the newest release, or newer.
    Reuse(ExistingReind),
    /// Copy the verified release into `~/.rein/bin`.
    Install,
}

fn version(text: &str) -> Option<semver::Version> {
    semver::Version::parse(text.trim().trim_start_matches('v')).ok()
}

/// The newest reind on the host at `floor` or newer.
fn newest_at_least(report: &HostReport, floor: &semver::Version) -> Option<ExistingReind> {
    report
        .reind
        .iter()
        .filter_map(|existing| {
            let found = version(existing.version.as_deref()?)?;
            (found >= *floor).then_some((found, existing))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, existing)| existing.clone())
}

/// Why nothing on the host or in the releases can be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The newest release predates `pair --ssh` ([`MIN_SSH_REIND`]).
    ReleaseTooOld(String),
    /// Offline here, and the reind on the host predates `pair --ssh`: the
    /// person updates it there.
    ReindTooOld(String),
    /// Offline here, and the host has no reind.
    NoReind,
}

/// Keeps the newest reind on the host when it is at least `latest` (and at
/// least [`MIN_SSH_REIND`]); otherwise installs `latest`. A reind whose
/// version could not be read is never kept.
pub fn plan_install(report: &HostReport, latest: &str) -> Result<InstallPlan, PlanError> {
    let minimum = version(MIN_SSH_REIND).expect("a valid minimum");
    let Some(latest) = version(latest) else {
        return Err(PlanError::ReleaseTooOld(latest.to_owned()));
    };
    if latest < minimum {
        return Err(PlanError::ReleaseTooOld(latest.to_string()));
    }
    Ok(newest_at_least(report, &latest)
        .map(InstallPlan::Reuse)
        .unwrap_or(InstallPlan::Install))
}

/// The plan when no release can be read here (offline, or a development
/// build): keep the newest reind on the host that pairs over SSH, never one
/// older than [`MIN_SSH_REIND`].
pub fn plan_offline(report: &HostReport) -> Result<InstallPlan, PlanError> {
    let minimum = version(MIN_SSH_REIND).expect("a valid minimum");
    if let Some(existing) = newest_at_least(report, &minimum) {
        return Ok(InstallPlan::Reuse(existing));
    }
    match report
        .reind
        .iter()
        .find_map(|existing| existing.version.clone())
    {
        Some(old) => Err(PlanError::ReindTooOld(old)),
        None => Err(PlanError::NoReind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_and_cpu_map_to_the_published_targets() {
        assert_eq!(
            release_target("Linux", "x86_64"),
            Some("x86_64-unknown-linux-musl")
        );
        assert_eq!(
            release_target("Linux", "aarch64"),
            Some("aarch64-unknown-linux-gnu")
        );
        assert_eq!(
            release_target("Darwin", "arm64"),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(
            release_target("Darwin", "x86_64"),
            Some("x86_64-apple-darwin")
        );
        assert_eq!(release_target("Linux", "armv7l"), None);
        assert_eq!(release_target("FreeBSD", "amd64"), None);
        assert_eq!(release_target("", ""), None);
    }

    #[test]
    fn a_full_probe_is_read() {
        let output = "rein-probe 1\nos Linux\narch x86_64\n\
                      harness claude yes\nharness codex no\nharness opencode yes\n\
                      reind-ours reind 2.6.0\n\
                      reind-path /usr/local/bin/reind\nreind-path-version reind 2.7.1\n\
                      rein-probe-end\n";
        let report = parse_report(output).unwrap();
        assert_eq!(report.os, "Linux");
        assert_eq!(report.target.as_deref(), Some("x86_64-unknown-linux-musl"));
        assert_eq!(report.harnesses_found, vec!["claude", "opencode"]);
        assert_eq!(report.harnesses_missing, vec!["codex"]);
        assert_eq!(
            report.reind,
            vec![
                ExistingReind {
                    path: None,
                    version: Some("2.6.0".into())
                },
                ExistingReind {
                    path: Some("/usr/local/bin/reind".into()),
                    version: Some("2.7.1".into())
                },
            ]
        );
    }

    #[test]
    fn a_probe_cut_short_or_from_another_shell_is_refused() {
        assert_eq!(
            parse_report("rein-probe 1\nos Linux\n"),
            Err(ProbeError::Incomplete)
        );
        assert_eq!(
            parse_report("fish: Unknown command\n"),
            Err(ProbeError::Incomplete)
        );
    }

    #[test]
    fn an_unsupported_computer_has_no_target() {
        let report = parse_report("rein-probe 1\nos Linux\narch armv7l\nrein-probe-end\n").unwrap();
        assert_eq!(report.target, None);
    }

    #[test]
    fn arm_linux_needs_the_glibc_the_release_is_built_against() {
        let probe = |libc: &str| {
            parse_report(&format!(
                "rein-probe 1\nos Linux\narch aarch64\nlibc {libc}\nrein-probe-end\n"
            ))
            .unwrap()
        };
        let new = probe("glibc 2.36");
        assert_eq!(new.target.as_deref(), Some("aarch64-unknown-linux-gnu"));
        assert_eq!(new.libc.as_deref(), Some("glibc 2.36"));
        assert_eq!(
            probe("glibc 2.35").target.as_deref(),
            Some("aarch64-unknown-linux-gnu")
        );
        // Debian 11 and Raspberry Pi OS bullseye: no build, said up front.
        assert_eq!(probe("glibc 2.31").target, None);
        // No glibc at all (Alpine's musl): no build either.
        assert_eq!(probe("").target, None);
        // x86_64 Linux takes the static build, whatever its C library.
        let musl =
            parse_report("rein-probe 1\nos Linux\narch x86_64\nlibc \nrein-probe-end\n").unwrap();
        assert_eq!(musl.target.as_deref(), Some("x86_64-unknown-linux-musl"));
        assert_eq!(glibc_version("glibc 2.17"), Some((2, 17)));
        assert_eq!(glibc_version("glibc 2.39-ubuntu"), Some((2, 39)));
        assert_eq!(glibc_version("musl"), None);
    }

    #[test]
    fn lingering_is_read_where_systemd_manages_the_session() {
        let probe = |extra: &str| {
            parse_report(&format!(
                "rein-probe 1\nos Linux\narch x86_64\n{extra}rein-probe-end\n"
            ))
            .unwrap()
            .linger
        };
        assert_eq!(probe("linger Linger=no\n"), Some(false));
        assert_eq!(probe("linger Linger=yes\n"), Some(true));
        // loginctl printed nothing (no session record): unknown, not "off".
        assert_eq!(probe("linger \n"), None);
        // No systemd (macOS, a container): the line is never printed.
        assert_eq!(probe(""), None);
        assert_eq!(parse_linger("Linger=maybe"), None);
    }

    #[test]
    fn a_relative_or_injected_path_is_ignored() {
        let report = parse_report(
            "rein-probe 1\nreind-path reind\nreind-path-version reind 9.0.0\nrein-probe-end\n",
        )
        .unwrap();
        assert!(report.reind.is_empty());
    }

    #[test]
    fn the_newest_release_or_a_newer_reind_is_kept_and_an_older_one_replaced() {
        let with = |versions: &[Option<&str>]| HostReport {
            reind: versions
                .iter()
                .enumerate()
                .map(|(index, version)| ExistingReind {
                    path: (index > 0).then(|| format!("/opt/{index}/reind")),
                    version: version.map(str::to_owned),
                })
                .collect(),
            ..HostReport::default()
        };
        let plan = |versions: &[Option<&str>], latest: &str| plan_install(&with(versions), latest);
        assert_eq!(plan(&[], "2.7.0"), Ok(InstallPlan::Install));
        assert_eq!(plan(&[Some("2.6.0")], "2.7.0"), Ok(InstallPlan::Install));
        assert_eq!(plan(&[None], "2.7.0"), Ok(InstallPlan::Install));
        assert_eq!(
            plan(&[Some("2.7.0")], "2.7.0"),
            Ok(InstallPlan::Reuse(ExistingReind {
                path: None,
                version: Some("2.7.0".into())
            }))
        );
        // The newer of two is kept, wherever it is.
        assert_eq!(
            plan(&[Some("2.7.0"), Some("2.8.0")], "v2.7.0"),
            Ok(InstallPlan::Reuse(ExistingReind {
                path: Some("/opt/1/reind".into()),
                version: Some("2.8.0".into())
            }))
        );
        // A release older than `pair --ssh` is never installed.
        assert_eq!(
            plan(&[Some("2.6.0")], "2.6.0"),
            Err(PlanError::ReleaseTooOld("2.6.0".into()))
        );
        assert_eq!(reind_version("reind 2.6.0"), Some("2.6.0".into()));
    }

    #[test]
    fn offline_only_a_reind_that_pairs_over_ssh_is_kept() {
        let with = |versions: &[&str]| HostReport {
            reind: versions
                .iter()
                .enumerate()
                .map(|(index, version)| ExistingReind {
                    path: (index > 0).then(|| format!("/opt/{index}/reind")),
                    version: Some((*version).to_owned()),
                })
                .collect(),
            ..HostReport::default()
        };
        // The first readable one is not enough: it must pair over SSH.
        assert_eq!(
            plan_offline(&with(&["2.6.0", "2.7.1"])),
            Ok(InstallPlan::Reuse(ExistingReind {
                path: Some("/opt/1/reind".into()),
                version: Some("2.7.1".into())
            }))
        );
        assert_eq!(
            plan_offline(&with(&["2.6.0"])),
            Err(PlanError::ReindTooOld("2.6.0".into()))
        );
        assert_eq!(plan_offline(&with(&[])), Err(PlanError::NoReind));
        assert_eq!(reind_version("reind"), None);
        assert_eq!(reind_version("bash: reind: not found"), None);
    }
}
