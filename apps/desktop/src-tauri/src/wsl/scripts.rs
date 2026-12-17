//! Shell scripts executed inside a WSL distribution (ADR-164).
//!
//! Reuses `apps/site/public/install.sh` verbatim via `include_str!` rather than
//! maintaining a second release downloader. Every dynamic value interpolated
//! into a shell script passes through [`sh_quote`].

use super::parse::parse_reind_version;

/// The canonical headless Linux/macOS installer (`apps/site/public/install.sh`).
///
/// Embedded directly so WSL installation uses the exact same checksum-verified
/// GitHub release download, glibc/musl/arch detection, and atomic placement
/// into `~/.local/bin/reind` without duplicating downloader logic.
pub const INSTALL_SH: &str = include_str!("../../../../site/public/install.sh");

/// Single-quotes `value` for POSIX `sh`.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Result of probing one WSL distribution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistroProbe {
    pub reind_path: Option<String>,
    pub reind_version: Option<String>,
    pub systemd: bool,
    pub service_active: bool,
    pub has_custom_name: bool,
    pub journal_id: Option<String>,
    pub token: Option<String>,
}

/// Builds a single fast POSIX `sh` script that inspects a WSL distribution's
/// `reind` installation, systemd user manager, computer name, journal id and
/// token. Runs as the distro's default user without `sudo`.
pub fn build_probe_script() -> String {
    r#"set -u
export PATH="$HOME/.local/bin:$HOME/.rein/bin:$PATH"
bin=""
if [ -x "$HOME/.local/bin/reind" ]; then
  bin="$HOME/.local/bin/reind"
elif command -v reind >/dev/null 2>&1; then
  bin="$(command -v reind)"
elif command -v h4rnd >/dev/null 2>&1; then
  bin="$(command -v h4rnd)"
fi
printf 'reind_path=%s\n' "$bin"
if [ -n "$bin" ]; then
  ver="$("$bin" --version 2>/dev/null | head -n 1 || true)"
  printf 'reind_version=%s\n' "$ver"
  jid="$("$bin" journal-id 2>/dev/null | head -n 1 || true)"
  printf 'journal_id=%s\n' "$jid"
  tok="$("$bin" token 2>/dev/null | head -n 1 || true)"
  printf 'token=%s\n' "$tok"
fi
systemd="no"
service_active="no"
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
  st="$(systemctl --user is-system-running 2>/dev/null || true)"
  case "$st" in
    running|degraded|starting) systemd="yes" ;;
  esac
  if [ "$systemd" = "yes" ]; then
    act="$(systemctl --user is-active reind.service 2>/dev/null || true)"
    if [ "$act" = "active" ]; then
      service_active="yes"
    fi
  fi
fi
printf 'systemd=%s\n' "$systemd"
printf 'service_active=%s\n' "$service_active"
name_file="${XDG_DATA_HOME:-$HOME/.local/share}/rein/computer-name.json"
if [ -f "$name_file" ] && grep -q '"name"[[:space:]]*:[[:space:]]*"' "$name_file" 2>/dev/null; then
  printf 'has_custom_name=yes\n'
else
  printf 'has_custom_name=no\n'
fi
"#
    .to_owned()
}

/// Parses key=value lines printed by [`build_probe_script`].
pub fn parse_probe_output(stdout: &str) -> DistroProbe {
    let mut probe = DistroProbe::default();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "reind_path" if !value.is_empty() => probe.reind_path = Some(value.to_owned()),
            "reind_version" if !value.is_empty() => {
                probe.reind_version = parse_reind_version(value);
            }
            "systemd" => probe.systemd = value == "yes",
            "service_active" => probe.service_active = value == "yes",
            "has_custom_name" => probe.has_custom_name = value == "yes",
            "journal_id" => {
                probe.journal_id = crate::daemon::parse_journal_id(value);
            }
            "token" if !value.is_empty() => probe.token = Some(value.to_owned()),
            _ => {}
        }
    }
    probe
}

/// Builds a shell script that installs `reind` matching `version` by invoking
/// the embedded `apps/site/public/install.sh` with `REIN_NO_UP=1`.
///
/// Runs as the distro's default user, never uses `sudo`, verifies the release
/// SHA-256 checksum, and installs atomically into `~/.local/bin/reind`.
pub fn build_install_via_install_sh(version: &str, repo_url: Option<&str>) -> String {
    let mut env_lines = vec![
        format!("export REIN_VERSION={}", sh_quote(version)),
        "export REIN_NO_UP=1".to_owned(),
        "export REIN_INSTALL_DIR=\"$HOME/.local/bin\"".to_owned(),
    ];
    if let Some(repo) = repo_url.filter(|value| !value.trim().is_empty()) {
        env_lines.push(format!("export REIN_REPO_URL={}", sh_quote(repo)));
    }
    format!(
        "{env}\n{script}\n",
        env = env_lines.join("\n"),
        script = INSTALL_SH.trim_start_matches("#!/bin/sh\n"),
    )
}

/// Dev-only helper: installs a locally built Linux `reind` binary (copied via
/// WSL `/mnt/...` or UNC mount) into `~/.local/bin/reind`, verifying its
/// SHA-256 digest before atomic replacement.
///
/// Never used in signed release builds by default; gated behind the explicit
/// `REIN_WSL_LOCAL_REIND` dev override.
pub fn build_install_local_binary_script(linux_src_path: &str, expected_sha256: &str) -> String {
    format!(
        "set -eu\n\
         src={src}\n\
         expected={sha}\n\
         [ -f \"$src\" ] || {{ printf 'local reind binary not found at %s\\n' \"$src\" >&2; exit 1; }}\n\
         if command -v sha256sum >/dev/null 2>&1; then\n\
           actual=\"$(sha256sum \"$src\" | cut -d ' ' -f 1)\"\n\
         elif command -v shasum >/dev/null 2>&1; then\n\
           actual=\"$(shasum -a 256 \"$src\" | cut -d ' ' -f 1)\"\n\
         else\n\
           printf 'sha256sum or shasum is required to verify the binary\\n' >&2\n\
           exit 1\n\
         fi\n\
         [ \"$actual\" = \"$expected\" ] || {{ printf 'local reind checksum mismatch (expected %s, got %s)\\n' \"$expected\" \"$actual\" >&2; exit 1; }}\n\
         dir=\"$HOME/.local/bin\"\n\
         mkdir -p \"$dir\"\n\
         cp \"$src\" \"$dir/reind.new\"\n\
         chmod 755 \"$dir/reind.new\"\n\
         mv -f \"$dir/reind.new\" \"$dir/reind\"\n\
         \"$dir/reind\" --version\n",
        src = sh_quote(linux_src_path),
        sha = sh_quote(expected_sha256),
    )
}

/// Builds the script that configures a distro's computer name (when unset) and
/// installs/starts `reind.service` via `reind --bind 127.0.0.1:<port> service install`
/// when systemd is running.
///
/// When `has_systemd` is `false`, this only sets the computer name and ensures
/// the token exists; the desktop shell then supervises `reind serve` directly.
pub fn build_configure_script(
    reind_bin: &str,
    port: u16,
    computer_name: Option<&str>,
    has_systemd: bool,
) -> String {
    let mut lines = vec!["set -eu".to_owned(), format!("bin={}", sh_quote(reind_bin))];
    if let Some(name) = computer_name.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("\"$bin\" name {}", sh_quote(name)));
    }
    if has_systemd {
        lines.push(format!("\"$bin\" --bind 127.0.0.1:{port} service install"));
    } else {
        // Materialize the local token before launching so `reind token` answers immediately.
        lines.push("\"$bin\" token >/dev/null".to_owned());
    }
    lines.join("\n") + "\n"
}

/// Builds the script that restarts a running systemd service after a binary
/// upgrade (or reloads/starts it if stopped).
pub fn build_systemd_restart_script(reind_bin: &str, port: u16) -> String {
    format!(
        "set -eu\n\
         bin={bin}\n\
         \"$bin\" --bind 127.0.0.1:{port} service install\n\
         \"$bin\" service restart\n",
        bin = sh_quote(reind_bin),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_quote_escapes_single_quotes() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("O'Brien"), "'O'\\''Brien'");
    }

    #[test]
    fn parses_probe_output_cleanly() {
        let out = "\
reind_path=/home/alice/.local/bin/reind\r\n\
reind_version=reind 2.7.0\r\n\
journal_id=jrn_abc123\r\n\
token=tok_secret\r\n\
systemd=yes\r\n\
service_active=yes\r\n\
has_custom_name=no\r\n";
        let probe = parse_probe_output(out);
        assert_eq!(
            probe.reind_path.as_deref(),
            Some("/home/alice/.local/bin/reind")
        );
        assert_eq!(probe.reind_version.as_deref(), Some("2.7.0"));
        assert_eq!(probe.journal_id.as_deref(), Some("jrn_abc123"));
        assert_eq!(probe.token.as_deref(), Some("tok_secret"));
        assert!(probe.systemd);
        assert!(probe.service_active);
        assert!(!probe.has_custom_name);
    }

    #[test]
    fn install_script_reuses_canonical_install_sh_without_up() {
        let script = build_install_via_install_sh("2.7.0", Some("http://127.0.0.1:9999"));
        assert!(script.contains("export REIN_VERSION='2.7.0'"));
        assert!(script.contains("export REIN_NO_UP=1"));
        assert!(script.contains("export REIN_REPO_URL='http://127.0.0.1:9999'"));
        assert!(script.contains("sha256sum"));
        assert!(script.contains("reind.new"));
    }

    #[test]
    fn configure_script_sets_name_and_installs_systemd_with_port() {
        let script = build_configure_script(
            "/home/alice/.local/bin/reind",
            47802,
            Some("Ubuntu (WORKSTATION)"),
            true,
        );
        assert!(script.contains("\"$bin\" name 'Ubuntu (WORKSTATION)'"));
        assert!(script.contains("\"$bin\" --bind 127.0.0.1:47802 service install"));

        let no_systemd = build_configure_script("/home/alice/.local/bin/reind", 47802, None, false);
        assert!(!no_systemd.contains("service install"));
        assert!(no_systemd.contains("\"$bin\" token"));
    }
}
