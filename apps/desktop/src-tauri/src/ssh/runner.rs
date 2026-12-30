//! Running the system `ssh`, `ssh-keygen` and the bundled `reind` for the
//! SSH flow (ADR-142). Plain `std::process`, no shell on this side: every
//! call is a program and an argument array. Tests point [`Programs`] at fake
//! scripts, since CI has no SSH server.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::args::{self, KnownHosts, sh_quote};
use super::askpass::{Askpass, Auth, Password};
use super::errors::{Failure, FailureKind, classify};
use super::hostkeys::{self, Fingerprint, Resolved};
use super::probe::{self, HostReport};
use super::process;
use super::target::SshTarget;

/// How long a quick SSH call may take (resolve, probe, a script).
pub const QUICK_TIMEOUT: Duration = Duration::from_secs(45);

/// How long copying reind to the host may take on a slow link.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// How long fetching and verifying a release here may take.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(600);

/// How long `pair --ssh` waits for a daemon it just started.
pub const START_WAIT_SECS: u64 = 30;

/// The programs the flow runs.
#[derive(Clone, Debug)]
pub struct Programs {
    /// The system `ssh`.
    pub ssh: PathBuf,
    /// The system `ssh-keygen`.
    pub keygen: PathBuf,
    /// This app's own `reind`, which fetches and verifies releases.
    pub reind: PathBuf,
}

/// What a finished process left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// The exit code; `None` when it was killed (a timeout) or by a signal.
    pub code: Option<i32>,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// Whether it ran out of time.
    pub timed_out: bool,
}

/// Runs `program` with `args`, feeding `stdin`, for at most `timeout`.
/// Output is read on its own threads, so a chatty process never blocks on a
/// full pipe.
///
/// The process leads a group of its own: at the deadline the whole group is
/// ended (a `ProxyCommand` helper with it), and its output is only waited
/// for a moment after, so nothing it started can hold the call past its
/// deadline (`process`). The same happens when `ssh` fails by itself first
/// (exit 255: its own `ConnectTimeout`, a dropped link), keeping that exit
/// code: a helper that outlived it would otherwise keep running.
pub fn run(
    program: &Path,
    arguments: &[String],
    stdin: Option<Vec<u8>>,
    timeout: Duration,
) -> std::io::Result<Output> {
    run_with_password(program, arguments, stdin, timeout, None)
}

fn run_with_password(
    program: &Path,
    arguments: &[String],
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    password: Option<Arc<Password>>,
) -> std::io::Result<Output> {
    let mut command = Command::new(program);
    let mut askpass = Askpass::prepare(&mut command, password)?;
    command
        .args(arguments)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let mut owned = process::spawn(&mut command)?;
    let writer = stdin.and_then(|bytes| {
        let mut pipe = owned.child.stdin.take()?;
        Some(std::thread::spawn(move || {
            // A remote side that stops reading is reported by its own exit.
            let _ = pipe.write_all(&bytes);
        }))
    });
    let stdout = process::Reader::start(owned.child.stdout.take());
    let stderr = process::Reader::start(owned.child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        Askpass::poll(&mut askpass);
        if let Some(code) = process::exit(&mut owned) {
            if code == Some(process::SSH_FAILED) {
                // Before reaping: helpers in its group end too.
                process::end(&mut owned);
            }
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if timed_out {
        // Ends what the process left in its group too, then reaps it.
        process::end(&mut owned);
    }
    let status = owned.child.wait().ok();
    if let Some(writer) = writer {
        let _ = process::join_for(writer, process::DRAIN_GRACE);
    }
    Ok(Output {
        code: if timed_out {
            None
        } else {
            status.and_then(|status| status.code())
        },
        stdout: stdout.finish(process::DRAIN_GRACE),
        stderr: stderr.finish(process::DRAIN_GRACE),
        timed_out,
    })
}

/// Keeps a console window from flashing up for each `ssh` on Windows.
#[cfg(windows)]
pub fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// Nothing to hide elsewhere.
#[cfg(not(windows))]
pub fn hide_console(_command: &mut Command) {}

/// A loopback port nothing listens on right now, preferring `wanted`.
pub fn free_port(wanted: Option<u16>) -> std::io::Result<u16> {
    if let Some(port) = wanted.filter(|port| *port != 0)
        && TcpListener::bind(("127.0.0.1", port)).is_ok()
    {
        return Ok(port);
    }
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// What one `/healthz` check on a loopback port found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The connection was refused: nothing listens there, so `ssh` has not
    /// bound its forward yet, or no longer holds it.
    Closed,
    /// Connecting failed another way (it timed out on a busy computer, the
    /// system ran short of sockets). That says nothing about the forward, so
    /// it is checked again rather than replaced.
    NoConnection,
    /// Something listens, but no daemon answered; `timed_out` when the
    /// check ran out of time rather than being turned away.
    NoAnswer {
        /// It ran out of time.
        timed_out: bool,
    },
    /// The daemon answered, with its version.
    Up(String),
    /// `cancelled` said to stop before it finished.
    Cancelled,
}

/// How long one read waits before `cancelled` is asked again.
const PROBE_READ_STEP: Duration = Duration::from_millis(100);

/// How long connecting to a loopback port may take: it is accepted or
/// refused at once.
#[cfg(not(windows))]
const PROBE_CONNECT: Duration = Duration::from_secs(1);

/// Windows retries a refused loopback connection for about two seconds
/// before it reports the refusal; a shorter wait would read a closed port as
/// a timeout.
#[cfg(windows)]
const PROBE_CONNECT: Duration = Duration::from_secs(3);

/// What a failed connection says: only a refusal means nothing listens.
fn connect_failed(error: &std::io::Error) -> Probe {
    if error.kind() == std::io::ErrorKind::ConnectionRefused {
        Probe::Closed
    } else {
        Probe::NoConnection
    }
}

/// Checks `/healthz` on a loopback port, for at most `timeout` (connecting,
/// sending and every read count against it, so a peer that trickles bytes
/// cannot stretch it), asking `cancelled` every [`PROBE_READ_STEP`] so a long
/// check never holds a stop. Through a forward, one check pays several link
/// round trips.
pub fn probe_health(port: u16, timeout: Duration, cancelled: &dyn Fn() -> bool) -> Probe {
    let started = Instant::now();
    let deadline = started + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    // A zero wait is refused by every socket call below.
    let at_least = |wait: Duration| wait.max(Duration::from_millis(1));
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        match TcpStream::connect_timeout(&address, at_least(timeout.min(PROBE_CONNECT))) {
            Ok(stream) => stream,
            Err(error) => return connect_failed(&error),
        };
    let turned_away = Probe::NoAnswer { timed_out: false };
    let out_of_time = Probe::NoAnswer { timed_out: true };
    if stream.set_write_timeout(Some(at_least(left()))).is_err()
        || stream
            .write_all(
                format!(
                    "GET /healthz?probe=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .is_err()
    {
        return if left().is_zero() {
            out_of_time
        } else {
            turned_away
        };
    }
    let mut response = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if cancelled() {
            return Probe::Cancelled;
        }
        let remaining = left();
        if remaining.is_zero() {
            return out_of_time;
        }
        if stream
            .set_read_timeout(Some(at_least(remaining.min(PROBE_READ_STEP))))
            .is_err()
        {
            return turned_away;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                response.extend_from_slice(&chunk[..read]);
                // A whole answer counts at once, even from a daemon that
                // keeps the connection open.
                if let Some(version) = parse_health(&response) {
                    return Probe::Up(version);
                }
                if response.len() >= 64 * 1024 {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    parse_health(&response).map_or(turned_away, Probe::Up)
}

/// The daemon's version from a `/healthz` response, or `None` when it is
/// not a daemon's healthy answer.
fn parse_health(response: &[u8]) -> Option<String> {
    let response = String::from_utf8_lossy(response);
    let (head, body) = response.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return None;
    }
    #[derive(Deserialize)]
    struct Health {
        status: String,
        #[serde(default)]
        version: Option<String>,
    }
    let health: Health = serde_json::from_str(body.trim()).ok()?;
    (health.status == "ok").then(|| health.version.unwrap_or_default())
}

/// What `/healthz` on a loopback port said: the daemon's version, or `None`
/// when nothing answered as a daemon.
#[cfg(all(test, unix))]
pub fn health(port: u16, timeout: Duration) -> Option<String> {
    match probe_health(port, timeout, &|| false) {
        Probe::Up(version) => Some(version),
        _ => None,
    }
}

/// Where reind lives on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostBinary {
    /// rein's own `~/.rein/bin/reind`.
    Ours,
    /// A verified release uploaded beside it under a name of its own
    /// (`reind.staged.<attempt>`, [`Ssh::upload`]), moved into place only
    /// once nothing it replaces is busy.
    Staged(String),
    /// One the person installed, by absolute path.
    At(String),
}

impl HostBinary {
    /// The binary as a shell word in a remote script.
    pub fn shell_word(&self) -> String {
        match self {
            Self::Ours => format!("\"$HOME/{}/reind\"", probe::INSTALL_DIR),
            Self::Staged(name) => format!("\"$HOME/{}/{name}\"", probe::INSTALL_DIR),
            Self::At(path) => sh_quote(path),
        }
    }
}

/// A host key the person has not trusted yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnknownHostKey {
    /// `host` or `host:port`, as the app shows it.
    pub host: String,
    /// Each key's fingerprint.
    pub fingerprints: Vec<Fingerprint>,
    /// The known-hosts lines trusting it would add; kept in the shell.
    #[serde(skip)]
    pub lines: Vec<String>,
}

/// What `pair --ssh` gave back.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Offer {
    /// The pairing link, with its one-time secret.
    pub uri: String,
    /// The daemon's address on the host.
    pub host: String,
    /// Its port.
    pub port: u16,
    /// Its Noise key, hex.
    pub daemon_key: String,
    /// The host reind's version.
    pub version: String,
    /// The computer's name.
    #[serde(default)]
    pub label: Option<String>,
}

/// What `fetch-release` prints without `--out`: which release would be
/// installed. Nothing was downloaded, so there is no checksum.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReleaseMeta {
    /// Its version.
    pub version: String,
}

/// The release fetched and verified on this computer. The checksum is
/// required: a download without one is never copied anywhere.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Fetched {
    /// Its version.
    pub version: String,
    /// The binary's SHA-256, hex.
    pub sha256: String,
}

/// What `pair --ssh` on the host answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Minted {
    /// A pairing to use.
    Offer(Offer),
    /// No daemon answers there yet.
    NotRunning,
    /// The daemon that answers is older than the reind asked (one just
    /// installed): it must be restarted onto the new binary first.
    Outdated(Outdated),
    /// `--upgrade` left the daemon as it was: it runs a turn, or could not
    /// say whether it does.
    Busy(Busy),
}

/// A running daemon older than the reind that was asked to pair.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Outdated {
    /// Its version, when it names one.
    #[serde(default, rename = "daemon_version")]
    pub version: Option<String>,
    /// Its turns in flight; `None` when its health check does not say.
    #[serde(default)]
    pub active_turns: Option<usize>,
}

/// What `pair --ssh --upgrade` says of a daemon it did not restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Busy {
    /// Why, in the host's words.
    #[serde(default)]
    pub detail: String,
    /// Whether the new binary is already in place (a turn started between
    /// its move and the restart).
    #[serde(default)]
    pub replaced: bool,
}

impl Busy {
    /// What the person reads.
    pub fn problem(&self) -> String {
        let detail = if self.detail.is_empty() {
            "reind on that computer is running a turn, or does not say whether it is"
        } else {
            self.detail.as_str()
        };
        format!(
            "{detail}; rein left it as it is. Add the computer again when the turn has finished"
        )
    }
}

/// What a forward runs: the `ssh` command, whether its standard input must be
/// held open (a mux client holding a session through a live master), and
/// what ends the forward in that master when the command is gone.
pub struct ForwardCommand {
    pub password: Option<Arc<Password>>,
    /// The program, `ssh`.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Hold standard input open for the life of the forward.
    pub hold_stdin: bool,
    /// The arguments of `ssh -O cancel` for this exact forward, when it runs
    /// through a master that keeps it after the command exits.
    pub cancel: Option<Vec<String>>,
}

/// Whether an offer's address is this host's loopback, as an SSH pairing's
/// must be: anything else would send the forward, and the one-time secret,
/// somewhere else.
pub fn loopback_host(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// The SSH side of the flow, for one desktop.
#[derive(Clone)]
pub struct Ssh {
    pub auth: Auth,
    /// The programs it runs.
    pub programs: Programs,
    /// The file of host keys the person confirmed in rein.
    pub rein_known_hosts: PathBuf,
    /// A private folder for key scans and fetched binaries.
    pub scratch: PathBuf,
}

impl Ssh {
    fn run_ssh(
        &self,
        arguments: &[String],
        stdin: Option<Vec<u8>>,
        timeout: Duration,
        password: Option<Arc<Password>>,
    ) -> Result<Output, Failure> {
        run_with_password(&self.programs.ssh, arguments, stdin, timeout, password).map_err(
            |error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    Failure::new(FailureKind::SshMissing, error.to_string())
                } else {
                    Failure::new(FailureKind::Other, error.to_string())
                }
            },
        )
    }

    /// The person's config for `target`.
    pub fn resolve(&self, target: &SshTarget) -> Result<Resolved, Failure> {
        let output = self.run_ssh(&args::resolve_args(target), None, QUICK_TIMEOUT, None)?;
        if output.code != Some(0) {
            return Err(Failure::new(classify(&output.stderr), output.stderr));
        }
        hostkeys::parse_resolved(&output.stdout)
            .ok_or_else(|| Failure::new(FailureKind::Other, "ssh -G named no host"))
    }

    fn known(&self, resolved: &Resolved) -> KnownHosts {
        KnownHosts {
            global_files: resolved.global_known_hosts.clone(),
            rein_file: self.rein_known_hosts.display().to_string(),
        }
    }

    /// Runs `remote` on the host, feeding it `stdin`. `ssh`'s own failures
    /// (exit 255) come back as a [`Failure`]; the remote command's exit code
    /// is the caller's to read.
    pub fn exec(
        &self,
        target: &SshTarget,
        remote: &str,
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Output, Failure> {
        let resolved = self.resolve(target)?;
        let password = self.auth.for_host(&resolved)?;
        let output = self.run_ssh(
            &args::exec_args(target, &self.known(&resolved), remote, password.is_some()),
            stdin,
            timeout,
            password.clone(),
        )?;
        if output.timed_out {
            return Err(Failure::new(
                FailureKind::Unreachable,
                "the SSH call timed out",
            ));
        }
        if output.code == Some(255) {
            let kind = classify(&output.stderr);
            if kind == FailureKind::AuthNeeded
                && let Some(password) = password
            {
                self.auth.clear_if(&Arc::downgrade(&password));
            }
            return Err(Failure::new(kind, output.stderr));
        }
        Ok(output)
    }

    /// Runs a POSIX script on the host through `sh -s`.
    pub fn script(
        &self,
        target: &SshTarget,
        script: &str,
        timeout: Duration,
    ) -> Result<Output, Failure> {
        self.exec(target, "sh -s", Some(script.as_bytes().to_vec()), timeout)
    }

    /// Signs in and reads the host.
    pub fn probe(&self, target: &SshTarget) -> Result<HostReport, Failure> {
        let output = self.script(target, probe::PROBE_SCRIPT, QUICK_TIMEOUT)?;
        probe::parse_report(&output.stdout).map_err(|_| {
            Failure::new(
                FailureKind::ShellUnsupported,
                format!("{}\n{}", output.stdout, output.stderr),
            )
        })
    }

    /// Reads the host's key without trusting it or signing in.
    pub fn scan_host_key(&self, target: &SshTarget) -> Result<UnknownHostKey, Failure> {
        let resolved = self.resolve(target)?;
        let dir = self
            .scratch
            .join(format!("scan-{}", super::store::new_id()));
        std::fs::create_dir_all(&dir)
            .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
        let scanned = dir.join("known_hosts");
        let empty = dir.join("empty");
        let result = (|| {
            std::fs::write(&scanned, b"")
                .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
            std::fs::write(&empty, b"")
                .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
            let output = self.run_ssh(
                &args::scan_args(target, &scanned, &empty),
                None,
                QUICK_TIMEOUT,
                None,
            )?;
            let lines =
                hostkeys::trusted_lines(&std::fs::read_to_string(&scanned).unwrap_or_default());
            if lines.is_empty() {
                return Err(Failure::new(classify(&output.stderr), output.stderr));
            }
            // The fingerprints are computed from exactly the lines trust adds.
            std::fs::write(&scanned, format!("{}\n", lines.join("\n")))
                .map_err(|error| Failure::new(FailureKind::Other, error.to_string()))?;
            let listed = run(
                &self.programs.keygen,
                &["-l".into(), "-f".into(), scanned.display().to_string()],
                None,
                QUICK_TIMEOUT,
            )
            .map_err(|error| Failure::new(FailureKind::SshMissing, error.to_string()))?;
            let fingerprints = hostkeys::parse_fingerprints(&listed.stdout);
            if fingerprints.is_empty() {
                return Err(Failure::new(FailureKind::Other, listed.stderr));
            }
            let host = if resolved.port == 22 {
                resolved.hostname.clone()
            } else {
                format!("{}:{}", resolved.hostname, resolved.port)
            };
            Ok(UnknownHostKey {
                host,
                fingerprints,
                lines,
            })
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Trusts host keys the person confirmed: appends them to rein's file.
    pub fn trust(&self, lines: &[String]) -> std::io::Result<()> {
        if let Some(parent) = self.rein_known_hosts.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.rein_known_hosts)?;
        for line in lines {
            writeln!(file, "{line}")?;
        }
        file.sync_all()
    }

    /// The newest release's version for `target`, read without downloading.
    pub fn latest_release(&self, target: &str) -> Result<String, Failure> {
        let output = run(
            &self.programs.reind,
            &["fetch-release".into(), "--target".into(), target.into()],
            None,
            QUICK_TIMEOUT,
        )
        .map_err(|error| Failure::new(FailureKind::ReleaseUnavailable, error.to_string()))?;
        parse_json_line::<ReleaseMeta>(&output.stdout)
            .filter(|_| output.code == Some(0))
            .map(|meta| meta.version)
            .ok_or_else(|| Failure::new(FailureKind::ReleaseUnavailable, output.stderr))
    }

    /// Fetches and verifies `version` for `target` with this app's reind,
    /// which refuses anything whose signature does not check out. Returns
    /// the binary and its hash.
    pub fn fetch_release(&self, target: &str, version: &str) -> Result<(Vec<u8>, String), Failure> {
        std::fs::create_dir_all(&self.scratch)
            .map_err(|error| Failure::new(FailureKind::ReleaseUnavailable, error.to_string()))?;
        let out = self
            .scratch
            .join(format!("reind-{}", super::store::new_id()));
        let output = run(
            &self.programs.reind,
            &[
                "fetch-release".into(),
                "--target".into(),
                target.into(),
                "--version".into(),
                version.into(),
                "--out".into(),
                out.display().to_string(),
            ],
            None,
            FETCH_TIMEOUT,
        );
        let read = std::fs::read(&out);
        let _ = std::fs::remove_file(&out);
        let output = output
            .map_err(|error| Failure::new(FailureKind::ReleaseUnavailable, error.to_string()))?;
        let fetched = parse_json_line::<Fetched>(&output.stdout)
            .filter(|_| output.code == Some(0))
            .ok_or_else(|| Failure::new(FailureKind::ReleaseUnavailable, output.stderr.clone()))?;
        let bytes =
            read.map_err(|error| Failure::new(FailureKind::ReleaseUnavailable, error.to_string()))?;
        Ok((bytes, fetched.sha256))
    }

    /// Copies a verified binary to `~/.rein/bin/reind.staged.<attempt>` on
    /// the host and returns it ([`HostBinary::Staged`]). The host checks the
    /// hash before it keeps the copy; [`Ssh::start_and_mint`] moves it into
    /// place.
    ///
    /// Every attempt writes and stages under names of its own, so two
    /// desktops (or two aliases of one host) adding it at once never delete
    /// or hash each other's copy. A copy that fails is deleted when the host
    /// can still be reached; copies an attempt left behind more than a day
    /// ago (an app that quit mid-upload, a link that dropped) are cleared
    /// when the next upload to that host starts.
    pub fn upload(
        &self,
        target: &SshTarget,
        binary: Vec<u8>,
        sha256: &str,
    ) -> Result<HostBinary, Failure> {
        if sha256.len() != 64 || !sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(Failure::new(FailureKind::InstallFailed, "bad checksum"));
        }
        let dir = probe::INSTALL_DIR;
        // Hex only, so it is one shell word as it is.
        let attempt = super::store::new_id();
        let part = format!("reind.part.{attempt}");
        let staged = format!("reind.staged.{attempt}");
        let prepared = self.script(target, &prepare_script(), QUICK_TIMEOUT)?;
        if prepared.code != Some(0) {
            return Err(Failure::new(FailureKind::InstallFailed, prepared.stderr));
        }
        // A plain redirect every login shell (sh, bash, zsh, fish, tcsh)
        // reads the same way; the bytes are the standard input.
        let copied = self
            .exec(
                target,
                &format!("cat > ~/{dir}/{part}"),
                Some(binary),
                UPLOAD_TIMEOUT,
            )
            .and_then(|copied| {
                if copied.code == Some(0) {
                    Ok(copied)
                } else {
                    Err(Failure::new(FailureKind::InstallFailed, copied.stderr))
                }
            });
        if let Err(failure) = copied {
            // Tens of megabytes per retry otherwise, for a day. Best effort:
            // a link that is gone leaves it to the next upload's clean-up.
            let script = format!("rm -f \"$HOME/{dir}/{part}\"\n");
            let _ = self.script(target, &script, DISCARD_TIMEOUT);
            return Err(failure);
        }
        let finish = format!(
            "f=\"$HOME/{dir}/{part}\"\n\
             if command -v sha256sum >/dev/null 2>&1; then s=$(sha256sum \"$f\" | cut -d ' ' -f 1)\n\
             elif command -v shasum >/dev/null 2>&1; then s=$(shasum -a 256 \"$f\" | cut -d ' ' -f 1)\n\
             else s=none; fi\n\
             if [ \"$s\" = {expected} ]; then chmod 700 \"$f\" && mv -f \"$f\" \"$HOME/{dir}/{staged}\" && echo installed\n\
             else rm -f \"$f\"; echo \"mismatch $s\"; fi\n",
            expected = sh_quote(&sha256.to_ascii_lowercase()),
        );
        let finished = self.script(target, &finish, QUICK_TIMEOUT)?;
        if finished
            .stdout
            .lines()
            .any(|line| line.trim() == "installed")
        {
            Ok(HostBinary::Staged(staged))
        } else {
            Err(Failure::new(
                FailureKind::InstallFailed,
                format!("{}{}", finished.stdout, finished.stderr),
            ))
        }
    }

    /// Mints a pairing on the host, waiting up to `wait_secs` for a daemon
    /// to answer there.
    ///
    /// With `upgrade`, reind on the host first brings its daemon onto
    /// `binary` itself (`pair --ssh --upgrade`): it checks the registered
    /// service is idle, moves a staged copy into place, checks again and only
    /// then starts or restarts it, all in that one process (ADR-142). The
    /// desktop never restarts a daemon on an answer from an earlier call.
    pub fn mint(
        &self,
        target: &SshTarget,
        binary: &HostBinary,
        wait_secs: u64,
        upgrade: bool,
    ) -> Result<Minted, Failure> {
        let upgrade = match (upgrade, binary) {
            (false, _) => String::new(),
            (true, HostBinary::Staged(_)) => {
                format!(" --upgrade --install-to {}", HostBinary::Ours.shell_word())
            }
            (true, _) => " --upgrade".to_owned(),
        };
        let script = format!(
            "exec {} pair --ssh --scope approve --scope terminal --scope files --scope admin --wait-secs {wait_secs}{upgrade}\n",
            binary.shell_word()
        );
        let output = self.script(
            target,
            &script,
            QUICK_TIMEOUT + Duration::from_secs(wait_secs),
        )?;
        if output.code == Some(3) {
            return Ok(Minted::NotRunning);
        }
        if output.code == Some(4) {
            // A line that cannot be read says nothing about turns: busy.
            let running = parse_json_line::<Outdated>(&output.stdout).unwrap_or_default();
            return Ok(Minted::Outdated(running));
        }
        if output.code == Some(5) {
            return Ok(Minted::Busy(
                parse_json_line::<Busy>(&output.stdout).unwrap_or_default(),
            ));
        }
        // A reind from before `pair --ssh` says so through its argument
        // parser: the person updates it there.
        if output.stderr.contains("--ssh") && output.stderr.contains("unexpected argument") {
            return Err(Failure::new(FailureKind::ReindTooOld, output.stderr));
        }
        let offer = parse_json_line::<Offer>(&output.stdout)
            .filter(|_| output.code == Some(0))
            .ok_or_else(|| {
                Failure::new(
                    FailureKind::PairFailed,
                    format!("{}{}", output.stdout, output.stderr),
                )
            })?;
        if !loopback_host(&offer.host) {
            return Err(Failure::new(
                FailureKind::PairFailed,
                format!("the computer offered {} instead of loopback", offer.host),
            ));
        }
        Ok(Minted::Offer(offer))
    }

    /// Deletes a staged release that will not be used.
    pub fn discard_staged(&self, target: &SshTarget, staged: &HostBinary) {
        if let HostBinary::Staged(_) = staged {
            let script = format!("rm -f {}\n", staged.shell_word());
            let _ = self.script(target, &script, QUICK_TIMEOUT);
        }
    }

    /// Makes sure `binary`'s reind answers on the host, starting it or
    /// restarting an older one, and mints a pairing there: one SSH call,
    /// `pair --ssh --upgrade`, in which reind on the host checks that the
    /// daemon is idle right before it moves a staged release into place and
    /// again right before the restart (ADR-142).
    ///
    /// A daemon running a turn, or one that does not say, is left as it is
    /// ([`FailureKind::DaemonBusy`]); a staged release it did not move is
    /// deleted, so the next restart there does not change the binary.
    pub fn start_and_mint(
        &self,
        target: &SshTarget,
        binary: &HostBinary,
    ) -> Result<Offer, Failure> {
        let staged = matches!(binary, HostBinary::Staged(_));
        let minted = self.mint(target, binary, START_WAIT_SECS, true);
        let failure = match minted {
            Ok(Minted::Offer(offer)) => return Ok(offer),
            Ok(Minted::NotRunning) => Failure::new(
                FailureKind::StartFailed,
                "reind did not answer after it was started",
            ),
            Ok(Minted::Outdated(running)) => Failure::new(
                FailureKind::StartFailed,
                format!(
                    "an older reind ({}) still answers on that computer; stop it, then try again",
                    running.version.as_deref().unwrap_or("unknown version")
                ),
            ),
            Ok(Minted::Busy(busy)) => {
                if staged && !busy.replaced {
                    self.discard_staged(target, binary);
                }
                return Err(Failure::new(FailureKind::DaemonBusy, busy.problem()));
            }
            Err(failure) => failure,
        };
        if staged {
            self.discard_staged(target, binary);
        }
        Err(failure)
    }

    /// The command for a forward: through the person's live master when
    /// `ssh -O check` finds one (a host behind 2FA), else a direct one that
    /// never multiplexes.
    pub fn forward_command(
        &self,
        target: &SshTarget,
        local_port: u16,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<ForwardCommand, Failure> {
        let resolved = self.resolve(target)?;
        let password = self.auth.for_host(&resolved)?;
        if password.is_none()
            && let Some(control_path) = resolved.control_path.as_deref()
        {
            let live = self
                .run_ssh(
                    &args::check_args(target, control_path),
                    None,
                    QUICK_TIMEOUT,
                    None,
                )
                .is_ok_and(|output| output.code == Some(0));
            if live {
                return Ok(ForwardCommand {
                    password: None,
                    program: self.programs.ssh.clone(),
                    args: args::mux_forward_args(
                        target,
                        control_path,
                        local_port,
                        remote_host,
                        remote_port,
                    ),
                    hold_stdin: true,
                    cancel: Some(args::cancel_args(
                        target,
                        control_path,
                        local_port,
                        remote_host,
                        remote_port,
                    )),
                });
            }
        }
        Ok(ForwardCommand {
            program: self.programs.ssh.clone(),
            args: args::forward_args(
                target,
                &self.known(&resolved),
                local_port,
                remote_host,
                remote_port,
                password.is_some(),
            ),
            password,
            hold_stdin: false,
            cancel: None,
        })
    }
}

/// How long deleting a failed upload's copy may take.
const DISCARD_TIMEOUT: Duration = Duration::from_secs(20);

/// How old a copy another upload left must be before an upload deletes it,
/// in minutes: a day.
const ABANDONED_AFTER_MINUTES: u32 = 24 * 60;

/// The script an upload runs first: makes the install folder and deletes the
/// copies earlier uploads abandoned there more than a day ago.
///
/// Only rein's own names are matched: the old fixed `reind.part` and
/// `reind.staged`, and the `.<16 hex>` ones each attempt makes now. A
/// person's `reind.staged.backup` or `reind.partial` is never touched.
///
/// The age is `-mmin +1440`, which GNU, BSD/macOS and BusyBox `find` all read
/// as "more than 1440 minutes". `-mtime +0` is not portable: BSD/macOS round
/// a file's age up to whole days, so there it matched a copy a second old,
/// and an upload deleted another's copy mid-write. A `find` without `-mmin`
/// fails, and then nothing is deleted.
fn prepare_script() -> String {
    let dir = probe::INSTALL_DIR;
    let hex = "[0-9a-f]".repeat(16);
    format!(
        "umask 077\nmkdir -p \"$HOME/{dir}\" || exit 1\n\
         find \"$HOME/{dir}\" -maxdepth 1 -type f \\( -name reind.part -o -name reind.staged \
         -o -name 'reind.part.{hex}' -o -name 'reind.staged.{hex}' \\) \
         -mmin +{ABANDONED_AFTER_MINUTES} -exec rm -f {{}} + 2>/dev/null\n\
         exit 0\n"
    )
}

/// The last line of `text` that reads as a `T`.
fn parse_json_line<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
    text.lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .find_map(|line| serde_json::from_str(line).ok())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A fake program: a shell script that logs its arguments and standard
    /// input to `log`, prints `stdout`, and exits with `code`.
    fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A fake `ssh`: `-G` resolves every host; anything else runs `body`.
    fn fake_ssh(dir: &Path, body: &str) -> Ssh {
        let log = dir.join("log");
        let ssh = fake(
            dir,
            "ssh",
            &format!(
                "if [ \"$1\" = -G ]; then printf 'hostname box.example.com\\nport 22\\nuser me\\nuserknownhostsfile {known}\\nglobalknownhostsfile /etc/ssh/ssh_known_hosts\\n'; exit 0; fi\n\
                 echo \"ARGS $*\" >> {log}\n{body}",
                known = dir.join("user_known").display(),
                log = log.display(),
            ),
        );
        let keygen = fake(
            dir,
            "ssh-keygen",
            "echo '256 SHA256:fakefingerprint box.example.com (ED25519)'",
        );
        // Prints what the real `fetch-release` prints: the metadata alone
        // without `--out`, the checksum too with it.
        let reind = fake(
            dir,
            "reind",
            "case \"$*\" in *--out*) out=\"\"; prev=\"\"; for a in \"$@\"; do [ \"$prev\" = --out ] && out=$a; prev=$a; done; printf 'binary' > \"$out\"; \
             echo '{\"version\":\"2.7.0\",\"target\":\"x86_64-unknown-linux-musl\",\"sha256\":\"'\"$(printf %064d 0)\"'\"}';; \
             *) echo '{\"version\":\"2.7.0\",\"target\":\"x86_64-unknown-linux-musl\"}';; esac",
        );
        Ssh {
            auth: Auth::default(),
            programs: Programs { ssh, keygen, reind },
            rein_known_hosts: dir.join("rein_known_hosts"),
            scratch: dir.join("scratch"),
        }
    }

    #[test]
    fn a_probe_runs_its_script_on_standard_input_with_strict_options() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "cat > /dev/null; printf 'rein-probe 1\\nos Darwin\\narch arm64\\nharness claude yes\\nharness codex no\\nharness opencode no\\nrein-probe-end\\n'",
        );
        let target = SshTarget::parse("me@box").unwrap();
        let report = ssh.probe(&target).unwrap();
        assert_eq!(report.target.as_deref(), Some("aarch64-apple-darwin"));
        assert_eq!(report.harnesses_missing, vec!["codex", "opencode"]);
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert!(log.contains("BatchMode=yes"), "{log}");
        assert!(log.contains("StrictHostKeyChecking=yes"), "{log}");
        assert!(log.contains("-- me@box sh -s"), "{log}");
    }

    #[test]
    fn ssh_failures_come_back_as_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "echo 'me@box: Permission denied (publickey).' >&2; exit 255",
        );
        let target = SshTarget::parse("me@box").unwrap();
        assert_eq!(
            ssh.probe(&target).unwrap_err().kind,
            FailureKind::AuthNeeded
        );

        let missing = Ssh {
            programs: Programs {
                ssh: dir.path().join("no-such-ssh"),
                ..ssh.programs.clone()
            },
            ..ssh.clone()
        };
        assert_eq!(
            missing.probe(&target).unwrap_err().kind,
            FailureKind::SshMissing
        );
    }

    #[test]
    fn a_shell_that_cannot_run_the_probe_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "cat > /dev/null; echo 'This account is currently not available.'; exit 1",
        );
        let target = SshTarget::parse("box").unwrap();
        assert_eq!(
            ssh.probe(&target).unwrap_err().kind,
            FailureKind::ShellUnsupported
        );
    }

    #[test]
    fn an_unknown_host_key_is_shown_and_only_trusted_on_request() {
        let dir = tempfile::tempdir().unwrap();
        // The scan writes the key to the file named in UserKnownHostsFile,
        // as `accept-new` does, then fails to sign in.
        let ssh = fake_ssh(
            dir.path(),
            "for a in \"$@\"; do case \"$a\" in UserKnownHostsFile=*) f=${a#UserKnownHostsFile=}; f=${f#\\\"}; f=${f%\\\"}; echo 'box.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFake=' > \"$f\";; esac; done\n\
             echo 'me@box: Permission denied (publickey).' >&2; exit 255",
        );
        let target = SshTarget::parse("me@box").unwrap();
        let key = ssh.scan_host_key(&target).unwrap();
        assert_eq!(key.host, "box.example.com");
        assert_eq!(key.fingerprints[0].sha256, "SHA256:fakefingerprint");
        assert_eq!(
            key.lines,
            vec!["box.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFake="]
        );
        // Nothing is trusted yet, and the scan left nothing behind.
        assert!(!ssh.rein_known_hosts.exists());
        assert_eq!(std::fs::read_dir(&ssh.scratch).unwrap().count(), 0);
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert!(log.contains("StrictHostKeyChecking=accept-new"), "{log}");
        assert!(log.contains("PubkeyAuthentication=no"), "{log}");

        ssh.trust(&key.lines).unwrap();
        assert_eq!(
            std::fs::read_to_string(&ssh.rein_known_hosts).unwrap(),
            "box.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFake=\n"
        );
    }

    #[test]
    fn a_minted_pairing_is_read_and_a_stopped_daemon_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "script=$(cat)\ncase \"$script\" in *'--wait-secs 0'*) echo '{\"error\":\"not_running\"}'; exit 3;; esac\n\
             echo '{\"uri\":\"rein://pair?x\",\"host\":\"127.0.0.1\",\"port\":47800,\"expires_at\":1,\"daemon_key\":\"ab\",\"version\":\"2.7.0\",\"label\":\"box\",\"scopes\":[]}'",
        );
        let target = SshTarget::parse("box").unwrap();
        assert_eq!(
            ssh.mint(&target, &HostBinary::Ours, 0, false).unwrap(),
            Minted::NotRunning
        );
        let Minted::Offer(offer) = ssh.mint(&target, &HostBinary::Ours, 30, false).unwrap() else {
            panic!("an offer");
        };
        assert_eq!(offer.port, 47800);
        assert_eq!(offer.uri, "rein://pair?x");
    }

    #[test]
    fn the_release_is_read_from_its_metadata_and_downloads_keep_their_checksum() {
        // Both shapes the real `reind fetch-release` prints: the version alone
        // for a lookup, and the version with a checksum for a download.
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(dir.path(), "");
        assert_eq!(
            ssh.latest_release("x86_64-unknown-linux-musl").unwrap(),
            "2.7.0"
        );
        let (bytes, sha256) = ssh
            .fetch_release("x86_64-unknown-linux-musl", "2.7.0")
            .unwrap();
        assert_eq!(bytes, b"binary");
        assert_eq!(sha256, "0".repeat(64));

        // A download line without its checksum is refused.
        let unsigned = Ssh {
            programs: Programs {
                reind: fake(
                    dir.path(),
                    "reind-unsigned",
                    "echo '{\"version\":\"2.7.0\",\"target\":\"x86_64-unknown-linux-musl\"}'",
                ),
                ..ssh.programs.clone()
            },
            ..ssh.clone()
        };
        assert_eq!(
            unsigned
                .fetch_release("x86_64-unknown-linux-musl", "2.7.0")
                .unwrap_err()
                .kind,
            FailureKind::ReleaseUnavailable
        );
        assert_eq!(
            parse_json_line::<Fetched>(r#"{"version":"2.7.0","target":"x"}"#),
            None
        );
    }

    #[test]
    fn an_offer_for_anything_but_loopback_is_refused() {
        assert!(loopback_host("127.0.0.1"));
        assert!(loopback_host("127.0.0.2"));
        assert!(loopback_host("::1"));
        assert!(loopback_host("[::1]"));
        assert!(!loopback_host("192.168.1.20"));
        assert!(!loopback_host("box.example.com"));
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "cat > /dev/null; echo '{\"uri\":\"rein://pair?x\",\"host\":\"192.168.1.20\",\"port\":47800,\"expires_at\":1,\"daemon_key\":\"ab\",\"version\":\"2.7.0\",\"scopes\":[]}'",
        );
        let target = SshTarget::parse("box").unwrap();
        assert_eq!(
            ssh.mint(&target, &HostBinary::Ours, 0, false)
                .unwrap_err()
                .kind,
            FailureKind::PairFailed
        );
    }

    #[test]
    fn a_reind_from_before_ssh_pairing_is_named_too_old() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "cat > /dev/null; echo \"error: unexpected argument '--ssh' found\" >&2; exit 2",
        );
        let target = SshTarget::parse("box").unwrap();
        assert_eq!(
            ssh.mint(&target, &HostBinary::Ours, 0, false)
                .unwrap_err()
                .kind,
            FailureKind::ReindTooOld
        );
    }

    /// The SSH calls a fake host logged, one line each.
    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("ARGS "))
            .map(str::to_owned)
            .collect()
    }

    /// A host whose reind answers `pair --ssh --upgrade` with `answer` and
    /// `code`, keeping the script it was sent in `dir/script`.
    fn host_answering(dir: &Path, answer: &str, code: i32) -> Ssh {
        fake_ssh(
            dir,
            &format!(
                "script=$(cat)
                 case \"$script\" in *'rm -f'*'reind.staged'*) touch {dir}/discarded; exit 0;; esac
                 printf '%s' \"$script\" > {dir}/script
                 echo '{answer}'; exit {code}",
                dir = dir.display(),
            ),
        )
    }

    #[test]
    fn the_idle_check_install_and_restart_are_one_call_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = host_answering(
            dir.path(),
            r#"{"uri":"rein://pair?new","host":"127.0.0.1","port":47800,"expires_at":1,"daemon_key":"ab","version":"2.7.0"}"#,
            0,
        );
        let target = SshTarget::parse("box").unwrap();
        let offer = ssh
            .start_and_mint(&target, &HostBinary::Staged("reind.staged.0a1b".into()))
            .unwrap();
        assert_eq!(offer.uri, "rein://pair?new");
        assert_eq!(
            calls(dir.path()).len(),
            1,
            "no install or restart chained over separate SSH calls"
        );
        let script = std::fs::read_to_string(dir.path().join("script")).unwrap();
        assert!(
            script.contains("reind.staged.0a1b\" pair --ssh"),
            "the staged release does it: {script}"
        );
        assert!(
            script.contains("--upgrade --install-to \"$HOME/.rein/bin/reind\""),
            "{script}"
        );
        assert!(!script.contains("service restart"), "{script}");

        // A reind already in place restarts itself onto nothing new.
        let dir = tempfile::tempdir().unwrap();
        let ssh = host_answering(
            dir.path(),
            r#"{"uri":"rein://pair?x","host":"127.0.0.1","port":47800,"expires_at":1,"daemon_key":"ab","version":"2.7.0"}"#,
            0,
        );
        ssh.start_and_mint(&target, &HostBinary::Ours).unwrap();
        let script = std::fs::read_to_string(dir.path().join("script")).unwrap();
        assert!(script.contains("--upgrade"), "{script}");
        assert!(!script.contains("--install-to"), "{script}");
    }

    #[test]
    fn a_daemon_that_stays_old_after_the_restart_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = host_answering(
            dir.path(),
            r#"{"error":"daemon_outdated","daemon_version":"2.6.0","active_turns":0}"#,
            4,
        );
        let target = SshTarget::parse("box").unwrap();
        let failure = ssh.start_and_mint(&target, &HostBinary::Ours).unwrap_err();
        assert_eq!(failure.kind, FailureKind::StartFailed);
        assert!(failure.detail.contains("2.6.0"), "{}", failure.detail);
    }

    #[test]
    fn a_busy_daemon_is_reported_and_an_unmoved_staged_copy_goes() {
        for (answer, moved) in [
            (
                r#"{"error":"daemon_busy","detail":"reind 2.6.0 is running with 2 active turn(s)","replaced":false}"#,
                false,
            ),
            // Turned busy between the move and the restart: the new binary
            // stays for the next restart.
            (
                r#"{"error":"daemon_busy","detail":"reind 2.6.0 is running with 1 active turn(s)","replaced":true}"#,
                true,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ssh = host_answering(dir.path(), answer, 5);
            let target = SshTarget::parse("box").unwrap();
            let failure = ssh
                .start_and_mint(&target, &HostBinary::Staged("reind.staged.0a1b".into()))
                .unwrap_err();
            assert_eq!(failure.kind, FailureKind::DaemonBusy, "{answer}");
            assert!(failure.detail.contains("2.6.0"), "{}", failure.detail);
            assert_eq!(dir.path().join("discarded").exists(), !moved, "{answer}");
        }
    }

    #[test]
    fn every_call_leaves_the_persons_known_hosts_to_their_config() {
        // A home folder with a space: rein never names the person's files,
        // so ssh reads them as the config says, and a changed key there is
        // still refused as changed rather than offered as new.
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "for a in \"$@\"; do case \"$a\" in UserKnownHostsFile=*) echo 'renamed the person files' >&2; exit 9;; esac; done\n\
             echo '@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@' >&2\n\
             echo '@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @' >&2\n\
             echo 'Offending ED25519 key in /home/Jo Ann/.ssh/known_hosts:3' >&2\n\
             echo 'Host key verification failed.' >&2; exit 255",
        );
        let target = SshTarget::parse("me@box").unwrap();
        assert_eq!(
            ssh.probe(&target).unwrap_err().kind,
            FailureKind::HostKeyChanged
        );
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert!(log.contains("GlobalKnownHostsFile="), "{log}");
        assert!(log.contains("rein_known_hosts"), "{log}");
    }

    #[test]
    fn a_forward_goes_through_a_live_master_and_otherwise_never_multiplexes() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("master-live");
        let ssh_bin = fake(
            dir.path(),
            "ssh",
            &format!(
                "if [ \"$1\" = -G ]; then printf 'hostname box\\nport 22\\ncontrolpath /home/Jo Ann/.ssh/cm-box\\n'; exit 0; fi\n\
                 for a in \"$@\"; do [ \"$a\" = check ] && {{ [ -e {live} ] && exit 0 || exit 255; }}; done\n\
                 exit 0",
                live = live.display(),
            ),
        );
        let ssh = Ssh {
            auth: Auth::default(),
            programs: Programs {
                ssh: ssh_bin,
                keygen: PathBuf::from("ssh-keygen"),
                reind: PathBuf::from("reind"),
            },
            rein_known_hosts: dir.path().join("rein_known_hosts"),
            scratch: dir.path().join("scratch"),
        };
        let target = SshTarget::parse("box").unwrap();

        let direct = ssh
            .forward_command(&target, 52011, "127.0.0.1", 47800)
            .unwrap();
        assert!(!direct.hold_stdin);
        assert_eq!(direct.cancel, None);
        assert!(direct.args.contains(&"ControlMaster=no".to_owned()));
        assert!(direct.args.contains(&"ControlPath=none".to_owned()));
        assert!(direct.args.contains(&"ControlPersist=no".to_owned()));

        std::fs::write(&live, b"").unwrap();
        let shared = ssh
            .forward_command(&target, 52011, "127.0.0.1", 47800)
            .unwrap();
        assert!(shared.hold_stdin);
        assert!(
            shared
                .args
                .contains(&"ControlPath=\"/home/Jo Ann/.ssh/cm-box\"".to_owned())
        );
        let cancel = shared.cancel.expect("a cancel for the master's forward");
        assert!(cancel.windows(2).any(|pair| pair == ["-O", "cancel"]));
        assert!(cancel.contains(&"127.0.0.1:52011:127.0.0.1:47800".to_owned()));
    }

    #[test]
    fn an_upload_is_checked_on_the_host_before_it_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "last=\"\"; for a in \"$@\"; do last=$a; done\n\
             case \"$last\" in 'sh -s') cat > /dev/null; echo mismatch abc;; *) cat > /dev/null;; esac",
        );
        let target = SshTarget::parse("box").unwrap();
        let error = ssh
            .upload(&target, b"binary".to_vec(), &"a".repeat(64))
            .unwrap_err();
        assert_eq!(error.kind, FailureKind::InstallFailed);
        assert!(
            ssh.upload(&target, b"binary".to_vec(), "not-a-hash")
                .is_err()
        );
    }

    #[test]
    fn two_uploads_to_one_host_at_once_both_land_whole() {
        // Two desktops (or two aliases of one host) add it at once. With one
        // shared `reind.part`, one's clean-up deleted the other's copy
        // mid-write, or both wrote the same file, and the hash check failed.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let arrived = dir.path().join("arrived");
        std::fs::create_dir_all(&arrived).unwrap();
        // Runs each remote command on a fake home. Both copies are written
        // before either upload goes on, so their steps interleave.
        let ssh = fake_ssh(
            dir.path(),
            &format!(
                "last=\"\"; for a in \"$@\"; do last=$a; done\n\
                 export HOME={home}\n\
                 case \"$last\" in 'cat >'*) sh -c \"$last\" || exit 1\n\
                   touch {arrived}/$$\n\
                   n=0; while [ $n -lt 200 ]; do set -- {arrived}/*; [ $# -ge 2 ] && break; sleep 0.05; n=$((n+1)); done\n\
                   exit 0;; esac\n\
                 exec sh -c \"$last\"",
                home = home.display(),
                arrived = arrived.display(),
            ),
        );
        let uploads = [
            (
                b"binary-a".to_vec(),
                "353797a12e4fbdb499f56f11b2b24ab86179b605b65b259358c00aed8b53541d",
            ),
            (
                b"binary-b".to_vec(),
                "c19071f0c029f1a0ec6522cd09848a66b5c1eca6ebd723a868a42332ba1f998e",
            ),
        ]
        .map(|(bytes, sha256)| {
            let ssh = ssh.clone();
            std::thread::spawn(move || {
                let target = SshTarget::parse("box").unwrap();
                ssh.upload(&target, bytes.clone(), sha256)
                    .map(|staged| (staged, bytes))
            })
        });
        let bin = home.join(probe::INSTALL_DIR);
        let mut names = Vec::new();
        for upload in uploads {
            let (staged, bytes) = upload.join().unwrap().expect("both uploads land");
            let HostBinary::Staged(name) = staged else {
                panic!("a staged binary");
            };
            assert_eq!(std::fs::read(bin.join(&name)).unwrap(), bytes, "{name}");
            names.push(name);
        }
        assert_ne!(names[0], names[1]);
        // Nothing half-written is left.
        let left: Vec<String> = std::fs::read_dir(&bin)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("reind.part"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn an_upload_clears_copies_abandoned_more_than_a_day_ago_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(probe::INSTALL_DIR);
        std::fs::create_dir_all(&bin).unwrap();
        let ssh = fake_ssh(
            dir.path(),
            &format!(
                "last=\"\"; for a in \"$@\"; do last=$a; done\nexport HOME={home}\nexec sh -c \"$last\"",
                home = home.display(),
            ),
        );
        let now = std::time::SystemTime::now();
        let old = now - Duration::from_secs(3 * 24 * 3600);
        // Minutes old: another upload's copy, mid-write or not yet moved.
        // BSD/macOS `find -mtime +0` matched these.
        let fresh = now - Duration::from_secs(10 * 60);
        let abandoned = [
            "reind.part",
            "reind.staged",
            "reind.part.0123456789abcdef",
            "reind.staged.fedcba9876543210",
        ];
        let kept_old = [
            "reind",
            // The person's own files that only look like rein's.
            "reind.staged.backup",
            "reind.partial",
            "reind.part.dead",
            "reind.part.0123abcd",
            "reind.part.0123456789abcdef.bak",
            "reind.part.0123456789ABCDEF",
            "reind.stagedcopy",
        ];
        let kept_fresh = [
            "reind.part.1111222233334444",
            "reind.staged.5555666677778888",
        ];
        for (names, at) in [
            (&abandoned[..], old),
            (&kept_old[..], old),
            (&kept_fresh[..], fresh),
        ] {
            for name in names {
                std::fs::File::create(bin.join(name))
                    .unwrap()
                    .set_modified(at)
                    .unwrap();
            }
        }
        let target = SshTarget::parse("box").unwrap();
        let HostBinary::Staged(staged) = ssh
            .upload(
                &target,
                b"binary-a".to_vec(),
                "353797a12e4fbdb499f56f11b2b24ab86179b605b65b259358c00aed8b53541d",
            )
            .unwrap()
        else {
            panic!("a staged binary");
        };
        let mut left: Vec<String> = std::fs::read_dir(&bin)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let mut expected: Vec<String> = kept_old
            .iter()
            .chain(&kept_fresh)
            .map(|name| (*name).to_owned())
            .chain([staged])
            .collect();
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn the_clean_up_age_reads_the_same_on_every_find() {
        // The test above runs GNU find only. BSD/macOS find rounds `-mtime`
        // ages up to whole days, so `-mtime +0` matched a second-old copy
        // there; `-mmin +1440` means "over a day" on GNU, BSD and BusyBox.
        let script = prepare_script();
        assert!(script.contains("-mmin +1440"), "{script}");
        assert!(!script.contains("-mtime"), "{script}");
        assert!(!script.contains('*'), "rein's names only: {script}");
    }

    #[test]
    fn a_failed_copy_deletes_its_part() {
        // A link that drops mid-copy left tens of megabytes behind per retry.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(probe::INSTALL_DIR);
        std::fs::create_dir_all(&bin).unwrap();
        let ssh = fake_ssh(
            dir.path(),
            &format!(
                "last=\"\"; for a in \"$@\"; do last=$a; done\nexport HOME={home}\n\
                 case \"$last\" in 'cat >'*) sh -c \"$last\"; echo 'client_loop: send disconnect: Broken pipe' >&2; exit 255;; esac\n\
                 exec sh -c \"$last\"",
                home = home.display(),
            ),
        );
        let target = SshTarget::parse("box").unwrap();
        let failure = ssh
            .upload(
                &target,
                b"binary-a".to_vec(),
                "353797a12e4fbdb499f56f11b2b24ab86179b605b65b259358c00aed8b53541d",
            )
            .unwrap_err();
        assert!(failure.detail.contains("Broken pipe"), "{}", failure.detail);
        let left: Vec<String> = std::fs::read_dir(&bin)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_daemon_is_found_by_its_health_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let expected = format!(
                "GET /healthz?probe=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            let mut request = vec![0; expected.len()];
            socket.read_exact(&mut request).unwrap();
            assert_eq!(request, expected.as_bytes());
            // An older daemon ignores the query and includes diagnostics.
            let body = r#"{"status":"ok","version":"2.7.0","threads":25}"#;
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        assert_eq!(
            health(port, Duration::from_secs(2)).as_deref(),
            Some("2.7.0")
        );
        server.join().unwrap();
        // Nothing listening is no daemon.
        let closed = free_port(None).unwrap();
        assert_eq!(health(closed, Duration::from_millis(300)), None);
    }

    /// A loopback listener whose first connection gets `serve`; the socket
    /// stays open until `serve` returns. Returns its port.
    fn serve_once(serve: impl FnOnce(TcpStream) + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((socket, _)) = listener.accept() {
                serve(socket);
            }
        });
        port
    }

    const HEALTHY: &str =
        "HTTP/1.1 200 OK\r\nContent-Length: 33\r\n\r\n{\"status\":\"ok\",\"version\":\"2.7.0\"}";

    /// Reads the check's request.
    fn read_request(socket: &mut TcpStream) {
        let mut request = [0u8; 1024];
        let _ = socket.read(&mut request);
    }

    #[test]
    fn a_check_tells_its_four_results_apart() {
        let _ports = super::super::forward::hold_test_ports();
        let never = || false;

        // Nothing listens: refused, at once.
        let closed = free_port(None).unwrap();
        let began = Instant::now();
        assert_eq!(
            probe_health(closed, Duration::from_secs(2), &never),
            Probe::Closed
        );
        assert!(began.elapsed() < Duration::from_millis(500));

        // A daemon answers.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            let _ = socket.write_all(HEALTHY.as_bytes());
        });
        assert_eq!(
            probe_health(port, Duration::from_secs(2), &never),
            Probe::Up("2.7.0".into())
        );

        // A daemon that answers and keeps the connection open: up at once,
        // not at the end of the budget.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            let _ = socket.write_all(HEALTHY.as_bytes());
            std::thread::sleep(Duration::from_secs(5));
        });
        let began = Instant::now();
        assert_eq!(
            probe_health(port, Duration::from_secs(3), &never),
            Probe::Up("2.7.0".into())
        );
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "{:?}",
            began.elapsed()
        );

        // Something listens and turns the check away.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            let _ =
                socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
        });
        assert_eq!(
            probe_health(port, Duration::from_secs(2), &never),
            Probe::NoAnswer { timed_out: false }
        );
        let port = serve_once(drop);
        assert_eq!(
            probe_health(port, Duration::from_secs(2), &never),
            Probe::NoAnswer { timed_out: false }
        );

        // Something listens and never answers: out of time, on time.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            std::thread::sleep(Duration::from_secs(5));
        });
        let began = Instant::now();
        assert_eq!(
            probe_health(port, Duration::from_millis(300), &never),
            Probe::NoAnswer { timed_out: true }
        );
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(300), "{took:?}");
        assert!(took < Duration::from_millis(600), "{took:?}");

        // A stop during a long check.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            std::thread::sleep(Duration::from_secs(5));
        });
        let began = Instant::now();
        let stop_at = began + Duration::from_millis(200);
        assert_eq!(
            probe_health(port, Duration::from_secs(5), &|| Instant::now() >= stop_at),
            Probe::Cancelled
        );
        assert!(
            began.elapsed() < Duration::from_millis(500),
            "{:?}",
            began.elapsed()
        );
    }

    #[test]
    fn a_peer_that_trickles_bytes_cannot_stretch_a_check() {
        let _ports = super::super::forward::hold_test_ports();
        // Every read succeeded, and the deadline was only looked at after a
        // read that timed out, so a byte every 50 ms held the check for as
        // long as the peer kept going.
        let port = serve_once(|mut socket| {
            read_request(&mut socket);
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n");
            for _ in 0..200 {
                if socket.write_all(b"X").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let began = Instant::now();
        assert_eq!(
            probe_health(port, Duration::from_millis(400), &|| false),
            Probe::NoAnswer { timed_out: true }
        );
        let took = began.elapsed();
        assert!(took < Duration::from_millis(700), "{took:?}");
    }

    #[test]
    fn only_a_refused_connection_means_nothing_listens() {
        // A timeout on a busy computer, or a socket the system could not
        // give, says nothing about the forward: replacing it at once tore
        // down a working tunnel.
        use std::io::{Error, ErrorKind};
        assert_eq!(
            connect_failed(&Error::from(ErrorKind::ConnectionRefused)),
            Probe::Closed
        );
        for kind in [
            ErrorKind::TimedOut,
            ErrorKind::WouldBlock,
            ErrorKind::AddrNotAvailable,
            ErrorKind::OutOfMemory,
            ErrorKind::Other,
        ] {
            assert_eq!(
                connect_failed(&Error::from(kind)),
                Probe::NoConnection,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_kept_port_is_reused_when_free() {
        // Another test may take a port between the two calls; one of a few
        // tries must see the kept port come back.
        let reused = (0..5).any(|_| {
            let port = free_port(None).unwrap();
            free_port(Some(port)).unwrap() == port
        });
        assert!(reused);
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = held.local_addr().unwrap().port();
        assert_ne!(free_port(Some(busy)).unwrap(), busy);
    }

    #[test]
    fn a_timed_out_call_ends_its_proxy_helper_and_returns_at_its_deadline() {
        // Like `ssh` through a `ProxyCommand` that ignores SIGTERM: the helper
        // shares its standard error. Killing `ssh` alone left the helper
        // running and the call waiting for it to close that pipe.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper");
        let ssh = fake(
            dir.path(),
            "ssh",
            &format!(
                "sh -c 'trap \"\" TERM; i=0; while [ $i -lt 20 ]; do sleep 1; i=$((i+1)); done' &\n\
                 echo $! > {pid}\n\
                 echo 'ssh: connecting through the proxy' >&2\n\
                 sleep 30",
                pid = pid_file.display(),
            ),
        );
        let started = Instant::now();
        let output = run(&ssh, &[], None, Duration::from_millis(500)).unwrap();
        assert!(output.timed_out);
        assert_eq!(output.code, None);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "returned {:?} after it started",
            started.elapsed()
        );
        assert!(output.stderr.contains("connecting"), "{}", output.stderr);
        let helper = process::tests::wait_for_pid(&pid_file);
        let deadline = Instant::now() + Duration::from_secs(3);
        while process::tests::running(helper) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process::tests::running(helper),
            "the proxy helper ended with ssh"
        );
    }

    #[test]
    fn an_ssh_that_gives_up_first_ends_its_proxy_helper_and_keeps_its_exit_code() {
        // `ssh`'s own ConnectTimeout ends it with 255 long before rein's
        // deadline, while a `ProxyCommand` helper that ignores SIGHUP and
        // SIGTERM lingers holding its standard error. The call only waited
        // for that pipe and left the helper running.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper");
        let ssh = fake(
            dir.path(),
            "ssh",
            &format!(
                "sh -c 'trap \"\" TERM HUP; i=0; while [ $i -lt 20 ]; do sleep 1; i=$((i+1)); done' &\n\
                 echo $! > {pid}\n\
                 echo 'ssh: connect to host box port 22: Connection timed out' >&2\n\
                 exit 255",
                pid = pid_file.display(),
            ),
        );
        let started = Instant::now();
        let output = run(&ssh, &[], None, Duration::from_secs(30)).unwrap();
        assert!(!output.timed_out);
        assert_eq!(output.code, Some(255));
        assert!(output.stderr.contains("timed out"), "{}", output.stderr);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "returned {:?} after it started",
            started.elapsed()
        );
        let helper = process::tests::wait_for_pid(&pid_file);
        let deadline = Instant::now() + Duration::from_secs(3);
        while process::tests::running(helper) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process::tests::running(helper),
            "the proxy helper ended with ssh"
        );
    }

    #[test]
    fn a_call_that_succeeds_leaves_its_group_alone() {
        // Only a failed `ssh` (255) or a timeout ends the group: a helper a
        // successful call leaves behind is not rein's to judge.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper");
        let program = fake(
            dir.path(),
            "ok",
            &format!(
                "sh -c 'i=0; while [ $i -lt 5 ]; do sleep 1; i=$((i+1)); done' >/dev/null 2>&1 &\n\
                 echo $! > {pid}\necho done",
                pid = pid_file.display(),
            ),
        );
        let output = run(&program, &[], None, Duration::from_secs(10)).unwrap();
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, "done\n");
        let helper = process::tests::wait_for_pid(&pid_file);
        assert!(process::tests::running(helper));
        // SAFETY: ends the test's own helper.
        unsafe { libc::kill(helper, libc::SIGKILL) };
    }

    #[test]
    fn a_slow_process_is_stopped_at_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let slow = fake(dir.path(), "slow", "sleep 5");
        let output = run(&slow, &[], None, Duration::from_millis(200)).unwrap();
        assert!(output.timed_out);
        assert_eq!(output.code, None);
    }
}
