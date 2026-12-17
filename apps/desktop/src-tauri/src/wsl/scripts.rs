//! Shell scripts executed inside a WSL distribution (ADR-179).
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

const PATH_START_MARKER: &str = "__REIN_PATH_START__";
const PATH_END_MARKER: &str = "__REIN_PATH_END__";

/// Single-quotes `value` for POSIX `sh`.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Sanitizes a captured `PATH` string for safe use in POSIX shells and systemd
/// `Environment=` lines (strips control characters, newlines, and quotes).
pub fn sanitize_login_path(raw: &str) -> Option<String> {
    let extracted = if let Some(start) = raw.find(PATH_START_MARKER) {
        let rest = &raw[start + PATH_START_MARKER.len()..];
        let end = rest.find(PATH_END_MARKER)?;
        &rest[..end]
    } else {
        raw
    };
    let cleaned: String = extracted
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '"' && *ch != '\'')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || !trimmed.contains('/') {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Result of probing one WSL distribution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistroProbe {
    pub reind_path: Option<String>,
    pub reind_version: Option<String>,
    pub systemd: bool,
    pub service_active: bool,
    pub linger: bool,
    pub has_custom_name: bool,
    pub journal_id: Option<String>,
    pub token: Option<String>,
    /// PID of `reind` inside THIS distribution verified to be listening on the
    /// expected loopback port (proves this distro owns the port).
    pub listening_pid: Option<u32>,
    /// Login-shell `PATH` captured from the distro's default user shell so
    /// harnesses installed via `nvm`, `npm`, `bun`, `cargo`, etc. are found.
    pub login_path: Option<String>,
}

/// Builds a single fast POSIX `sh` script that inspects a WSL distribution's
/// `reind` installation, systemd user manager, linger status, computer name,
/// journal id, token, login-shell `PATH`, and (when `expected_port` is given)
/// whether this distro's own `reind` process is listening on `127.0.0.1:<port>`.
/// Runs as the distro's default user without `sudo`.
pub fn build_probe_script(expected_port: Option<u16>) -> String {
    let port_check = match expected_port {
        Some(port) => format!(
            "port={port}\n\
             hex_port=$(printf '%04X' \"$port\")\n\
             listen_pid=\"\"\n\
             # Verify via /proc (always available in WSL2, isolated to this distro's PID namespace).\n\
             inodes=\"$(awk -v hp=\"$hex_port\" '$4==\"0A\" && ($2==(\"0100007F:\" hp) || $2==(\"00000000:\" hp)) {{ print $10 }}' /proc/net/tcp 2>/dev/null || true)\"\n\
             if [ -n \"$inodes\" ]; then\n\
               for p in /proc/[0-9]*; do\n\
                 pid=\"${{p#/proc/}}\"\n\
                 argv0=\"$(tr '\\0' '\\n' < \"$p/cmdline\" 2>/dev/null | head -n 1 || true)\"\n\
                 base=\"${{argv0##*/}}\"\n\
                 case \"$base\" in\n\
                   reind|h4rnd) ;;\n\
                   *) continue ;;\n\
                 esac\n\
                 for ino in $inodes; do\n\
                   if ls -l \"$p/fd\" 2>/dev/null | grep -Fq \"socket:[$ino]\"; then\n\
                     listen_pid=\"$pid\"\n\
                     break\n\
                   fi\n\
                 done\n\
                 [ -n \"$listen_pid\" ] && break\n\
               done\n\
             fi\n\
             printf 'listening_pid=%s\\n' \"$listen_pid\"\n"
        ),
        None => "printf 'listening_pid=\\n'\n".to_owned(),
    };

    format!(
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
linger="no"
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
    me="$(id -un 2>/dev/null || true)"
    if [ -n "$me" ] && [ -f "/var/lib/systemd/linger/$me" ]; then
      linger="yes"
    elif command -v loginctl >/dev/null 2>&1; then
      lg="$(loginctl show-user "$me" -p Linger --value 2>/dev/null || true)"
      [ "$lg" = "yes" ] && linger="yes"
    fi
  fi
fi
printf 'systemd=%s\n' "$systemd"
printf 'service_active=%s\n' "$service_active"
printf 'linger=%s\n' "$linger"
name_file="${{XDG_DATA_HOME:-$HOME/.local/share}}/rein/computer-name.json"
if [ -f "$name_file" ] && grep -q '"name"[[:space:]]*:[[:space:]]*"' "$name_file" 2>/dev/null; then
  printf 'has_custom_name=yes\n'
else
  printf 'has_custom_name=no\n'
fi
{port_check}
login_shell="${{SHELL:-}}"
if [ -z "$login_shell" ] || [ ! -x "$login_shell" ]; then
  if [ -x /bin/bash ]; then
    login_shell=/bin/bash
  else
    login_shell=/bin/sh
  fi
fi
captured="$("$login_shell" -lc 'printf "{start}%s{end}\n" "$PATH"' </dev/null 2>/dev/null | tr '\n' ' ' || true)"
if [ -z "$captured" ]; then
  captured="{start}$PATH{end}"
fi
printf 'login_path=%s\n' "$captured"
"#,
        port_check = port_check,
        start = PATH_START_MARKER,
        end = PATH_END_MARKER,
    )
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
            "linger" => probe.linger = value == "yes",
            "has_custom_name" => probe.has_custom_name = value == "yes",
            "journal_id" => {
                probe.journal_id = crate::daemon::parse_journal_id(value);
            }
            "token" if !value.is_empty() => probe.token = Some(value.to_owned()),
            "listening_pid" if !value.is_empty() => {
                probe.listening_pid = value.parse::<u32>().ok().filter(|pid| *pid > 0);
            }
            "login_path" if !value.is_empty() => {
                probe.login_path = sanitize_login_path(value);
            }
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

/// Writes a systemd user drop-in snippet that propagates the distro's
/// login-shell `PATH` into `reind.service` so CLIs installed via nvm/npm/bun
/// are visible to agents spawned by `reind`.
fn systemd_path_dropin_lines(login_path: Option<&str>) -> Vec<String> {
    let Some(clean) = login_path.and_then(sanitize_login_path) else {
        return Vec::new();
    };
    let dropin = format!("[Service]\nEnvironment=\"PATH={clean}\"\n");
    vec![
        "dropin_dir=\"${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/reind.service.d\"".to_owned(),
        "mkdir -p \"$dropin_dir\"".to_owned(),
        format!(
            "printf '%s' {} > \"$dropin_dir/10-wsl-path.conf\"",
            sh_quote(&dropin)
        ),
    ]
}

/// Builds the script that configures a distro's computer name (when unset) and
/// installs/starts `reind.service` via `reind --bind 127.0.0.1:<port> service install`
/// when systemd is running.
///
/// When `has_systemd` is `true`, also attempts passwordless `loginctl enable-linger`
/// and writes a systemd user drop-in carrying the distro's login-shell `PATH`.
/// When `has_systemd` is `false`, this only sets the computer name and ensures
/// the token exists; the desktop shell then supervises `reind serve` directly.
pub fn build_configure_script(
    reind_bin: &str,
    port: u16,
    computer_name: Option<&str>,
    has_systemd: bool,
    login_path: Option<&str>,
) -> String {
    let mut lines = vec!["set -eu".to_owned(), format!("bin={}", sh_quote(reind_bin))];
    if let Some(name) = computer_name.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("\"$bin\" name {}", sh_quote(name)));
    }
    if has_systemd {
        // Best-effort lingering without sudo so the user manager survives after
        // short `wsl.exe` commands exit (the desktop also holds a keepalive).
        lines.push(
            "if command -v loginctl >/dev/null 2>&1; then loginctl enable-linger \"$(id -un)\" >/dev/null 2>&1 || true; fi"
                .to_owned(),
        );
        lines.extend(systemd_path_dropin_lines(login_path));
        lines.push(format!("\"$bin\" --bind 127.0.0.1:{port} service install"));
        lines.push("systemctl --user daemon-reload >/dev/null 2>&1 || true".to_owned());
        lines.push("systemctl --user restart reind.service".to_owned());
    } else {
        // Materialize the local token before launching so `reind token` answers immediately.
        lines.push("\"$bin\" token >/dev/null".to_owned());
    }
    lines.join("\n") + "\n"
}

/// Builds the script that restarts a running systemd service after a binary
/// upgrade (updating the bind port and login-shell PATH drop-in first).
pub fn build_systemd_restart_script(
    reind_bin: &str,
    port: u16,
    login_path: Option<&str>,
) -> String {
    let mut lines = vec!["set -eu".to_owned(), format!("bin={}", sh_quote(reind_bin))];
    lines.extend(systemd_path_dropin_lines(login_path));
    lines.push(format!("\"$bin\" --bind 127.0.0.1:{port} service install"));
    lines.push("systemctl --user daemon-reload >/dev/null 2>&1 || true".to_owned());
    lines.push("\"$bin\" service restart".to_owned());
    lines.join("\n") + "\n"
}

/// Builds the POSIX `sh -c` wrapper string used by `spawn_daemon` on
/// non-systemd distributions. Exports the captured login-shell `PATH`, writes
/// the owned PID file for coordinated shutdown, and `exec`s `reind serve`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn build_supervised_serve_command(
    reind_bin: &str,
    port: u16,
    login_path: Option<&str>,
) -> String {
    let mut parts = vec!["set -eu".to_owned()];
    if let Some(path) = login_path.and_then(sanitize_login_path) {
        parts.push(format!("export PATH={}", sh_quote(&path)));
    }
    parts.push("state_dir=\"${XDG_DATA_HOME:-$HOME/.local/share}/rein\"".to_owned());
    parts.push("mkdir -p \"$state_dir\"".to_owned());
    parts.push(format!(
        "printf '%s\\n' \"$$\" > \"$state_dir/wsl-{port}.pid\""
    ));
    parts.push(format!(
        "exec {} serve --bind 127.0.0.1:{port}",
        sh_quote(reind_bin)
    ));
    parts.join("; ")
}

/// Builds a script that gracefully stops ONLY the `reind` process serving
/// `127.0.0.1:<port>` inside this distribution (`SIGTERM`, bounded wait, then
/// `SIGKILL`), so upgrades and desktop quit never leave an orphan old listener
/// answering `/healthz`.
pub fn build_stop_daemon_script(port: u16, known_pid: Option<u32>) -> String {
    let known_line = match known_pid {
        Some(pid) => format!("pids=\"{pid}\""),
        None => "pids=\"\"".to_owned(),
    };
    format!(
        "set -u\n\
         port={port}\n\
         pidfile=\"${{XDG_DATA_HOME:-$HOME/.local/share}}/rein/wsl-$port.pid\"\n\
         {known_line}\n\
         if [ -f \"$pidfile\" ]; then\n\
           pf=\"$(tr -dc '0-9' < \"$pidfile\" 2>/dev/null || true)\"\n\
           [ -n \"$pf\" ] && pids=\"$pids $pf\"\n\
         fi\n\
         # Also match any reind inside this distro explicitly bound to this port.\n\
         for p in /proc/[0-9]*; do\n\
           pid=\"${{p#/proc/}}\"\n\
           cmd=\"$(tr '\\0' ' ' < \"$p/cmdline\" 2>/dev/null || true)\"\n\
           case \"$cmd\" in\n\
             *reind*serve*127.0.0.1:$port*|*h4rnd*serve*127.0.0.1:$port*)\n\
               pids=\"$pids $pid\" ;;\n\
           esac\n\
         done\n\
         for pid in $pids; do\n\
           [ -d \"/proc/$pid\" ] || continue\n\
           cmd=\"$(tr '\\0' ' ' < \"/proc/$pid/cmdline\" 2>/dev/null || true)\"\n\
           case \"$cmd\" in\n\
             *reind*|*h4rnd*) kill -TERM \"$pid\" 2>/dev/null || true ;;\n\
           esac\n\
         done\n\
         for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do\n\
           alive=0\n\
           for pid in $pids; do\n\
             [ -d \"/proc/$pid\" ] && alive=1\n\
           done\n\
           [ \"$alive\" -eq 0 ] && break\n\
           sleep 0.2\n\
         done\n\
         for pid in $pids; do\n\
           [ -d \"/proc/$pid\" ] || continue\n\
           cmd=\"$(tr '\\0' ' ' < \"/proc/$pid/cmdline\" 2>/dev/null || true)\"\n\
           case \"$cmd\" in\n\
             *reind*|*h4rnd*) kill -KILL \"$pid\" 2>/dev/null || true ;;\n\
           esac\n\
         done\n\
         rm -f \"$pidfile\" 2>/dev/null || true\n"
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
    fn sanitizes_login_path_between_sentinels_and_rejects_noise() {
        let noisy = "Welcome to Ubuntu!\n__REIN_PATH_START__/home/alice/.nvm/versions/node/v22/bin:/usr/local/bin:/usr/bin__REIN_PATH_END__";
        assert_eq!(
            sanitize_login_path(noisy).as_deref(),
            Some("/home/alice/.nvm/versions/node/v22/bin:/usr/local/bin:/usr/bin")
        );
        assert_eq!(sanitize_login_path("not a path"), None);
    }

    #[test]
    fn parses_probe_output_with_pid_linger_and_login_path() {
        let out = "\
reind_path=/home/alice/.local/bin/reind\r\n\
reind_version=reind 2.7.0\r\n\
journal_id=jrn_abc123\r\n\
token=tok_secret\r\n\
systemd=yes\r\n\
service_active=yes\r\n\
linger=yes\r\n\
has_custom_name=no\r\n\
listening_pid=4242\r\n\
login_path=motd __REIN_PATH_START__/home/alice/.nvm/bin:/usr/bin__REIN_PATH_END__\r\n";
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
        assert!(probe.linger);
        assert!(!probe.has_custom_name);
        assert_eq!(probe.listening_pid, Some(4242));
        assert_eq!(
            probe.login_path.as_deref(),
            Some("/home/alice/.nvm/bin:/usr/bin")
        );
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
    fn configure_script_sets_name_linger_path_dropin_and_systemd_port() {
        let script = build_configure_script(
            "/home/alice/.local/bin/reind",
            47802,
            Some("Ubuntu (WORKSTATION)"),
            true,
            Some("/home/alice/.nvm/bin:/usr/bin"),
        );
        assert!(script.contains("\"$bin\" name 'Ubuntu (WORKSTATION)'"));
        assert!(script.contains("loginctl enable-linger"));
        assert!(script.contains("10-wsl-path.conf"));
        assert!(script.contains("Environment=\"PATH=/home/alice/.nvm/bin:/usr/bin\""));
        assert!(script.contains("\"$bin\" --bind 127.0.0.1:47802 service install"));

        let no_systemd =
            build_configure_script("/home/alice/.local/bin/reind", 47802, None, false, None);
        assert!(!no_systemd.contains("service install"));
        assert!(no_systemd.contains("\"$bin\" token"));
    }

    #[test]
    fn supervised_serve_command_exports_login_path_and_records_pid() {
        let cmd = build_supervised_serve_command(
            "/home/alice/.local/bin/reind",
            47801,
            Some("/home/alice/.nvm/versions/node/v22/bin:/usr/bin"),
        );
        assert!(cmd.contains("export PATH='/home/alice/.nvm/versions/node/v22/bin:/usr/bin'"));
        assert!(cmd.contains("wsl-47801.pid"));
        assert!(cmd.contains("exec '/home/alice/.local/bin/reind' serve --bind 127.0.0.1:47801"));
    }

    #[test]
    fn stop_daemon_script_targets_owned_port_and_pid() {
        let script = build_stop_daemon_script(47801, Some(1234));
        assert!(script.contains("port=47801"));
        assert!(script.contains("pids=\"1234\""));
        assert!(script.contains("wsl-$port.pid"));
        assert!(script.contains("kill -TERM"));
        assert!(script.contains("kill -KILL"));
    }
}
