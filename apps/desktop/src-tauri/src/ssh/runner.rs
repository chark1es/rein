//! Running the system `ssh`, `ssh-keygen` and the bundled `reind` for the
//! SSH flow (ADR-142). Plain `std::process`, no shell on this side: every
//! call is a program and an argument array. Tests point [`Programs`] at fake
//! scripts, since CI has no SSH server.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::args::{self, KnownHosts, sh_quote};
use super::errors::{Failure, FailureKind, classify};
use super::hostkeys::{self, Fingerprint, Resolved};
use super::probe::{self, HostReport};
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
pub fn run(
    program: &Path,
    arguments: &[String],
    stdin: Option<Vec<u8>>,
    timeout: Duration,
) -> std::io::Result<Output> {
    let mut command = Command::new(program);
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
    let mut child = spawn(&mut command)?;
    let writer = stdin.and_then(|bytes| {
        let mut pipe = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            // A remote side that stops reading is reported by its own exit.
            let _ = pipe.write_all(&bytes);
        }))
    });
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut text);
            }
            String::from_utf8_lossy(&text).into_owned()
        })
    };
    let stdout = reader(
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let stderr = reader(
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    Ok(Output {
        code: if timed_out {
            None
        } else {
            status.and_then(|status| status.code())
        },
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
        timed_out,
    })
}

/// Starts `command`. A program file another thread has just written can
/// briefly refuse to run ("text file busy") while a sibling process forked
/// in between still holds it open; that is retried a few times.
pub fn spawn(command: &mut Command) -> std::io::Result<std::process::Child> {
    const TEXT_FILE_BUSY: i32 = 26;
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(error)
                if cfg!(unix) && error.raw_os_error() == Some(TEXT_FILE_BUSY) && attempt < 10 =>
            {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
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

/// What `/healthz` on a loopback port said: the daemon's version, or `None`
/// when nothing answered as a daemon.
pub fn health(port: u16, timeout: Duration) -> Option<String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream
        .write_all(
            format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .ok()?;
    let mut response = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut response);
    let response = String::from_utf8_lossy(&response);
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

/// Where reind lives on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostBinary {
    /// rein's own `~/.rein/bin/reind`.
    Ours,
    /// A verified release uploaded beside it (`reind.staged`), moved into
    /// place only once nothing it replaces is busy.
    Staged,
    /// One the person installed, by absolute path.
    At(String),
}

impl HostBinary {
    /// The binary as a shell word in a remote script.
    pub fn shell_word(&self) -> String {
        match self {
            Self::Ours => format!("\"$HOME/{}/reind\"", probe::INSTALL_DIR),
            Self::Staged => format!("\"$HOME/{}/reind.staged\"", probe::INSTALL_DIR),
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

impl Outdated {
    /// Why it must not be restarted now, or `None` when it is idle: the
    /// same rule as `reind update` (a turn in flight, or no word on turns,
    /// blocks the restart).
    pub fn busy(&self) -> Option<String> {
        let version = self.version.as_deref().unwrap_or("(unknown version)");
        match self.active_turns {
            Some(0) => None,
            Some(turns) => Some(format!(
                "reind {version} is running {turns} turn(s) on that computer; rein left it as it \
                 is. Add the computer again when the turn has finished"
            )),
            None => Some(format!(
                "reind {version} on that computer does not say whether a turn is running, so \
                 rein left it as it is. Restart it there when it is idle, then add the computer \
                 again"
            )),
        }
    }
}

/// What a forward runs: the `ssh` command, whether its standard input must be
/// held open (a mux client holding a session through a live master), and
/// what ends the forward in that master when the command is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardCommand {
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
#[derive(Clone, Debug)]
pub struct Ssh {
    /// The programs it runs.
    pub programs: Programs,
    /// The file of host keys the person confirmed in rein.
    pub rein_known_hosts: PathBuf,
    /// A private folder for key scans and fetched binaries.
    pub scratch: PathBuf,
}

impl Ssh {
    fn ssh(
        &self,
        arguments: &[String],
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Output, Failure> {
        run(&self.programs.ssh, arguments, stdin, timeout).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Failure::new(FailureKind::SshMissing, error.to_string())
            } else {
                Failure::new(FailureKind::Other, error.to_string())
            }
        })
    }

    /// The person's config for `target`.
    pub fn resolve(&self, target: &SshTarget) -> Result<Resolved, Failure> {
        let output = self.ssh(&args::resolve_args(target), None, QUICK_TIMEOUT)?;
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
        let output = self.ssh(
            &args::exec_args(target, &self.known(&resolved), remote),
            stdin,
            timeout,
        )?;
        if output.timed_out {
            return Err(Failure::new(
                FailureKind::Unreachable,
                "the SSH call timed out",
            ));
        }
        if output.code == Some(255) {
            return Err(Failure::new(classify(&output.stderr), output.stderr));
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
            let output = self.ssh(
                &args::scan_args(target, &scanned, &empty),
                None,
                QUICK_TIMEOUT,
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

    /// Copies a verified binary to `~/.rein/bin/reind.staged` on the host
    /// ([`HostBinary::Staged`]). The host checks the hash before it keeps the
    /// copy; [`Ssh::start_and_mint`] moves it into place.
    pub fn upload(&self, target: &SshTarget, binary: Vec<u8>, sha256: &str) -> Result<(), Failure> {
        if sha256.len() != 64 || !sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(Failure::new(FailureKind::InstallFailed, "bad checksum"));
        }
        let dir = probe::INSTALL_DIR;
        let prepare =
            format!("umask 077\nmkdir -p \"$HOME/{dir}\" && rm -f \"$HOME/{dir}/reind.part\"\n");
        let prepared = self.script(target, &prepare, QUICK_TIMEOUT)?;
        if prepared.code != Some(0) {
            return Err(Failure::new(FailureKind::InstallFailed, prepared.stderr));
        }
        // A plain redirect every login shell (sh, bash, zsh, fish, tcsh)
        // reads the same way; the bytes are the standard input.
        let copied = self.exec(
            target,
            &format!("cat > ~/{dir}/reind.part"),
            Some(binary),
            UPLOAD_TIMEOUT,
        )?;
        if copied.code != Some(0) {
            return Err(Failure::new(FailureKind::InstallFailed, copied.stderr));
        }
        let finish = format!(
            "f=\"$HOME/{dir}/reind.part\"\n\
             if command -v sha256sum >/dev/null 2>&1; then s=$(sha256sum \"$f\" | cut -d ' ' -f 1)\n\
             elif command -v shasum >/dev/null 2>&1; then s=$(shasum -a 256 \"$f\" | cut -d ' ' -f 1)\n\
             else s=none; fi\n\
             if [ \"$s\" = {expected} ]; then chmod 700 \"$f\" && mv -f \"$f\" \"$HOME/{dir}/reind.staged\" && echo installed\n\
             else rm -f \"$f\"; echo \"mismatch $s\"; fi\n",
            expected = sh_quote(&sha256.to_ascii_lowercase()),
        );
        let finished = self.script(target, &finish, QUICK_TIMEOUT)?;
        if finished
            .stdout
            .lines()
            .any(|line| line.trim() == "installed")
        {
            Ok(())
        } else {
            Err(Failure::new(
                FailureKind::InstallFailed,
                format!("{}{}", finished.stdout, finished.stderr),
            ))
        }
    }

    /// Mints a pairing on the host, waiting up to `wait_secs` for a daemon
    /// to answer there.
    pub fn mint(
        &self,
        target: &SshTarget,
        binary: &HostBinary,
        wait_secs: u64,
    ) -> Result<Minted, Failure> {
        let script = format!(
            "exec {} pair --ssh --scope approve --scope terminal --scope files --scope admin --wait-secs {wait_secs}\n",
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

    /// Restarts reind on the host onto `binary`, which was just installed
    /// while an older one was answering: the service is pointed at it and
    /// restarted, or, where no service manager runs, the background one rein
    /// started earlier is replaced.
    pub fn restart(&self, target: &SshTarget, binary: &HostBinary) -> Result<(), Failure> {
        let script = format!(
            "bin={bin}\nmkdir -p \"$HOME/.rein\"\n\
             if \"$bin\" service install >\"$HOME/.rein/service-install.log\" 2>&1 && \"$bin\" service restart >>\"$HOME/.rein/service-install.log\" 2>&1; then echo service\n\
             else pkill -x -f \"$bin serve\" >/dev/null 2>&1; sleep 1; nohup \"$bin\" serve >>\"$HOME/.rein/reind.log\" 2>&1 </dev/null & echo background; fi\n",
            bin = binary.shell_word(),
        );
        let output = self.script(target, &script, QUICK_TIMEOUT)?;
        if output.code == Some(0) {
            Ok(())
        } else {
            Err(Failure::new(
                FailureKind::StartFailed,
                format!("{}{}", output.stdout, output.stderr),
            ))
        }
    }

    /// Moves the staged release into place as `~/.rein/bin/reind`.
    pub fn install_staged(&self, target: &SshTarget) -> Result<(), Failure> {
        let dir = probe::INSTALL_DIR;
        let script =
            format!("mv -f \"$HOME/{dir}/reind.staged\" \"$HOME/{dir}/reind\" && echo installed\n");
        let output = self.script(target, &script, QUICK_TIMEOUT)?;
        if output.code == Some(0) {
            Ok(())
        } else {
            Err(Failure::new(
                FailureKind::InstallFailed,
                format!("{}{}", output.stdout, output.stderr),
            ))
        }
    }

    /// Deletes a staged release that will not be used.
    pub fn discard_staged(&self, target: &SshTarget) {
        let script = format!("rm -f \"$HOME/{}/reind.staged\"\n", probe::INSTALL_DIR);
        let _ = self.script(target, &script, QUICK_TIMEOUT);
    }

    /// Makes sure `binary`'s reind answers on the host, starting it or
    /// restarting an older one, and mints a pairing there.
    ///
    /// An older daemon is restarted only while it is idle, as `reind update`
    /// does: one running a turn, or one that does not say, is left as it is
    /// ([`FailureKind::DaemonBusy`]). A staged release is asked first and
    /// moved into place only after that check, so a busy daemon keeps the
    /// binary it runs, and the next restart there does not change it.
    pub fn start_and_mint(
        &self,
        target: &SshTarget,
        binary: &HostBinary,
    ) -> Result<Offer, Failure> {
        let staged = *binary == HostBinary::Staged;
        let first = self
            .mint(target, binary, 0)
            .and_then(|minted| match &minted {
                Minted::Outdated(outdated) => match outdated.busy() {
                    Some(problem) => Err(Failure::new(FailureKind::DaemonBusy, problem)),
                    None => Ok(minted),
                },
                _ => Ok(minted),
            });
        let first = match first {
            Ok(minted) => minted,
            Err(failure) => {
                if staged {
                    self.discard_staged(target);
                }
                return Err(failure);
            }
        };
        let binary = if staged {
            self.install_staged(target)?;
            HostBinary::Ours
        } else {
            binary.clone()
        };
        let after_restart = |running: Outdated| {
            Failure::new(
                FailureKind::StartFailed,
                format!(
                    "an older reind ({}) still answers on that computer; stop it, then try again",
                    running.version.as_deref().unwrap_or("unknown version")
                ),
            )
        };
        match first {
            Minted::Offer(offer) => Ok(offer),
            Minted::NotRunning => {
                self.start(target, &binary)?;
                match self.mint(target, &binary, START_WAIT_SECS)? {
                    Minted::Offer(offer) => Ok(offer),
                    Minted::NotRunning => Err(Failure::new(
                        FailureKind::StartFailed,
                        "reind did not answer after it was started",
                    )),
                    Minted::Outdated(running) => Err(after_restart(running)),
                }
            }
            Minted::Outdated(_) => {
                self.restart(target, &binary)?;
                match self.mint(target, &binary, START_WAIT_SECS)? {
                    Minted::Offer(offer) => Ok(offer),
                    Minted::NotRunning => Err(Failure::new(
                        FailureKind::StartFailed,
                        "reind did not answer after it was restarted",
                    )),
                    Minted::Outdated(running) => Err(after_restart(running)),
                }
            }
        }
    }

    /// Starts reind on the host as the person's service, or in the
    /// background where no service manager runs (a container).
    pub fn start(&self, target: &SshTarget, binary: &HostBinary) -> Result<(), Failure> {
        let script = format!(
            "bin={bin}\nmkdir -p \"$HOME/.rein\"\n\
             if \"$bin\" service install >\"$HOME/.rein/service-install.log\" 2>&1; then echo service\n\
             else nohup \"$bin\" serve >>\"$HOME/.rein/reind.log\" 2>&1 </dev/null & echo background; fi\n",
            bin = binary.shell_word(),
        );
        let output = self.script(target, &script, QUICK_TIMEOUT)?;
        if output.code == Some(0) {
            Ok(())
        } else {
            Err(Failure::new(
                FailureKind::StartFailed,
                format!("{}{}", output.stdout, output.stderr),
            ))
        }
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
        if let Some(control_path) = resolved.control_path.as_deref() {
            let live = self
                .ssh(&args::check_args(target, control_path), None, QUICK_TIMEOUT)
                .is_ok_and(|output| output.code == Some(0));
            if live {
                return Ok(ForwardCommand {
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
            ),
            hold_stdin: false,
            cancel: None,
        })
    }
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
            ssh.mint(&target, &HostBinary::Ours, 0).unwrap(),
            Minted::NotRunning
        );
        let Minted::Offer(offer) = ssh.mint(&target, &HostBinary::Ours, 30).unwrap() else {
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
            ssh.mint(&target, &HostBinary::Ours, 0).unwrap_err().kind,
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
            ssh.mint(&target, &HostBinary::Ours, 0).unwrap_err().kind,
            FailureKind::ReindTooOld
        );
    }

    #[test]
    fn an_older_daemon_still_answering_is_restarted_before_the_pairing() {
        // Install replaced the binary while 2.6.0 answered: `pair --ssh`
        // refuses (exit 4), rein restarts it, and only then mints.
        let dir = tempfile::tempdir().unwrap();
        let restarted = dir.path().join("restarted");
        let ssh = fake_ssh(
            dir.path(),
            &format!(
                "script=$(cat)\n\
                 case \"$script\" in *'service restart'*) touch {flag}; echo service; exit 0;; esac\n\
                 if [ -e {flag} ]; then echo '{{\"uri\":\"rein://pair?new\",\"host\":\"127.0.0.1\",\"port\":47800,\"expires_at\":1,\"daemon_key\":\"ab\",\"version\":\"2.7.0\"}}'; exit 0; fi\n\
                 echo '{{\"error\":\"daemon_outdated\",\"daemon_version\":\"2.6.0\",\"active_turns\":0}}'; exit 4",
                flag = restarted.display(),
            ),
        );
        let target = SshTarget::parse("box").unwrap();
        assert_eq!(
            ssh.mint(&target, &HostBinary::Ours, 0).unwrap(),
            Minted::Outdated(Outdated {
                version: Some("2.6.0".into()),
                active_turns: Some(0),
            })
        );
        let offer = ssh.start_and_mint(&target, &HostBinary::Ours).unwrap();
        assert_eq!(offer.uri, "rein://pair?new");
        assert!(restarted.exists(), "restarted before minting");
    }

    #[test]
    fn a_daemon_that_stays_old_after_the_restart_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = fake_ssh(
            dir.path(),
            "script=$(cat)\n\
             case \"$script\" in *'service restart'*) echo service; exit 0;; esac\n\
             echo '{\"error\":\"daemon_outdated\",\"daemon_version\":\"2.6.0\",\"active_turns\":0}'; exit 4",
        );
        let target = SshTarget::parse("box").unwrap();
        let failure = ssh.start_and_mint(&target, &HostBinary::Ours).unwrap_err();
        assert_eq!(failure.kind, FailureKind::StartFailed);
        assert!(failure.detail.contains("2.6.0"), "{}", failure.detail);
    }

    /// A host whose older daemon answers `pair --ssh` with `outdated`, and
    /// that records each step rein takes there as a file in `dir`.
    fn host_with_outdated_daemon(dir: &Path, outdated: &str) -> Ssh {
        fake_ssh(
            dir,
            &format!(
                "script=$(cat)\n\
                 case \"$script\" in\n\
                 *'service restart'*) touch {dir}/restarted; echo service; exit 0;;\n\
                 *'service install'*) touch {dir}/started; echo service; exit 0;;\n\
                 *'reind.staged\" \"'*) touch {dir}/installed; echo installed; exit 0;;\n\
                 *'rm -f'*'reind.staged'*) touch {dir}/discarded; exit 0;;\n\
                 esac\n\
                 echo '{outdated}'; exit 4",
                dir = dir.display(),
            ),
        )
    }

    #[test]
    fn a_busy_or_silent_older_daemon_is_neither_replaced_nor_restarted() {
        for outdated in [
            // Running a turn.
            r#"{"error":"daemon_outdated","daemon_version":"2.6.0","active_turns":2}"#,
            // Its health check does not say whether it is.
            r#"{"error":"daemon_outdated","daemon_version":"2.6.0"}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ssh = host_with_outdated_daemon(dir.path(), outdated);
            let target = SshTarget::parse("box").unwrap();
            for binary in [HostBinary::Staged, HostBinary::Ours] {
                let failure = ssh.start_and_mint(&target, &binary).unwrap_err();
                assert_eq!(failure.kind, FailureKind::DaemonBusy, "{outdated}");
                assert!(failure.detail.contains("2.6.0"), "{}", failure.detail);
            }
            assert!(!dir.path().join("restarted").exists(), "not restarted");
            assert!(!dir.path().join("installed").exists(), "not replaced");
            assert!(
                dir.path().join("discarded").exists(),
                "the staged copy goes"
            );
        }
    }

    #[test]
    fn a_staged_release_goes_into_place_only_once_the_daemon_is_idle() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = host_with_outdated_daemon(
            dir.path(),
            r#"{"error":"daemon_outdated","daemon_version":"2.6.0","active_turns":0}"#,
        );
        let target = SshTarget::parse("box").unwrap();
        // The fake answers `outdated` even after the restart: what matters
        // here is that the idle daemon was replaced and restarted.
        let failure = ssh
            .start_and_mint(&target, &HostBinary::Staged)
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::StartFailed);
        assert!(dir.path().join("installed").exists());
        assert!(dir.path().join("restarted").exists());
        assert!(!dir.path().join("discarded").exists());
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
    fn a_daemon_is_found_by_its_health_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request);
            let body = r#"{"status":"ok","version":"2.7.0"}"#;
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
    fn a_slow_process_is_stopped_at_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let slow = fake(dir.path(), "slow", "sleep 5");
        let output = run(&slow, &[], None, Duration::from_millis(200)).unwrap();
        assert!(output.timed_out);
        assert_eq!(output.code, None);
    }
}
