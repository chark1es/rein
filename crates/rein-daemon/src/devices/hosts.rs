//! Device hosts: other computers whose devices this one reaches over SSH
//! (ADR-153).
//!
//! A person with admin access saves a host in Settings → Labs. rein then runs
//! the same device tools there that it runs here, through the system `ssh`,
//! with that account's own config, keys and known hosts. It stores no secret,
//! never asks for a password and never accepts a new host key: a host has to
//! work with a plain `ssh <host>` first. Nothing is installed on it.
//!
//! `ssh` hands the remote command to the login shell as one string, so every
//! word is quoted here ([`remote_command`]).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::{DEVICE_HOST_LABEL_MAX, DeviceHostConfig};
use serde::{Deserialize, Serialize};

use super::command::{self, ToolOutput};
use super::providers::simlock::Lease;
use super::toolchain::Toolchain;

/// The longest address accepted.
const TARGET_MAX: usize = 320;
/// How long `ssh` may take to connect, on top of a tool's own time.
const CONNECT_SECS: u64 = 10;
/// How long the probe that finds a host's tools may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// How often a shared connection that ended is dialed again.
const SHARED_RETRY: Duration = Duration::from_secs(60);

/// Checks what a person typed for a host's address and returns it trimmed:
/// `user@host`, `host:port` or an SSH alias. It becomes an argument of `ssh`,
/// so anything that could read as an option or an `ssh_config` token is
/// refused.
pub fn check_target(raw: &str) -> Result<String, &'static str> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("Type user@host or an SSH alias");
    }
    if value.len() > TARGET_MAX {
        return Err("The address is too long");
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':' | '+'))
    {
        return Err("An address has only letters, digits and . - _ @ : +");
    }
    let host = match value.split_once('@') {
        Some((user, host)) if !user.is_empty() && !user.contains(':') => host,
        Some(_) => return Err("Use user@host, host or an SSH alias"),
        None => value,
    };
    if value.starts_with('-') || host.is_empty() || host.starts_with('-') || host.contains('@') {
        return Err("Use user@host, host or an SSH alias");
    }
    if host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err() {
        let port = host
            .split_once(':')
            .filter(|(name, _)| !name.is_empty())
            .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|(_, port)| port.parse::<u16>().ok());
        if port.is_none_or(|port| port == 0) {
            return Err("Use user@host, host or an SSH alias");
        }
    }
    Ok(value.to_owned())
}

/// Checks a host's name and returns it trimmed.
pub fn check_label(raw: &str) -> Result<String, &'static str> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("Give the device host a name");
    }
    if value.chars().count() > DEVICE_HOST_LABEL_MAX {
        return Err("The name is too long");
    }
    if value.chars().any(char::is_control) {
        return Err("A name has no line breaks or control characters");
    }
    Ok(value.to_owned())
}

/// Whether `id` has the form [`new_id`] gives one.
pub fn plausible_host_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && !id.starts_with('-')
        && id != super::LOCAL_HOST
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// An id for a new host named `label`, unlike any in `taken`.
pub fn new_id(label: &str, taken: &[DeviceHostConfig]) -> String {
    let mut slug = String::new();
    for c in label.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(32);
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() { "host" } else { slug };
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_owned()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|id| plausible_host_id(id) && taken.iter().all(|host| host.id != *id))
        .expect("some number is free")
}

/// Quotes one word for a POSIX shell.
pub fn sh_word(value: &str) -> String {
    // The rule for a device's `sh` is the rule for any.
    command::android_shell_word(value)
}

/// How to run a program on the computer the devices are on, as data: the
/// thread CLI reads it back in another process (see [`super::agent_cli`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum Route {
    /// This computer.
    Local,
    /// A device host.
    Ssh {
        /// The system `ssh`.
        ssh: PathBuf,
        /// Its arguments before the remote command: options, port, `--` and
        /// the destination.
        args: Vec<String>,
        /// `PATH` on the host.
        path: String,
    },
}

/// The options every call carries: the person's own config and keys, no
/// prompt, no new host key, and nothing forwarded back to this computer.
fn ssh_args(target: &str) -> Vec<String> {
    let mut args = vec!["-T".to_owned()];
    for option in [
        "BatchMode=yes",
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "StrictHostKeyChecking=yes",
        "UpdateHostKeys=no",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ClearAllForwardings=yes",
        "PermitLocalCommand=no",
        "RemoteCommand=none",
        "RequestTTY=no",
        // A live master of the person's own is used, never started.
        "ControlMaster=no",
        "ControlPersist=no",
    ] {
        args.extend(["-o".to_owned(), option.to_owned()]);
    }
    let host = target.rsplit('@').next().unwrap_or(target);
    let destination = match target.rsplit_once(':') {
        Some((destination, port)) if host.parse::<std::net::Ipv6Addr>().is_err() => {
            args.extend(["-p".to_owned(), port.to_owned()]);
            destination
        }
        _ => target,
    };
    args.extend(["--".to_owned(), destination.to_owned()]);
    args
}

/// The one string `ssh` hands the host's login shell: `program` with `args`,
/// found and run with `path`, with `vars` set.
pub fn remote_command(
    path: &str,
    vars: &[(&str, &str)],
    program: &Path,
    args: &[String],
) -> String {
    let mut words = vec!["env".to_owned(), sh_word(&format!("PATH={path}"))];
    words.extend(
        vars.iter()
            .map(|(name, value)| sh_word(&format!("{name}={value}"))),
    );
    words.push(sh_word(&program.to_string_lossy()));
    words.extend(args.iter().map(|arg| sh_word(arg)));
    words.join(" ")
}

/// A connection rein keeps open so each command does not sign in again.
/// Only an extra: without it every command dials for itself.
struct Shared {
    /// Ends with rein, with the host, or when Devices goes off.
    child: tokio::process::Child,
    dir: tempfile::TempDir,
}

/// The SSH side of one device host.
pub struct SshHost {
    ssh: PathBuf,
    target: String,
    shared: Mutex<(Option<Shared>, Option<Instant>)>,
}

impl std::fmt::Debug for SshHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshHost")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl SshHost {
    /// `target` passed [`check_target`].
    pub fn new(ssh: PathBuf, target: String) -> Arc<Self> {
        Arc::new(Self {
            ssh,
            target,
            shared: Mutex::new((None, None)),
        })
    }

    /// The arguments before the remote command, through the shared
    /// connection while it is up.
    fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(live) = &mut shared.0
            && live.child.try_wait().is_ok_and(|ended| ended.is_none())
            && live.dir.path().join("s").exists()
        {
            args.extend([
                "-o".to_owned(),
                format!("ControlPath={}", live.dir.path().join("s").display()),
            ]);
        }
        args.extend(ssh_args(&self.target));
        args
    }

    /// Opens the shared connection unless it is up or was tried lately.
    /// Called once the host has answered, so it never dials a dead one.
    fn share(&self) {
        // OpenSSH on Windows shares no connections.
        if cfg!(windows) {
            return;
        }
        let mut shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(live) = &mut shared.0
            && live.child.try_wait().is_ok_and(|ended| ended.is_none())
        {
            return;
        }
        if shared.1.is_some_and(|at| at.elapsed() < SHARED_RETRY) {
            return;
        }
        shared.1 = Some(Instant::now());
        // Not the data folder: a socket's path has a limit near 100 bytes.
        let Ok(dir) = tempfile::Builder::new()
            .prefix("rein-ssh-")
            .tempdir_in("/tmp")
        else {
            return;
        };
        // Whoever reaches the socket reaches the host.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let private = std::fs::Permissions::from_mode(0o700);
            if std::fs::set_permissions(dir.path(), private).is_err() {
                return;
            }
        }
        let child = tokio::process::Command::new(&self.ssh)
            // The first value of an option wins, so these come first.
            .args(["-N", "-o", "ControlMaster=yes", "-o"])
            .arg(format!("ControlPath={}", dir.path().join("s").display()))
            .args(ssh_args(&self.target))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        shared.0 = child.ok().map(|child| Shared { child, dir });
    }

    async fn run_remote(&self, remote: String, timeout: Duration) -> Result<ToolOutput, String> {
        let mut args = self.args();
        args.push(remote);
        command::run(
            &self.ssh,
            &args,
            timeout + Duration::from_secs(CONNECT_SECS),
        )
        .await
    }

    /// Asks the host which system it runs and where its tools are.
    pub async fn probe(self: &Arc<Self>) -> Result<Reach, String> {
        let output = self
            .run_remote(format!("sh -c {}", sh_word(PROBE)), PROBE_TIMEOUT)
            .await?;
        let reach = read_probe(&output.text(), self)?;
        self.share();
        Ok(reach)
    }
}

/// Prints what rein needs to know about a host, one `rein:name=value` a line,
/// so a login message around it does no harm. A non-interactive `ssh` often
/// has a bare `PATH`, so the usual install folders are added after it.
const PROBE: &str = r#"PATH="$PATH:$HOME/.local/bin:$HOME/.bun/bin:$HOME/.volta/bin:/opt/homebrew/bin:/usr/local/bin"
export PATH
say() { echo "rein:$1=$2"; }
first() { for p in "$@"; do if [ -f "$p" ] && [ -x "$p" ]; then echo "$p"; return; fi; done; }
sdk() { first "${ANDROID_HOME:-/nonexistent}/$1" "${ANDROID_SDK_ROOT:-/nonexistent}/$1" "$HOME/Library/Android/sdk/$1" "$HOME/Android/Sdk/$1"; }
adb=$(command -v adb) || adb=$(sdk platform-tools/adb)
emulator=$(sdk emulator/emulator)
[ -n "$emulator" ] || emulator=$(command -v emulator)
say os "$(uname -s)"
say home "$HOME"
say path "$PATH"
say adb "$adb"
say emulator "$emulator"
say xcrun "$(command -v xcrun)"
say serve-sim "$(command -v serve-sim)"
say agent-device "$(command -v agent-device)"
"#;

fn read_probe(output: &str, host: &Arc<SshHost>) -> Result<Reach, String> {
    let value = |name: &str| {
        output
            .lines()
            .filter_map(|line| line.trim().strip_prefix("rein:")?.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_owned())
            .filter(|value| !value.is_empty())
    };
    // Only an absolute path is a program: a login shell's alias is not.
    let tool = |name: &str| {
        value(name)
            .filter(|path| path.starts_with('/'))
            .map(PathBuf::from)
    };
    let macos = match value("os").as_deref() {
        Some("Darwin") => true,
        Some("Linux") => false,
        _ => return Err("the device host is not a Mac or Linux computer".into()),
    };
    let (Some(path), Some(home)) = (value("path"), value("home")) else {
        return Err("the device host did not say where its tools are".into());
    };
    Ok(Reach {
        exec: Exec::Ssh {
            host: Arc::clone(host),
            path,
        },
        tools: Toolchain {
            adb: tool("adb"),
            emulator: tool("emulator"),
            xcrun: tool("xcrun").filter(|_| macos),
            serve_sim: tool("serve-sim").filter(|_| macos),
            agent_device: tool("agent-device"),
            macos,
        },
        home: Some(home),
    })
}

/// Runs device tools on one computer.
#[derive(Clone, Debug)]
pub enum Exec {
    /// This computer.
    Local,
    /// A device host.
    Ssh {
        /// The connection.
        host: Arc<SshHost>,
        /// `PATH` there.
        path: String,
    },
    /// The worker of a Simlock pool, for the one device leased there.
    Simlock(Arc<Lease>),
}

impl Exec {
    /// Runs `program` with `args`, as [`command::run`] does here.
    pub async fn run(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ToolOutput, String> {
        match self {
            Self::Local => command::run(program, args, timeout).await,
            Self::Ssh { host, path } => {
                host.run_remote(remote_command(path, &[], program, args), timeout)
                    .await
            }
            Self::Simlock(lease) => lease.exec(program, args, timeout).await,
        }
    }

    /// Whether this is another computer.
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Ssh { .. })
    }

    /// The same way there, for another process.
    pub fn route(&self) -> Route {
        match self {
            // What an agent runs for a pool's device runs here.
            Self::Local | Self::Simlock(_) => Route::Local,
            Self::Ssh { host, path } => Route::Ssh {
                ssh: host.ssh.clone(),
                args: ssh_args(&host.target),
                path: path.clone(),
            },
        }
    }
}

/// A computer the hub reaches devices on, and its tools.
#[derive(Clone, Debug)]
pub struct Reach {
    /// How to run them.
    pub exec: Exec,
    /// Where they are, on that computer.
    pub tools: Toolchain,
    /// The home folder there; `None` for this computer.
    pub home: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_that_could_be_an_option_or_a_token_is_refused() {
        for good in [
            "mini",
            "me@mini.local",
            "me@10.0.0.4:2222",
            "me@fe80::1",
            " mini ",
        ] {
            assert_eq!(check_target(good).as_deref(), Ok(good.trim()), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "me@-oProxyJump",
            "a b",
            "a;b",
            "a%h",
            "me@",
            "@mini",
            "me:pass@mini",
            "mini:",
            "mini:0",
            "mini:99999",
            "$(id)",
        ] {
            assert!(check_target(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ids_are_plain_unique_and_never_the_local_one() {
        let host = |id: &str| DeviceHostConfig {
            id: id.into(),
            label: id.into(),
            target: "x".into(),
        };
        assert_eq!(new_id("Mac mini (desk)", &[]), "mac-mini-desk");
        assert_eq!(new_id("Mac mini", &[host("mac-mini")]), "mac-mini-2");
        assert_eq!(new_id("Local", &[]), "local-2");
        assert_eq!(new_id("端末", &[]), "host");
        assert!(!plausible_host_id("a/b"));
    }

    #[test]
    fn every_call_is_strict_and_forwards_nothing_and_ends_options_first() {
        let args = ssh_args("me@mini:2222");
        for option in [
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ForwardAgent=no",
            "ClearAllForwardings=yes",
            "ControlMaster=no",
        ] {
            assert!(args.contains(&option.to_owned()), "{option}");
        }
        assert_eq!(args[args.len() - 4..], ["-p", "2222", "--", "me@mini"]);
        assert_eq!(ssh_args("me@fe80::1").last().unwrap(), "me@fe80::1");
    }

    #[test]
    fn a_remote_command_is_quoted_for_the_login_shell() {
        assert_eq!(
            remote_command(
                "/usr/bin:/opt/my tools",
                &[("A", "b c")],
                Path::new("/opt/adb"),
                &["-s".into(), "it's; reboot".into(), String::new()],
            ),
            r"env 'PATH=/usr/bin:/opt/my tools' 'A=b c' /opt/adb -s 'it'\''s; reboot' ''"
        );
    }

    #[test]
    fn a_probe_reads_past_a_login_message_and_only_takes_absolute_paths() {
        let ssh = SshHost::new("ssh".into(), "mini".into());
        let reach = read_probe(
            "Welcome!\nrein:os=Darwin\nrein:home=/Users/me\nrein:path=/usr/bin:/a=b\nrein:adb=adb: aliased\nrein:xcrun=/usr/bin/xcrun\nrein:serve-sim=\n",
            &ssh,
        )
        .unwrap();
        assert_eq!(reach.tools.xcrun, Some("/usr/bin/xcrun".into()));
        assert_eq!(reach.tools.adb, None);
        assert_eq!(reach.tools.serve_sim, None);
        assert!(matches!(&reach.exec, Exec::Ssh { path, .. } if path == "/usr/bin:/a=b"));
        assert!(read_probe("rein:os=MINGW64\n", &ssh).is_err());
        assert!(read_probe("", &ssh).is_err());
    }
}
