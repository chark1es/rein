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

/// Verified identity of a `reind` process owned by rein inside one WSL distro
/// (GPT P0-5): PID + `/proc/<pid>/stat` start ticks + canonical executable path
/// + loopback listening port. Shutdown revalidates this exact identity before
/// `SIGTERM` and again before `SIGKILL` so unrelated processes, wrapper shells,
/// or reused PIDs are never signalled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedProcess {
    pub pid: u32,
    pub start_ticks: u64,
    pub exe_path: String,
    pub port: u16,
}

/// Result of probing one WSL distribution (side-effect-free: never runs a login
/// shell or sources `.profile` / `.bashrc`).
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
    /// expected loopback port (proves this distro owns the port in Linux).
    pub listening_pid: Option<u32>,
    /// `/proc/<pid>/stat` start time in clock ticks for `listening_pid`.
    pub listening_start_ticks: Option<u64>,
    /// Canonical executable path (`readlink /proc/<pid>/exe`, minus ` (deleted)`)
    /// for `listening_pid`.
    pub listening_exe: Option<String>,
}

impl DistroProbe {
    /// Builds a validated [`OwnedProcess`] when the probe found a complete
    /// process identity (`pid`, `start_ticks`, `exe_path`) bound to `port`.
    pub fn owned_process(&self, port: u16) -> Option<OwnedProcess> {
        let pid = self.listening_pid.filter(|p| *p > 0)?;
        let start_ticks = self.listening_start_ticks.filter(|t| *t > 0)?;
        let exe_path = self
            .listening_exe
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        Some(OwnedProcess {
            pid,
            start_ticks,
            exe_path,
            port,
        })
    }
}

/// Shared POSIX `/proc` owner inspection snippet (isolated to this distro's PID
/// namespace, exact `argv[0]` basename `reind|h4rnd`, matching `socket:[inode]`
/// on `127.0.0.1:<port>`, plus `/proc/<pid>/stat` start ticks and `exe`).
fn proc_owner_check_snippet(port: u16) -> String {
    format!(
        "port={port}\n\
         hex_port=$(printf '%04X' \"$port\")\n\
         listen_pid=\"\"\n\
         listen_ticks=\"\"\n\
         listen_exe=\"\"\n\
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
                 listen_ticks=\"$(awk '{{ sub(/^.*\\) /, \"\"); print $20 }}' \"$p/stat\" 2>/dev/null || true)\"\n\
                 raw_exe=\"$(readlink \"$p/exe\" 2>/dev/null || true)\"\n\
                 listen_exe=\"${{raw_exe% (deleted)}}\"\n\
                 break\n\
               fi\n\
             done\n\
             [ -n \"$listen_pid\" ] && break\n\
           done\n\
         fi\n\
         printf 'listening_pid=%s\\n' \"$listen_pid\"\n\
         printf 'listening_start_ticks=%s\\n' \"$listen_ticks\"\n\
         printf 'listening_exe=%s\\n' \"$listen_exe\"\n"
    )
}

/// Builds a side-effect-free POSIX `sh` script that inspects a WSL
/// distribution's `reind` installation, systemd user manager, linger status,
/// computer name, journal id, token, and (when `expected_port` is given)
/// whether this distro's own `reind` process owns `127.0.0.1:<port>`.
///
/// Deliberately does **NOT** spawn a login shell (`$SHELL -lc`), so `.profile`
/// / `.bashrc` hooks (like `nvm` init or `ssh-agent`) never run on probes
/// (Opus P1-1). Use [`build_login_path_script`] only before configure/spawn.
pub fn build_probe_script(expected_port: Option<u16>) -> String {
    let port_check = match expected_port {
        Some(port) => proc_owner_check_snippet(port),
        None => "printf 'listening_pid=\\nlistening_start_ticks=\\nlistening_exe=\\n'\n".to_owned(),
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
{port_check}"#
    )
}

/// Ultra-minimal bounded identity probe retry (GPT P1-8): skips systemd,
/// linger, computer name, and login shells; checks only `reind` binary/version,
/// `journal_id`, `token`, and `/proc` socket owner.
pub fn build_minimal_identity_probe_script(expected_port: Option<u16>) -> String {
    let port_check = match expected_port {
        Some(port) => proc_owner_check_snippet(port),
        None => "printf 'listening_pid=\\nlistening_start_ticks=\\nlistening_exe=\\n'\n".to_owned(),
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
{port_check}"#
    )
}

/// Lightweight `/proc`-only owner probe (Opus P1-1): checks only who owns
/// `127.0.0.1:<port>` inside this distro's PID namespace (no `reind` exec, no
/// login shell). Used when a running daemon's `uptime_ms` resets or version
/// changes.
pub fn build_owner_probe_script(port: u16) -> String {
    format!("set -u\n{}", proc_owner_check_snippet(port))
}

/// Captures the distribution's login-shell `PATH` once right before configure
/// or spawn (Opus P1-1, Opus P2-3). Never invoked on healthy supervisor ticks.
pub fn build_login_path_script() -> String {
    format!(
        r#"set -u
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
        start = PATH_START_MARKER,
        end = PATH_END_MARKER,
    )
}

/// Parses `login_path=...` printed by [`build_login_path_script`].
pub fn parse_login_path_output(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(val) = line.strip_prefix("login_path=") {
            if let Some(clean) = sanitize_login_path(val) {
                return Some(clean);
            }
        }
    }
    sanitize_login_path(stdout)
}

/// Parses key=value lines printed by [`build_probe_script`],
/// [`build_minimal_identity_probe_script`], or [`build_owner_probe_script`].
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
            "listening_start_ticks" if !value.is_empty() => {
                probe.listening_start_ticks = value.parse::<u64>().ok().filter(|t| *t > 0);
            }
            "listening_exe" if !value.is_empty() => {
                probe.listening_exe = Some(value.to_owned());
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
/// the exact owned process identity (`pid`, `start_ticks`, canonical `exe`,
/// `port`) before `exec` (which preserves PID and `/proc/$$/stat` start ticks),
/// and `exec`s `reind serve`.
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
    parts.push(format!("bin={}", sh_quote(reind_bin)));
    parts.push("state_dir=\"${XDG_DATA_HOME:-$HOME/.local/share}/rein\"".to_owned());
    parts.push("mkdir -p \"$state_dir\"".to_owned());
    parts.push(
        "canon_exe=\"$(readlink -f \"$bin\" 2>/dev/null || printf '%s' \"$bin\")\"".to_owned(),
    );
    parts.push("ticks=\"$(awk '{ sub(/^.*\\) /, \"\"); print $20 }' \"/proc/$$/stat\" 2>/dev/null || true)\"".to_owned());
    parts.push(format!(
        "printf 'pid=%s\\nstart_ticks=%s\\nexe=%s\\nport={port}\\n' \"$$\" \"$ticks\" \"$canon_exe\" > \"$state_dir/wsl-{port}.owner\""
    ));
    parts.push(format!("exec \"$bin\" serve --bind 127.0.0.1:{port}"));
    parts.join("; ")
}

/// Builds a strict fail-closed shutdown script (GPT P0-5) that signals ONLY the
/// exact owned `reind` process identified by `owner` (PID + `/proc/<pid>/stat`
/// start ticks + exact canonical executable + exact NUL-separated argv +
/// listening socket on `127.0.0.1:<port>`).
///
/// Revalidates process identity immediately before `SIGTERM` (with socket
/// ownership check) and again immediately before `SIGKILL` (exact PID +
/// `start_ticks` + `exe` + argv, without requiring the socket to still be open
/// during graceful drain). Never scans `/proc` by argument substring and fails
/// closed (exit 2, no signal sent) whenever ownership is ambiguous or changed.
pub fn build_stop_daemon_script(owner: &OwnedProcess) -> String {
    let expected_exe = sh_quote(&owner.exe_path);
    format!(
        "set -u\n\
         pid={pid}\n\
         expected_ticks={ticks}\n\
         expected_exe={exe}\n\
         port={port}\n\
         hex_port=$(printf '%04X' \"$port\")\n\
         ownerfile=\"${{XDG_DATA_HOME:-$HOME/.local/share}}/rein/wsl-$port.owner\"\n\
         if [ \"$pid\" -le 0 ] || [ \"$expected_ticks\" -le 0 ] || [ -z \"$expected_exe\" ]; then\n\
           exit 2\n\
         fi\n\
         verify_owner() {{\n\
           check_sock=\"$1\"\n\
           [ -d \"/proc/$pid\" ] || return 1\n\
           cur_ticks=\"$(awk '{{ sub(/^.*\\) /, \"\"); print $20 }}' \"/proc/$pid/stat\" 2>/dev/null || true)\"\n\
           [ \"$cur_ticks\" = \"$expected_ticks\" ] || return 1\n\
           raw_exe=\"$(readlink \"/proc/$pid/exe\" 2>/dev/null || true)\"\n\
           cur_exe=\"${{raw_exe% (deleted)}}\"\n\
           [ \"$cur_exe\" = \"$expected_exe\" ] || return 1\n\
           argv0=\"$(tr '\\0' '\\n' < \"/proc/$pid/cmdline\" 2>/dev/null | head -n 1 || true)\"\n\
           base=\"${{argv0##*/}}\"\n\
           case \"$base\" in\n\
             reind|h4rnd) ;;\n\
             *) return 1 ;;\n\
           esac\n\
           has_serve=0\n\
           has_bind=0\n\
           while IFS= read -r arg; do\n\
             [ \"$arg\" = \"serve\" ] && has_serve=1\n\
             [ \"$arg\" = \"127.0.0.1:$port\" ] && has_bind=1\n\
           done <<EOF_ARGS\n\
$(tr '\\0' '\\n' < \"/proc/$pid/cmdline\" 2>/dev/null || true)\n\
EOF_ARGS\n\
           [ \"$has_serve\" -eq 1 ] && [ \"$has_bind\" -eq 1 ] || return 1\n\
           if [ \"$check_sock\" = \"1\" ]; then\n\
             inodes=\"$(awk -v hp=\"$hex_port\" '$4==\"0A\" && ($2==(\"0100007F:\" hp) || $2==(\"00000000:\" hp)) {{ print $10 }}' /proc/net/tcp 2>/dev/null || true)\"\n\
             [ -n \"$inodes\" ] || return 1\n\
             matched=0\n\
             for ino in $inodes; do\n\
               if ls -l \"/proc/$pid/fd\" 2>/dev/null | grep -Fq \"socket:[$ino]\"; then\n\
                 matched=1\n\
                 break\n\
               fi\n\
             done\n\
             [ \"$matched\" -eq 1 ] || return 1\n\
           fi\n\
           return 0\n\
         }}\n\
         if ! verify_owner 1; then\n\
           exit 2\n\
         fi\n\
         kill -TERM \"$pid\" 2>/dev/null || true\n\
         for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do\n\
           if ! verify_owner 0; then\n\
             rm -f \"$ownerfile\" 2>/dev/null || true\n\
             exit 0\n\
           fi\n\
           sleep 0.2\n\
         done\n\
         if verify_owner 0; then\n\
           kill -KILL \"$pid\" 2>/dev/null || true\n\
         else\n\
           exit 2\n\
         fi\n\
         rm -f \"$ownerfile\" 2>/dev/null || true\n",
        pid = owner.pid,
        ticks = owner.start_ticks,
        exe = expected_exe,
        port = owner.port,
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
    fn probe_script_never_runs_login_shell_and_parses_owned_process() {
        let script = build_probe_script(Some(47801));
        assert!(
            !script.contains(" -lc "),
            "steady-state / identity probes must never invoke a login shell"
        );
        assert!(!build_minimal_identity_probe_script(Some(47801)).contains(" -lc "));
        assert!(!build_owner_probe_script(47801).contains(" -lc "));
        assert!(build_login_path_script().contains(" -lc "));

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
listening_start_ticks=987654\r\n\
listening_exe=/home/alice/.local/bin/reind\r\n";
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
        assert_eq!(
            probe.owned_process(47801),
            Some(OwnedProcess {
                pid: 4242,
                start_ticks: 987654,
                exe_path: "/home/alice/.local/bin/reind".into(),
                port: 47801,
            })
        );
        assert_eq!(
            parse_login_path_output(
                "login_path=motd __REIN_PATH_START__/home/alice/.nvm/bin:/usr/bin__REIN_PATH_END__\r\n"
            )
            .as_deref(),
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
    fn supervised_serve_command_exports_login_path_and_records_owner_identity() {
        let cmd = build_supervised_serve_command(
            "/home/alice/.local/bin/reind",
            47801,
            Some("/home/alice/.nvm/versions/node/v22/bin:/usr/bin"),
        );
        assert!(cmd.contains("export PATH='/home/alice/.nvm/versions/node/v22/bin:/usr/bin'"));
        assert!(cmd.contains("wsl-47801.owner"));
        assert!(cmd.contains("start_ticks="));
        assert!(cmd.contains("exec \"$bin\" serve --bind 127.0.0.1:47801"));
    }

    #[test]
    fn stop_daemon_script_verifies_exact_owner_without_scanning_unrelated_processes() {
        let owner = OwnedProcess {
            pid: 1234,
            start_ticks: 555666,
            exe_path: "/home/alice/.local/bin/reind".into(),
            port: 47801,
        };
        let script = build_stop_daemon_script(&owner);
        assert!(script.contains("pid=1234"));
        assert!(script.contains("expected_ticks=555666"));
        assert!(script.contains("expected_exe='/home/alice/.local/bin/reind'"));
        assert!(script.contains("verify_owner 1"));
        assert!(script.contains("verify_owner 0"));
        assert!(script.contains("kill -TERM"));
        assert!(script.contains("kill -KILL"));
        // Must NEVER scan `/proc/[0-9]*` for substring matches.
        assert!(!script.contains("/proc/[0-9]*"));
    }

    #[cfg(unix)]
    #[test]
    fn stop_daemon_script_never_signals_wrapper_text_arg_or_reused_pid() {
        use std::process::{Command, Stdio};

        // 1. Wrapper shell carrying `reind serve --bind 127.0.0.1:47888` in its `-c` string.
        let mut wrapper = Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 30 # /home/alice/.local/bin/reind serve --bind 127.0.0.1:47888",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn wrapper");

        // 2. Unrelated process carrying the daemon command as a plain text argument.
        let mut decoy = Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 30",
                "--",
                "/home/alice/.local/bin/reind",
                "serve",
                "--bind",
                "127.0.0.1:47888",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn decoy");

        // Read wrapper's real start_ticks to also test mismatched exe & reused-PID ticks.
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", wrapper.id())).unwrap();
        let real_ticks: u64 = stat
            .rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .parse()
            .unwrap();

        let cases = [
            // Wrapper shell with matching ticks but wrong executable (`/bin/sh` != `reind`).
            OwnedProcess {
                pid: wrapper.id(),
                start_ticks: real_ticks,
                exe_path: "/home/alice/.local/bin/reind".into(),
                port: 47888,
            },
            // Reused PID: same PID, different start_ticks.
            OwnedProcess {
                pid: wrapper.id(),
                start_ticks: real_ticks.saturating_add(9999),
                exe_path: "/bin/sh".into(),
                port: 47888,
            },
            // Process with `reind serve --bind 127.0.0.1:47888` as plain text arguments.
            OwnedProcess {
                pid: decoy.id(),
                start_ticks: real_ticks,
                exe_path: "/home/alice/.local/bin/reind".into(),
                port: 47888,
            },
        ];

        for owner in &cases {
            let script = build_stop_daemon_script(owner);
            let status = Command::new("/bin/sh")
                .args(["-c", &script])
                .status()
                .expect("run stop script");
            assert_eq!(
                status.code(),
                Some(2),
                "stop script must fail closed (exit 2) for decoy/reused owner {owner:?}"
            );
            assert!(
                wrapper.try_wait().unwrap().is_none(),
                "wrapper process must not be signalled"
            );
            assert!(
                decoy.try_wait().unwrap().is_none(),
                "decoy process must not be signalled"
            );
        }

        let _ = wrapper.kill();
        let _ = wrapper.wait();
        let _ = decoy.kill();
        let _ = decoy.wait();
    }
}
