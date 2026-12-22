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

/// Shutdown checks the recorded PID, start ticks, canonical executable and
/// listening port against the distro's procfs before both TERM and KILL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedProcess {
    pub pid: u32,
    pub start_ticks: u64,
    pub exe_path: String,
    pub port: u16,
}

// Bind the accepted socket (not just the listening socket) to the installed
// executable. procfs inside this distro can only see its own PIDs. During a
// staged upgrade Linux appends " (deleted)" to the original executable path.
pub(super) const BRIDGE_CHECK: &str = r#"
set -eu
(( BASH_VERSINFO[0] > 4 || BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 3 ))
export PATH="$HOME/.local/bin:$HOME/.rein/bin:$PATH"
bin=$(command -v reind || command -v h4rnd)
exe=$(readlink -f "$bin")
exec 3<>/dev/tcp/127.0.0.1/$1
sock=$(readlink /proc/$$/fd/3)
client=$(awk -v sock="$sock" '$4=="01" && "socket:[" $10 "]"==sock {print $2}' /proc/net/tcp)
[ -n "$client" ]
server=$(printf '0100007F:%04X' "$1")
for attempt in {1..10}; do
    inode=$(awk -v c="$client" -v s="$server" '$2==s && $3==c && $4=="01" && $10!=0 {print $10}' /proc/net/tcp)
    [ -z "$inode" ] || break
    sleep 0.02
done
[ -n "$inode" ]
p=/proc/$2
actual=$(readlink "$p/exe")
[ "${actual% (deleted)}" = "$exe" ]
[ "$(awk '{ sub(/^.*\) /, ""); print $20 }' "$p/stat")" = "$3" ]
readlink "$p"/fd/* 2>/dev/null | grep -Fxq "socket:[$inode]"
"#;

/// Exercise the real bridge through the accepted socket, including /dev/tcp.
/// The uncredentialed health sample also supports confirmed legacy updates.
pub fn build_bridge_health_script(owner: &OwnedProcess) -> String {
    format!(
        r#"exec bash --noprofile --norc -s -- {} {} {} <<'REIN_BRIDGE'
{BRIDGE_CHECK}
printf 'GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n' >&3
cat <&3
REIN_BRIDGE
"#,
        owner.port, owner.pid, owner.start_ticks
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ServiceState {
    #[default]
    Unknown,
    Inactive,
    Active(OwnedProcess),
}

/// Result of probing one WSL distribution (side-effect-free: never runs a login
/// shell or sources `.profile` / `.bashrc`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistroProbe {
    pub reind_path: Option<String>,
    pub reind_version: Option<String>,
    pub systemd: bool,
    pub missing_bash: bool,
    pub service: ServiceState,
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

/// Locate the installed executable and its exact loopback listener in the
/// distro PID namespace. Failure to inspect the TCP table is inconclusive.
fn proc_owner_check_snippet(port: u16) -> String {
    format!(
        r#"port={port}
address=$(printf '0100007F:%04X' "$port")
inode=$(awk -v addr="$address" '$4=="0A" && $2==addr {{ print $10 }}' /proc/net/tcp) || exit 2
listen_pid=
listen_ticks=
listen_exe=
if [ -n "$inode" ] && [ -n "$bin" ]; then
  expected=$(readlink -f "$bin") || exit 2
  for p in /proc/[0-9]*; do
    raw_exe=$(readlink "$p/exe" 2>/dev/null) || continue
    [ "${{raw_exe% (deleted)}}" = "$expected" ] || continue
    readlink "$p"/fd/* 2>/dev/null | grep -Fxq "socket:[$inode]" || continue
    [ -z "$listen_pid" ] || exit 2
    listen_pid=${{p#/proc/}}
    listen_ticks=$(awk '{{ sub(/^.*\) /, ""); print $20 }}' "$p/stat") || exit 2
    listen_exe=$expected
  done
fi
printf 'listening_pid=%s\nlistening_start_ticks=%s\nlistening_exe=%s\n' "$listen_pid" "$listen_ticks" "$listen_exe"
"#
    )
}

// Inspect the unit independently of the desktop port. A manager failure,
// transition, unrelated executable or ambiguous bind never means "inactive".
// Repeat this same check in the committing shell to catch a changed owner.
const SERVICE_IDENTITY: &str = r#"
service_identity() {
  props=$(systemctl --user show reind.service -p ActiveState -p MainPID) || return 2
  pid=$(printf '%s\n' "$props" | awk -F= '$1=="MainPID" {print $2}')
  state=$(printf '%s\n' "$props" | awk -F= '$1=="ActiveState" {print $2}')
  case "$state:$pid" in
    inactive:0|failed:0) echo inactive; return ;;
    active:*) [ "$pid" -gt 0 ] || return 1 ;;
    *) return 1 ;;
  esac
  p=/proc/$pid
  exe=$(readlink "$p/exe") || return 1
  expected=$(readlink -f "$bin") || return 1
  [ "${exe% (deleted)}" = "$expected" ] || return 1
  ticks=$(awk '{sub(/^.*\) /,""); print $20}' "$p/stat") || return 1
  hex=$(readlink "$p"/fd/* 2>/dev/null | awk '
    FILENAME=="-" {fd[$0]=1; next}
    $4=="0A" && $2~/^0100007F:/ && ("socket:[" $10 "]") in fd {print substr($2,10)}
  ' - /proc/net/tcp) || return 1
  [ "${#hex}" = 4 ] || return 1
  printf '%s %s %d %s\n' "$pid" "$ticks" "0x$hex" "$expected"
}
"#;

fn service_state(value: &str) -> ServiceState {
    if value == "inactive" {
        return ServiceState::Inactive;
    }
    let mut fields = value.splitn(4, ' ');
    let owner = (|| {
        Some(OwnedProcess {
            pid: fields.next()?.parse().ok()?,
            start_ticks: fields.next()?.parse().ok()?,
            port: fields.next()?.parse().ok()?,
            exe_path: fields.next()?.to_owned(),
        })
    })();
    match owner {
        Some(owner)
            if owner.pid > 0
                && owner.start_ticks > 0
                && owner.port > 0
                && owner.exe_path.starts_with('/') =>
        {
            ServiceState::Active(owner)
        }
        _ => ServiceState::Unknown,
    }
}

/// Builds a side-effect-free POSIX `sh` script that inspects a WSL
/// distribution's `reind` installation, systemd user manager, linger status,
/// computer name, journal id, token, and (when `expected_port` is given)
/// whether this distro's own `reind` process owns `127.0.0.1:<port>`.
///
/// Deliberately does **NOT** spawn a login shell (`$SHELL -lc`), so `.profile`
/// / `.bashrc` hooks (like `nvm` init or `ssh-agent`) never run on probes.
/// Use [`build_login_path_script`] only before configure/spawn.
pub fn build_probe_script(expected_port: Option<u16>) -> String {
    let identity = binary_identity();
    let port_check = port_check(expected_port);
    format!(
        r#"{identity}
{SERVICE_IDENTITY}
systemd="no"
service="unknown"
linger="no"
if [ -d /run/systemd/system ]; then
    systemd="yes"
    # On cold WSL boot systemd can mark a unit active several seconds
    # before its daemon binds. Sample the candidate port after that wait.
    for delay in 0 1 1 1 1 1; do
      [ "$delay" = 0 ] || sleep "$delay"
      if service=$(service_identity); then
        break
      elif [ "$?" = 2 ]; then
        # A failed query is not a unit waiting to bind. Only supervise
        # directly if the user manager is unreachable and no unit exists.
        service=unknown
        if ! systemctl --user show -p Version >/dev/null 2>&1; then
          systemd=no
          for dir in "${{XDG_CONFIG_HOME:-$HOME/.config}}" "$HOME/.config" "${{XDG_DATA_HOME:-$HOME/.local/share}}" "${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}" /etc /run /usr/local/lib /usr/lib /usr/local/share /usr/share; do
            for unit in "$dir/systemd/user/reind.service" "$dir/systemd/user/h4rnd.service"; do
              if [ -e "$unit" ] || [ -L "$unit" ]; then systemd=yes; fi
            done
          done
        fi
        break
      fi
      service=unknown
    done
    me="$(id -un 2>/dev/null || true)"
    if [ -n "$me" ] && [ -f "/var/lib/systemd/linger/$me" ]; then
      linger="yes"
    elif command -v loginctl >/dev/null 2>&1; then
      lg="$(loginctl show-user "$me" -p Linger --value 2>/dev/null || true)"
      [ "$lg" = "yes" ] && linger="yes"
    fi
fi
printf 'systemd=%s\n' "$systemd"
printf 'service=%s\n' "$service"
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

/// Ultra-minimal bounded identity probe retry: skips systemd,
/// linger, computer name, and login shells; checks only `reind` binary/version,
/// `journal_id`, `token`, and `/proc` socket owner.
pub fn build_minimal_identity_probe_script(expected_port: Option<u16>) -> String {
    format!("{}{}", binary_identity(), port_check(expected_port))
}

fn port_check(expected_port: Option<u16>) -> String {
    match expected_port {
        Some(port) => proc_owner_check_snippet(port),
        None => "printf 'listening_pid=\\nlistening_start_ticks=\\nlistening_exe=\\n'\n".to_owned(),
    }
}

fn binary_identity() -> &'static str {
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
if [ -d /run/systemd/system ]; then printf 'systemd=yes\n'; fi
command -v bash >/dev/null 2>&1 || printf 'missing_bash=yes\n'
printf 'reind_path=%s\n' "$bin"
if [ -n "$bin" ]; then
  ver="$("$bin" --version 2>/dev/null | head -n 1 || true)"
  printf 'reind_version=%s\n' "$ver"
  jid="$("$bin" journal-id 2>/dev/null | head -n 1 || true)"
  printf 'journal_id=%s\n' "$jid"
  tok="$("$bin" token 2>/dev/null | head -n 1 || true)"
  printf 'token=%s\n' "$tok"
fi
"#
}

/// Captures the distribution's login-shell `PATH` once right before configure
/// or spawn. Never invoked on healthy supervisor ticks.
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

/// Only an explicit empty path from a completed probe means absent. A
/// truncated result or an unreadable installed version cannot justify install.
pub fn checked_probe(stdout: &str) -> Result<DistroProbe, String> {
    let probe = parse_probe_output(stdout);
    if !stdout.lines().any(|l| l.starts_with("reind_path="))
        || !stdout.lines().any(|l| l.starts_with("listening_exe="))
        || (probe.reind_path.is_some() && probe.reind_version.is_none())
    {
        return Err("incomplete WSL identity probe".into());
    }
    Ok(probe)
}

/// Parses key=value lines printed by [`build_probe_script`],
/// [`build_minimal_identity_probe_script`].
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
            "missing_bash" => probe.missing_bash = value == "yes",
            "systemd" => probe.systemd = value == "yes",
            "service" => probe.service = service_state(value),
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
        script = lf_script(INSTALL_SH).trim_start_matches("#!/bin/sh\n"),
    )
}

/// `include_str!` keeps the checkout's line endings, and a Windows checkout may
/// be CRLF. dash reads the carriage return as part of each command, so
/// `set -eu` fails with "Illegal option -".
fn lf_script(script: &str) -> String {
    script.replace("\r\n", "\n")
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

/// Finish potentially slow setup before observing service ownership and work.
pub fn build_configure_script(
    reind_bin: &str,
    computer_name: Option<&str>,
    has_systemd: bool,
    login_path: Option<&str>,
) -> String {
    let mut lines = vec!["set -eu".to_owned(), format!("bin={}", sh_quote(reind_bin))];
    if let Some(name) = computer_name.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("\"$bin\" name {}", sh_quote(name)));
    }
    if has_systemd {
        lines.push(
            "if command -v loginctl >/dev/null 2>&1; then loginctl enable-linger \"$(id -un)\" >/dev/null 2>&1 || true; fi"
                .to_owned(),
        );
        lines.extend(systemd_path_dropin_lines(login_path));
        lines.push("systemctl --user daemon-reload".to_owned());
    } else {
        lines.push("\"$bin\" token >/dev/null".to_owned());
    }
    lines.join("\n") + "\n"
}

/// A changed unit can restart inside service install. Never follow it with
/// a second unconditional restart of the newly started process.
pub fn build_systemd_commit_script(bin: &str, port: u16, owner: Option<&OwnedProcess>) -> String {
    let expected = owner.map_or_else(
        || "inactive".into(),
        |p| format!("{} {} {} {}", p.pid, p.start_ticks, p.port, p.exe_path),
    );
    let command = if owner.is_some_and(|p| p.port == port) {
        "systemctl --user restart reind.service".to_owned()
    } else {
        format!("\"$bin\" --bind 127.0.0.1:{port} service install")
    };
    format!(
        r#"set -eu
bin={}
{SERVICE_IDENTITY}
identity=$(service_identity)
[ "$identity" = {} ] || exit 2
{command}
"#,
        sh_quote(bin),
        sh_quote(&expected)
    )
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
    parts.push(format!("exec \"$canon_exe\" serve --bind 127.0.0.1:{port}"));
    parts.join("; ")
}

/// The wrapper writes this tuple before exec. Observing an unrelated reind
/// in a later refresh does not give us permission to stop it. Require the
/// launch record, exact NUL-separated command, start time, executable and
/// listening socket at both signal boundaries.
pub fn build_stop_daemon_script(owner: &OwnedProcess) -> String {
    format!(
        r#"set -u
pid={pid}
expected_ticks={ticks}
expected_exe={exe}
port={port}
ownerfile="${{XDG_DATA_HOME:-$HOME/.local/share}}/rein/wsl-$port.owner"
[ "$pid" -gt 1 ] && [ "$expected_ticks" -gt 0 ] && [ -n "$expected_exe" ] || exit 2
address=$(printf '0100007F:%04X' "$port")
verify_owner() {{
  printf 'pid=%s\nstart_ticks=%s\nexe=%s\nport=%s\n' "$pid" "$expected_ticks" "$expected_exe" "$port" | cmp -s - "$ownerfile" || return 1
  p="/proc/$pid"
  raw_exe=$(readlink "$p/exe") || return 1
  [ "${{raw_exe% (deleted)}}" = "$expected_exe" ] || return 1
  printf '%s\0' "$expected_exe" serve --bind "127.0.0.1:$port" | cmp -s - "$p/cmdline" || return 1
  inode=$(awk -v addr="$address" '$4=="0A" && $2==addr {{print $10}}' /proc/net/tcp) || return 1
  [ -n "$inode" ] && readlink "$p"/fd/* 2>/dev/null | grep -Fxq "socket:[$inode]" || return 1
  [ "$(awk '{{ sub(/^.*\) /, ""); print $20 }}' "$p/stat")" = "$expected_ticks" ]
}}
verify_owner || exit 2
kill -TERM "$pid" || exit 2
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  [ -d "/proc/$pid" ] || exit 0
  sleep 0.2
done
verify_owner || exit 2
kill -KILL "$pid"
"#,
        pid = owner.pid,
        ticks = owner.start_ticks,
        exe = sh_quote(&owner.exe_path),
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
    fn only_complete_probe_can_establish_absence() {
        assert!(checked_probe("").is_err());
        assert!(checked_probe("reind_path=\n").is_err());
        assert!(checked_probe("reind_path=/bin/reind\nlistening_exe=\n").is_err());
        assert!(
            checked_probe("reind_path=\nlistening_exe=\n")
                .unwrap()
                .reind_path
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreachable_user_manager_skips_wait_and_only_falls_back_without_a_unit() {
        let dir = tempfile::tempdir().unwrap();
        let units = dir.path().join("systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        // Run the generated shell, with an isolated unit search path and
        // a failing bus. A sleep would signal a spurious cold-start wait.
        let script = build_probe_script(None)
            .replace(binary_identity(), "set -u\nbin=''\necho reind_path=")
            .replace("[ -d /run/systemd/system ]", "true")
            .replace(
                " /etc /run /usr/local/lib /usr/lib /usr/local/share /usr/share",
                "",
            );
        let run = |manager: &str| {
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("systemctl() {{ {manager}; }}\nloginctl() {{ return 1; }}\nsleep() {{ exit 88; }}\n{script}"))
                .env_clear()
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env("XDG_RUNTIME_DIR", dir.path())
                .output().unwrap();
            assert!(output.status.success());
            checked_probe(&String::from_utf8(output.stdout).unwrap()).unwrap()
        };
        assert!(!run("return 1").systemd);
        assert!(run(r#"[ "$3" = -p ]"#).systemd);
        std::fs::write(units.join("reind.service"), "").unwrap();
        let blocked = run("return 1");
        assert!(blocked.systemd);
        assert_eq!(blocked.service, ServiceState::Unknown);
    }

    #[test]
    fn probe_script_never_runs_login_shell_and_parses_owned_process() {
        let script = build_probe_script(Some(47801));
        assert!(
            !script.contains(" -lc "),
            "steady-state / identity probes must never invoke a login shell"
        );
        assert!(
            script.find("service=$(service_identity)").unwrap()
                < script.find("port=47801").unwrap()
        );
        assert!(!build_minimal_identity_probe_script(Some(47801)).contains(" -lc "));
        assert!(build_login_path_script().contains(" -lc "));

        let out = "\
reind_path=/home/alice/.local/bin/reind\r\n\
reind_version=reind 2.7.0\r\n\
journal_id=jrn_abc123\r\n\
token=tok_secret\r\n\
systemd=yes\r\n\
service=4242 987654 47800 /home/alice/.local/bin/reind\r\n\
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
        assert_eq!(
            probe.service,
            ServiceState::Active(probe.owned_process(47800).unwrap())
        );
        assert_eq!(
            parse_probe_output("systemd=yes").service,
            ServiceState::Unknown
        );
        assert_eq!(service_state("invalid"), ServiceState::Unknown);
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
    fn install_script_is_lf_even_from_a_crlf_checkout() {
        assert_eq!(
            lf_script("#!/bin/sh\r\nset -eu\r\n"),
            "#!/bin/sh\nset -eu\n"
        );
        let script = build_install_via_install_sh("2.8.0", None);
        assert!(!script.contains('\r'));
        assert!(script.lines().any(|line| line == "set -eu"));
    }

    #[test]
    fn configure_script_sets_name_linger_path_dropin_and_systemd_port() {
        let script = build_configure_script(
            "/home/alice/.local/bin/reind",
            Some("Ubuntu (WORKSTATION)"),
            true,
            Some("/home/alice/.nvm/bin:/usr/bin"),
        );
        assert!(script.contains("\"$bin\" name 'Ubuntu (WORKSTATION)'"));
        assert!(script.contains("loginctl enable-linger"));
        assert!(script.contains("10-wsl-path.conf"));
        assert!(script.contains("Environment=\"PATH=/home/alice/.nvm/bin:/usr/bin\""));
        assert!(!script.contains("service install"));
        let script = build_systemd_commit_script("/bin/reind", 47802, None);
        assert!(script.contains("identity=$(service_identity)"));
        assert!(!script.contains("restart reind.service"));
        assert!(script.contains("\"$bin\" --bind 127.0.0.1:47802 service install"));

        let no_systemd = build_configure_script("/home/alice/.local/bin/reind", None, false, None);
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
        assert!(cmd.contains("exec \"$canon_exe\" serve --bind 127.0.0.1:47801"));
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
        assert_eq!(script.matches("verify_owner || exit 2").count(), 2);
        assert!(script.contains("cmp -s - \"$ownerfile\""));
        assert!(script.contains(r#"readlink "$p"/fd/* 2>/dev/null | grep -Fxq "socket:[$inode]""#));
        assert!(script.contains("kill -TERM"));
        assert!(script.contains("kill -KILL"));
        // Must NEVER scan `/proc/[0-9]*` for substring matches.
        assert!(!script.contains("/proc/[0-9]*"));
    }

    #[cfg(target_os = "linux")]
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
