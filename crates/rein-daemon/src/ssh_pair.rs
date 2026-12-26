//! The two `reind` commands the desktop app runs when it adds a computer
//! over SSH (ADR-142).
//!
//! - `reind pair --ssh` runs **on the computer being added**, over SSH. It
//!   opens a short direct pairing whose only address is this daemon's own
//!   loopback listener, which the desktop reaches through an SSH local port
//!   forward, and prints one JSON line the app reads. Network access does not
//!   need to be on: the `/secure` route is always served on loopback, and the
//!   one-time secret travels inside the SSH session the person authenticated.
//! - `reind fetch-release` runs **on the desktop**, with the app's own bundled
//!   reind. It downloads a release for another computer's target and verifies
//!   it exactly as `reind update` does (minisign over `SHA256SUMS`, then the
//!   archive's hash), so the app never copies a binary that is not signed.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rein_protocol::PairScope;
use serde::Serialize;

use crate::config::Config;
use crate::remote::pairing::{DirectPairingFile, direct_payload, write_direct_pairing};
use crate::service::RegisteredTarget;
use crate::update::{self, DaemonState, ReleaseClient, UpdateTarget};

/// How long an SSH pairing stays open. The app uses it within seconds; the
/// margin covers a slow first handshake over a long SSH path.
pub const SSH_PAIRING_TTL_SECS: i64 = 120;

/// How long `pair --ssh` waits after writing the pairing, so the running
/// daemon's watcher (which looks every 2 s) has armed it before the app
/// dials.
const ARM_WAIT: Duration = Duration::from_millis(2_500);

/// How often `pair --ssh --wait-secs` asks the daemon whether it is up.
const WAIT_POLL: Duration = Duration::from_millis(500);

/// Exit code `pair --ssh` uses when no daemon answers on this computer, so
/// the app knows to start one and ask again.
pub const NOT_RUNNING_EXIT: i32 = 3;

/// Exit code `pair --ssh` uses when the daemon that answers is older than the
/// reind asked to pair (the app just installed a newer one): nothing is
/// minted, and the app restarts the daemon first.
pub const DAEMON_OUTDATED_EXIT: i32 = 4;

/// Exit code `pair --ssh --upgrade` uses when the daemon that would have to
/// restart is running a turn, or cannot say whether it is: nothing is
/// restarted, and nothing is minted.
pub const DAEMON_BUSY_EXIT: i32 = 5;

/// The release targets the desktop may ask for: the Linux and macOS daemons
/// a release publishes. Windows hosts are not added over SSH.
pub const HOST_TARGETS: [&str; 5] = [
    "x86_64-unknown-linux-musl",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
];

/// What `pair --ssh` prints, as one JSON line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SshPairingOffer {
    /// The `rein://pair?…` link, with the one-time secret.
    pub uri: String,
    /// The loopback address the forward must reach on this computer.
    pub host: String,
    /// The daemon's port on that address.
    pub port: u16,
    /// When the pairing closes, Unix seconds.
    pub expires_at: i64,
    /// The daemon's Noise key, hex.
    pub daemon_key: String,
    /// The version of reind that printed this.
    pub version: String,
    /// The name the computer goes by.
    pub label: Option<String>,
    /// What the paired app may do.
    pub scopes: Vec<PairScope>,
}

/// The loopback address of the daemon's own listener, as the far end of an
/// SSH forward reaches it. A concrete loopback bind (`127.0.0.2`, `::1`) is
/// kept as it is; an unspecified bind listens on loopback too. A daemon bound
/// to another interface only is refused: an SSH pairing pairs over loopback
/// alone, so the secret never reaches a network listener.
pub fn loopback_endpoint(bind: SocketAddr) -> Result<(String, u16)> {
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip if ip.to_canonical().is_loopback() => ip.to_canonical(),
        ip => bail!(
            "this daemon listens on {ip} only, which is not a loopback address; an SSH pairing \
             needs the daemon on loopback (start it with --bind 127.0.0.1:<port>)"
        ),
    };
    Ok((ip.to_string(), bind.port()))
}

/// The `host:port` a pairing payload carries for `host`.
fn endpoint_text(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// The scopes an SSH pairing grants: exactly the requested ones plus `view`,
/// or `view` and `approve` when none were named, like `pair --direct`. The
/// desktop asks for every scope explicitly: whoever can sign in over SSH
/// already has the whole account on that computer.
pub fn ssh_scopes(requested: &[PairScope]) -> Vec<PairScope> {
    crate::direct_scopes(requested)
}

/// Writes the pairing file for `pair --ssh` and returns what to print.
///
/// The running daemon arms the secret from this file, the same path a
/// `pair --direct` QR takes; nothing here needs network access.
pub fn mint(
    config: &Config,
    bind: SocketAddr,
    label: Option<String>,
    scopes: &[PairScope],
) -> Result<SshPairingOffer> {
    config.ensure_data_dir()?;
    let identity = rein_transport::keys::load_or_create(&rein_transport::keys::FileKeyStore::new(
        config.transport_identity_path(),
    ))
    .map_err(|error| anyhow::anyhow!("load the transport identity: {error}"))?;
    let (host, port) = loopback_endpoint(bind)?;
    if port == 0 {
        bail!("this daemon listens on a port chosen at start, which an SSH forward cannot reach");
    }
    let endpoints = vec![endpoint_text(&host, port)];
    let label = label.or_else(|| Some(crate::hosts::hostname()));
    let scopes = ssh_scopes(scopes);
    let psk: [u8; rein_transport::keys::KEY_LEN] = rand::random();
    let expires_at = chrono::Utc::now().timestamp() + SSH_PAIRING_TTL_SECS;
    write_direct_pairing(
        &config.data_dir,
        &DirectPairingFile {
            psk: hex::encode(psk),
            expires_at,
            endpoints: endpoints.clone(),
            label: label.clone(),
            scopes: scopes.clone(),
            loopback_only: true,
        },
    )?;
    let noise = identity.public().noise_public;
    let payload = direct_payload(&endpoints, noise, psk, label.clone())?;
    Ok(SshPairingOffer {
        uri: payload.encode(),
        host,
        port,
        expires_at,
        daemon_key: hex::encode(noise),
        version: crate::version().to_owned(),
        label,
        scopes,
    })
}

/// What the daemon this configuration names said in its health check.
struct Running {
    /// Its version; `None` when it names none.
    version: Option<String>,
    /// Turns in flight; `None` when it does not say.
    active_turns: Option<usize>,
}

/// The daemon at `addr`, once it answers its health check, asking for up to
/// `wait`; `None` when nothing answered.
async fn wait_until_running(addr: SocketAddr, wait: Duration) -> Option<Running> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let DaemonState::Running {
            version,
            active_turns,
        } = update::daemon_state(addr, false).await
        {
            return Some(Running {
                version,
                active_turns,
            });
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

/// Whether a running daemon of `running` is older than `this` reind, so the
/// pairing must wait for a restart onto the newer binary. A daemon that names
/// no version, or one that cannot be read, predates every SSH pairing.
pub fn daemon_outdated(running: Option<&str>, this: &str) -> bool {
    let parse = |text: &str| semver::Version::parse(text.trim().trim_start_matches('v')).ok();
    match (running.and_then(parse), parse(this)) {
        (Some(running), Some(this)) => running < this,
        (None, Some(_)) => true,
        (_, None) => false,
    }
}

/// What `pair --ssh` prints for a daemon older than this reind: its version
/// and its turns in flight (`null` when its health check does not say), so
/// the desktop restarts it onto this binary only while it is idle, as `reind
/// update` does (ADR-142).
pub fn outdated_answer(version: Option<&str>, active_turns: Option<usize>) -> serde_json::Value {
    serde_json::json!({
        "error": "daemon_outdated",
        "daemon_version": version,
        "active_turns": active_turns,
    })
}

/// The daemon `pair --ssh` pairs with: the registered service's own endpoint
/// and data directory, read from its unit, plist or task the way `reind
/// update` reads them (a service on a custom `--bind` or data directory
/// included), else this command's bind and data directory. The offer is
/// written where that daemon watches, under that daemon's own key.
pub(crate) fn daemon_for(target: &UpdateTarget, config: &Config) -> (SocketAddr, Config) {
    match &target.registered {
        RegisteredTarget::Runs {
            health, data_dir, ..
        } => {
            let mut config = config.clone();
            if let Some(data_dir) = data_dir {
                config.data_dir = data_dir.clone();
            }
            (*health, config)
        }
        RegisteredTarget::NotInstalled | RegisteredTarget::Unverified { .. } => {
            (target.standalone_health, config.clone())
        }
    }
}

/// How one `pair --ssh` ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Paired {
    /// The pairing was minted.
    Offer(SshPairingOffer),
    /// No daemon answered in time.
    NotRunning,
    /// The daemon that answers is older than this reind.
    Outdated {
        version: Option<String>,
        active_turns: Option<usize>,
    },
    /// `--upgrade` left a busy (or unknown) daemon as it was.
    Busy { problem: String, replaced: bool },
}

/// `pair --ssh`, with the service read by `resolve` and, for `--upgrade`, the
/// daemon brought onto this reind through `upgrade_with` first. A daemon
/// started or restarted is then read again, so the pairing waits for, and is
/// written for, the endpoint and data directory the service runs with now.
pub(crate) async fn pair_flow<H: UpgradeHost>(
    config: &Config,
    label: Option<String>,
    scopes: &[PairScope],
    wait: Duration,
    upgrade_with: Option<&mut H>,
    resolve: impl Fn() -> UpdateTarget,
    arm_wait: Duration,
) -> Result<Paired> {
    let mut target = resolve();
    if let Some(host) = upgrade_with {
        match upgrade(host, &target, crate::version()).await? {
            Upgraded::Busy { problem, replaced } => {
                return Ok(Paired::Busy { problem, replaced });
            }
            Upgraded::Current => host.discard_staged(),
            Upgraded::Started | Upgraded::Restarted => target = resolve(),
        }
    }
    let (addr, config) = daemon_for(&target, config);
    let Some(running) = wait_until_running(addr, wait).await else {
        return Ok(Paired::NotRunning);
    };
    if daemon_outdated(running.version.as_deref(), crate::version()) {
        return Ok(Paired::Outdated {
            version: running.version,
            active_turns: running.active_turns,
        });
    }
    let offer = mint(&config, addr, label, scopes)?;
    tokio::time::sleep(arm_wait).await;
    Ok(Paired::Offer(offer))
}

/// `reind pair --ssh`: prints the offer; or `{"error":"not_running"}` and
/// exits with [`NOT_RUNNING_EXIT`] when no daemon answers within `wait`; or
/// [`outdated_answer`] and [`DAEMON_OUTDATED_EXIT`] when the daemon that
/// answers is older than this reind, without minting anything.
///
/// With `upgrade`, an older daemon (or none) is first brought onto this reind
/// by [`upgrade`], on this computer and in this one process: the idle check,
/// the binary's move to `install_to` and the restart happen together, each
/// checked again right before it (ADR-142). A daemon that is busy, or that
/// cannot say, prints `{"error":"daemon_busy",…}` and exits with
/// [`DAEMON_BUSY_EXIT`].
pub async fn pair_command(
    config: &Config,
    label: Option<String>,
    scopes: &[PairScope],
    wait: Duration,
    upgrade_to: Option<UpgradeRequest>,
) -> Result<()> {
    let resolve = || UpdateTarget::resolve(config);
    let mut host = match upgrade_to {
        Some(request) => Some(SystemHost::new(request, &resolve())?),
        None => None,
    };
    match pair_flow(
        config,
        label,
        scopes,
        wait,
        host.as_mut(),
        resolve,
        ARM_WAIT,
    )
    .await?
    {
        Paired::Offer(offer) => {
            println!("{}", serde_json::to_string(&offer)?);
            Ok(())
        }
        Paired::NotRunning => {
            println!("{}", serde_json::json!({ "error": "not_running" }));
            std::process::exit(NOT_RUNNING_EXIT);
        }
        Paired::Outdated {
            version,
            active_turns,
        } => {
            println!("{}", outdated_answer(version.as_deref(), active_turns));
            std::process::exit(DAEMON_OUTDATED_EXIT);
        }
        Paired::Busy { problem, replaced } => {
            println!("{}", busy_answer(&problem, replaced));
            std::process::exit(DAEMON_BUSY_EXIT);
        }
    }
}

/// What `pair --ssh --upgrade` prints when the daemon must not restart.
pub fn busy_answer(problem: &str, replaced: bool) -> serde_json::Value {
    serde_json::json!({
        "error": "daemon_busy",
        "detail": problem,
        "replaced": replaced,
    })
}

// ---------------------------------------------------------------------------
// Bringing the daemon onto this reind, on the host (ADR-142)
// ---------------------------------------------------------------------------

/// `pair --ssh --upgrade`'s request: this reind is the one to run, and, when
/// it is a staged copy, where it goes before the daemon starts again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeRequest {
    /// Where this (staged) binary is moved before the daemon starts on it;
    /// `None` when it already is the binary to run.
    pub install_to: Option<std::path::PathBuf>,
}

/// What [`upgrade`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Upgraded {
    /// A daemon at least as new as this reind answers: nothing to do.
    Current,
    /// None ran; one was started on this reind.
    Started,
    /// An idle older one was restarted onto this reind.
    Restarted,
    /// It is running a turn, or could not say: it was not restarted.
    Busy {
        /// Why, in words for the person.
        problem: String,
        /// Whether the binary had already moved (a turn started between
        /// that move and the restart), so the next restart there runs it.
        replaced: bool,
    },
}

/// How the daemon starts again on the new binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relaunch {
    /// Through the registered service as it is registered: the binary its
    /// unit, plist or task runs was replaced in place, and only `service
    /// restart` runs, so its arguments and environment (a custom bind or data
    /// directory included) stay exactly as they were.
    Service,
    /// No service is registered: `service install` sets one up, or, where no
    /// service manager runs, the background daemon is started on this binary.
    Install,
}

/// The steps [`upgrade`] takes on the host; a test fakes them.
pub(crate) trait UpgradeHost {
    /// Whether the service manager reports the registered service active.
    fn service_active(&self) -> bool;
    /// The daemon at `addr`, as `reind update` reads it.
    async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState;
    /// Moves the staged binary into place, and onto the registered service's
    /// own path when that is another file; nothing when both already are it.
    fn install(&mut self) -> Result<()>;
    /// Starts the daemon on the installed binary.
    fn start(&mut self, how: Relaunch) -> Result<()>;
    /// Restarts the running daemon onto the installed binary.
    fn restart(&mut self, how: Relaunch) -> Result<()>;
    /// Drops a staged copy that will not be used: a current daemon answers.
    fn discard_staged(&mut self);
}

/// What one look at the daemon allows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Current,
    Start,
    Restart,
    Busy(String),
}

fn step_for(state: &DaemonState, this: &str) -> Step {
    match state {
        DaemonState::Stopped => Step::Start,
        DaemonState::Running { version, .. } if !daemon_outdated(version.as_deref(), this) => {
            Step::Current
        }
        // Idle, or why not: a turn, a health answer that does not say, or a
        // service that is there and does not answer. Unknown is busy.
        state => match update::state_refusal(state) {
            None => Step::Restart,
            Some(problem) => Step::Busy(problem),
        },
    }
}

/// Brings the daemon this computer's registered service (or, with none, this
/// command's bind) runs onto this reind, without interrupting a turn.
///
/// The service is resolved the way `reind update` resolves it, so a daemon on
/// a custom `--bind` is the one probed; one whose service cannot be verified
/// is refused. The daemon is probed before the binary moves and again right
/// before the start or restart, in this process: a turn that began between
/// the two leaves the daemon running. Nothing is restarted on an earlier
/// answer from another process.
pub(crate) async fn upgrade(
    host: &mut impl UpgradeHost,
    target: &UpdateTarget,
    this: &str,
) -> Result<Upgraded> {
    let (addr, registered) = match &target.registered {
        RegisteredTarget::Unverified { reason } => {
            return Ok(Upgraded::Busy {
                problem: update::unverified_refusal(reason),
                replaced: false,
            });
        }
        RegisteredTarget::NotInstalled => (target.standalone_health, false),
        RegisteredTarget::Runs { health, .. } => (*health, true),
    };
    // Before the binary moves.
    let active = registered && host.service_active();
    match step_for(&host.probe(addr, active).await, this) {
        Step::Current => return Ok(Upgraded::Current),
        Step::Busy(problem) => {
            return Ok(Upgraded::Busy {
                problem,
                replaced: false,
            });
        }
        Step::Start | Step::Restart => {}
    }
    host.install()?;
    let how = if registered {
        Relaunch::Service
    } else {
        Relaunch::Install
    };
    // Right before the start or restart.
    let active = registered && host.service_active();
    match step_for(&host.probe(addr, active).await, this) {
        Step::Current => Ok(Upgraded::Current),
        Step::Busy(problem) => Ok(Upgraded::Busy {
            problem,
            replaced: true,
        }),
        Step::Start => {
            host.start(how)?;
            Ok(Upgraded::Started)
        }
        Step::Restart => {
            host.restart(how)?;
            Ok(Upgraded::Restarted)
        }
    }
}

/// The real host: the service manager, `/healthz`, and this binary.
struct SystemHost {
    /// This binary, as it was started (the staged copy, when one is moved).
    this: std::path::PathBuf,
    /// Where it goes, when it is a staged copy.
    install_to: Option<std::path::PathBuf>,
    /// The binary this reind becomes once moved: `install_to`, else itself.
    binary: std::path::PathBuf,
    /// The binary the registered service runs, when one is registered. The
    /// daemon starts again on that path, so the new binary is put there too.
    service_binary: Option<std::path::PathBuf>,
    /// The home the start scripts run in; `None` is this login's own. A test
    /// points it at a folder of its own.
    home: Option<std::path::PathBuf>,
    /// The policy a replaced binary is held to; a test sets its own.
    policy: std::sync::Arc<rein_managed_policy::ManagedPolicy>,
}

impl SystemHost {
    fn new(request: UpgradeRequest, target: &UpdateTarget) -> Result<Self> {
        let this = std::env::current_exe().context("find this reind")?;
        Ok(Self::for_binary(this, request, target))
    }

    /// The host for `this` reind, started for `request`, and the service
    /// `target` names.
    fn for_binary(
        this: std::path::PathBuf,
        request: UpgradeRequest,
        target: &UpdateTarget,
    ) -> Self {
        let binary = request.install_to.clone().unwrap_or_else(|| this.clone());
        let service_binary = match &target.registered {
            RegisteredTarget::Runs { binary, .. } => Some(binary.clone()),
            RegisteredTarget::NotInstalled | RegisteredTarget::Unverified { .. } => None,
        };
        Self {
            this,
            install_to: request.install_to,
            binary,
            service_binary,
            home: None,
            policy: crate::managed_policy::current(),
        }
    }

    /// The binary the daemon runs once it starts again.
    fn run_binary(&self) -> &Path {
        self.service_binary.as_deref().unwrap_or(&self.binary)
    }

    /// Runs `script` with `sh`, `binary` as `$1`, and the logs in `~/.rein`:
    /// a background daemon writes its own size-capped `reind.log`
    /// (`REIN_LOG_FILE`), and only what bypasses it goes to `reind.err.log`.
    fn sh(&self, script: &str, binary: &Path) -> Result<()> {
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(binary)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(home) = &self.home {
            command.env("HOME", home);
        }
        let status = command.status().context("run sh")?;
        if status.success() {
            Ok(())
        } else {
            bail!("the daemon could not be started ({status})")
        }
    }
}

/// The file in `~/.rein` that says rein runs the daemon in the background
/// because `service install` failed there (a container with `systemctl` but
/// no user manager). The unit that install wrote stays on disk without ever
/// loading, so later adds read a registered service: this file is what lets
/// them fall back to the background daemon again, across restarts. The
/// scripts below spell it out.
#[cfg(all(test, unix))]
const STANDALONE_MARKER: &str = "standalone-daemon";

/// Starts reind as the person's service, or in the background where no
/// service manager runs (a container), and then says so in the marker.
const START_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service install >\"$HOME/.rein/service-install.log\" 2>&1; then \
    rm -f \"$HOME/.rein/standalone-daemon\"; exit 0; fi\n\
    : >\"$HOME/.rein/standalone-daemon\"\n\
    REIN_LOG_FILE=\"$HOME/.rein/reind.log\" nohup \"$1\" serve >>\"$HOME/.rein/reind.err.log\" 2>&1 </dev/null &\n";

/// Points the service at this binary and restarts it, or replaces the
/// background daemon rein started where no service manager runs.
const RESTART_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service install >\"$HOME/.rein/service-install.log\" 2>&1 && \
    \"$1\" service restart >>\"$HOME/.rein/service-install.log\" 2>&1; then \
    rm -f \"$HOME/.rein/standalone-daemon\"; exit 0; fi\n\
    : >\"$HOME/.rein/standalone-daemon\"\n\
    pkill -x -f \"$1 serve\" >/dev/null 2>&1; sleep 1\n\
    REIN_LOG_FILE=\"$HOME/.rein/reind.log\" nohup \"$1\" serve >>\"$HOME/.rein/reind.err.log\" 2>&1 </dev/null &\n";

/// Starts (or restarts) the registered service as it is registered, never
/// rewriting its unit, plist or task: `$1` is the binary it runs, already
/// replaced. Where rein runs the daemon in the background instead (the
/// marker), a service manager that still fails replaces that daemon.
const SERVICE_RESTART_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service restart >>\"$HOME/.rein/service-install.log\" 2>&1; then exit 0; fi\n\
    [ -f \"$HOME/.rein/standalone-daemon\" ] || exit 1\n\
    pkill -x -f \"$1 serve\" >/dev/null 2>&1; sleep 1\n\
    REIN_LOG_FILE=\"$HOME/.rein/reind.log\" nohup \"$1\" serve >>\"$HOME/.rein/reind.err.log\" 2>&1 </dev/null &\n";

/// Starts the registered service that is stopped, as it is registered. A
/// service manager that cannot start it as it is (a launch agent that is not
/// loaded) gets `service install` instead, as before; the pairing then reads
/// the service again for where its daemon answers. Where rein runs the daemon
/// in the background instead (the marker) and both still fail, the daemon is
/// started in the background again.
const SERVICE_START_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service restart >>\"$HOME/.rein/service-install.log\" 2>&1; then exit 0; fi\n\
    if \"$1\" service install >>\"$HOME/.rein/service-install.log\" 2>&1; then \
    rm -f \"$HOME/.rein/standalone-daemon\"; exit 0; fi\n\
    [ -f \"$HOME/.rein/standalone-daemon\" ] || exit 1\n\
    REIN_LOG_FILE=\"$HOME/.rein/reind.log\" nohup \"$1\" serve >>\"$HOME/.rein/reind.err.log\" 2>&1 </dev/null &\n";

/// Whether the first bytes of a file are a native executable's (ELF, Mach-O
/// or a universal Mach-O): a script that runs reind is not reind.
fn native_executable(head: &[u8]) -> bool {
    const MAGICS: [[u8; 4]; 6] = [
        *b"\x7fELF",
        [0xfe, 0xed, 0xfa, 0xce],
        [0xfe, 0xed, 0xfa, 0xcf],
        [0xce, 0xfa, 0xed, 0xfe],
        [0xcf, 0xfa, 0xed, 0xfe],
        [0xca, 0xfe, 0xba, 0xbe],
    ];
    head.get(..4)
        .is_some_and(|magic| MAGICS.iter().any(|known| known == magic))
}

/// Whether `--version` answered as reind does (`reind 2.6.0`).
fn version_line_is_reind(stdout: &str) -> bool {
    stdout
        .lines()
        .next()
        .and_then(|line| line.trim().strip_prefix("reind "))
        .is_some_and(|version| !version.is_empty() && version.chars().all(|c| !c.is_whitespace()))
}

/// Whether `path` is a reind binary: a native executable that answers
/// `--version` as reind, within a few seconds. A launcher (a version manager,
/// a wrapper script, a shell) is not, whatever it is named.
fn is_reind_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head));
    if read.is_err() || !native_executable(&head) {
        return false;
    }
    let Ok(mut child) = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return false,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .is_some_and(|mut out| out.read_to_string(&mut stdout).is_ok())
        && version_line_is_reind(&stdout)
}

/// The refusal for a service that starts reind through another program.
fn launcher_refusal(launcher: &Path) -> String {
    format!(
        "rein can't update a service started through {}; update reind yourself",
        launcher.display()
    )
}

/// Puts `from` at `to` in one rename, through a copy beside `to`, keeping
/// `from`'s permissions.
fn replace_binary(from: &Path, to: &Path) -> Result<()> {
    let name = to
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "reind".to_owned());
    let temporary = to.with_file_name(format!(".{name}.rein-upgrade"));
    std::fs::copy(from, &temporary).with_context(|| {
        format!(
            "copy {} beside {}, the binary the rein service runs",
            from.display(),
            to.display()
        )
    })?;
    if let Err(error) = std::fs::rename(&temporary, to) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("replace {}", to.display()));
    }
    Ok(())
}

impl UpgradeHost for SystemHost {
    fn service_active(&self) -> bool {
        crate::service::is_active()
    }

    async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState {
        update::daemon_state(addr, service_active).await
    }

    fn install(&mut self) -> Result<()> {
        let replaces_service = self
            .service_binary
            .as_deref()
            .is_some_and(|service| !crate::service::same_binary(service, &self.binary));
        if self.install_to.is_some() || replaces_service {
            // This reind takes another one's place, at `install_to` or at the
            // service's own path: an update like any other, and this one was
            // not read from the policy's feed.
            crate::managed_policy::updates::check_copied(&self.policy, crate::version())?;
        }
        // The service's binary is replaced only when it is reind itself;
        // anything else (a version manager, a wrapper) is refused before a
        // single file moves.
        if let Some(service) = &self.service_binary
            && replaces_service
            && !is_reind_binary(service)
        {
            bail!("{}", launcher_refusal(service));
        }
        if let Some(to) = &self.install_to {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
            }
            std::fs::rename(&self.this, to)
                .with_context(|| format!("move {} to {}", self.this.display(), to.display()))?;
        }
        // The registered service keeps its own binary path, and with it its
        // unit, arguments and environment: the new reind is put there too.
        if let Some(service) = &self.service_binary
            && !crate::service::same_binary(service, &self.binary)
        {
            replace_binary(&self.binary, service)?;
        }
        Ok(())
    }

    fn start(&mut self, how: Relaunch) -> Result<()> {
        match how {
            Relaunch::Service => self.sh(SERVICE_START_SCRIPT, self.run_binary()),
            Relaunch::Install => self.sh(START_SCRIPT, self.run_binary()),
        }
    }

    fn restart(&mut self, how: Relaunch) -> Result<()> {
        match how {
            Relaunch::Service => self.sh(SERVICE_RESTART_SCRIPT, self.run_binary()),
            Relaunch::Install => self.sh(RESTART_SCRIPT, self.run_binary()),
        }
    }

    fn discard_staged(&mut self) {
        if self.install_to.is_some() {
            let _ = std::fs::remove_file(&self.this);
        }
    }
}

/// What `fetch-release` verified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FetchedRelease {
    /// The release version, without a leading `v`.
    pub version: String,
    /// The target the binary was built for.
    pub target: String,
    /// The SHA-256 of the extracted binary, hex.
    pub sha256: String,
    /// The binary itself; never printed.
    #[serde(skip)]
    pub binary: Vec<u8>,
}

/// Refuses a target no release publishes for a computer added over SSH.
pub fn check_target(target: &str) -> Result<()> {
    if HOST_TARGETS.contains(&target) {
        Ok(())
    } else {
        bail!("rein has no release for {target:?}; it runs on Linux (x86_64, aarch64) and macOS")
    }
}

/// Downloads the release for `target` and verifies it as `reind update` does.
///
/// `public_key` is the key compiled into this build: a build without one
/// (a development build) refuses, because nothing it fetched could be
/// verified.
pub async fn fetch_verified(
    client: &ReleaseClient,
    public_key: Option<&str>,
    target: &str,
    version: Option<&str>,
) -> Result<FetchedRelease> {
    check_target(target)?;
    let Some(public_key) = public_key else {
        bail!(
            "this build of rein has no release signing key, so it cannot verify reind for \
             another computer; use a release build of the app"
        );
    };
    let release = match version {
        Some(version) => client.release(version).await?,
        None => client.latest().await?,
    };
    let assets = update::install_assets(&release, target)?;
    let archive = client.download(assets.archive).await?;
    let sums = client.download(assets.sums).await?;
    let signature = client.download(assets.sums_signature).await?;
    let sums = String::from_utf8(sums).context("SHA256SUMS is not text")?;
    let signature = String::from_utf8(signature).context("SHA256SUMS.sig is not text")?;
    update::verify_download(
        &assets.archive_name,
        &archive,
        &sums,
        &signature,
        public_key,
    )?;
    let binary = update::extract_binary(&archive, target)?;
    Ok(FetchedRelease {
        version: release.version.clone(),
        target: target.to_owned(),
        sha256: update::sha256_hex(&binary),
        binary,
    })
}

/// Writes a verified binary where the app asked, readable only by this user.
fn write_binary(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("make {} executable", path.display()))?;
    }
    Ok(())
}

/// `reind fetch-release`: verifies a release for `target` and prints
/// `{"version","target","sha256"}`; with `out`, writes the binary there.
pub async fn fetch_command(target: &str, version: Option<&str>, out: Option<&Path>) -> Result<()> {
    check_target(target)?;
    let client = ReleaseClient::for_policy(&crate::managed_policy::current())?;
    let Some(out) = out else {
        // Only which release would be installed: nothing is downloaded, so
        // the app can compare it with a reind the host already has.
        let release = latest_installable(&client, target, version).await?;
        println!("{}", release_metadata_line(&release, target));
        return Ok(());
    };
    let fetched = fetch_verified(&client, update::configured_public_key(), target, version).await?;
    write_binary(out, &fetched.binary)?;
    println!("{}", serde_json::to_string(&fetched)?);
    Ok(())
}

/// What `fetch-release` prints without `--out`: which release would be
/// installed, and nothing else (no checksum: nothing was downloaded). The
/// desktop reads this shape apart from the one a download prints.
pub fn release_metadata_line(version: &str, target: &str) -> String {
    serde_json::json!({ "version": version, "target": target }).to_string()
}

/// The version of the release that would be installed for `target`, read
/// from its metadata alone: it must carry the target's archive and signed
/// checksums, or it is refused as an install would be.
pub async fn latest_installable(
    client: &ReleaseClient,
    target: &str,
    version: Option<&str>,
) -> Result<String> {
    check_target(target)?;
    let release = match version {
        Some(version) => client.release(version).await?,
        None => client.latest().await?,
    };
    update::install_assets(&release, target)?;
    Ok(release.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forward_reaches_the_daemon_on_loopback() {
        let at = |bind: &str| loopback_endpoint(bind.parse().unwrap()).unwrap();
        assert_eq!(at("127.0.0.1:47800"), ("127.0.0.1".to_owned(), 47800));
        assert_eq!(at("0.0.0.0:47801"), ("127.0.0.1".to_owned(), 47801));
        assert_eq!(at("[::]:47800"), ("::1".to_owned(), 47800));
        // A concrete loopback address is reached where it is bound.
        assert_eq!(at("127.0.0.2:47802"), ("127.0.0.2".to_owned(), 47802));
        assert_eq!(at("[::1]:47803"), ("::1".to_owned(), 47803));
        assert_eq!(
            at("[::ffff:127.0.0.3]:47804"),
            ("127.0.0.3".to_owned(), 47804)
        );
        // A daemon on a network interface only is never offered.
        for bind in ["192.168.1.20:47800", "[fd00::5]:47800", "100.64.0.9:47800"] {
            assert!(loopback_endpoint(bind.parse().unwrap()).is_err(), "{bind}");
        }
        assert_eq!(endpoint_text("::1", 47800), "[::1]:47800");
        assert_eq!(endpoint_text("127.0.0.1", 47800), "127.0.0.1:47800");
    }

    #[test]
    fn an_ssh_pairing_is_written_for_loopback_without_network_access() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            bind: "127.0.0.1:47855".parse().unwrap(),
            network_access: Some(false),
            ..Config::default()
        };
        let offer = mint(&config, config.bind, Some("box".into()), &PairScope::ALL).unwrap();
        assert_eq!(offer.host, "127.0.0.1");
        assert_eq!(offer.port, 47855);
        assert_eq!(offer.label.as_deref(), Some("box"));
        assert_eq!(offer.scopes, PairScope::ALL.to_vec());
        assert!(offer.uri.starts_with("rein://pair?"));
        assert_eq!(offer.daemon_key.len(), 64);

        let file = crate::remote::pairing::read_direct_pairing(dir.path())
            .unwrap()
            .expect("the running daemon arms this file");
        assert_eq!(file.endpoints, vec!["127.0.0.1:47855".to_owned()]);
        assert!(
            file.loopback_only,
            "an SSH pairing pairs over loopback only"
        );
        assert_eq!(file.scopes, PairScope::ALL.to_vec());
        let ttl = file.expires_at - chrono::Utc::now().timestamp();
        assert!(ttl > 0 && ttl <= SSH_PAIRING_TTL_SECS, "short-lived: {ttl}");
    }

    #[test]
    fn an_ssh_pairing_is_refused_for_a_daemon_on_a_network_interface_only() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            bind: "192.168.1.20:47855".parse().unwrap(),
            ..Config::default()
        };
        assert!(mint(&config, config.bind, None, &PairScope::ALL).is_err());
        assert!(
            crate::remote::pairing::read_direct_pairing(dir.path())
                .unwrap()
                .is_none(),
            "no secret was written"
        );
    }

    #[test]
    fn an_older_running_daemon_waits_for_a_restart() {
        assert!(daemon_outdated(Some("2.6.0"), "2.7.0"));
        assert!(daemon_outdated(Some("v2.6.9"), "2.7.0"));
        assert!(
            daemon_outdated(None, "2.7.0"),
            "a daemon naming no version is old"
        );
        assert!(!daemon_outdated(Some("2.7.0"), "2.7.0"));
        // A newer daemon (the person updated it) is left alone.
        assert!(!daemon_outdated(Some("2.8.0"), "2.7.0"));
        // A build whose own version cannot be read restarts nothing.
        assert!(!daemon_outdated(Some("2.6.0"), "dev"));
    }

    #[test]
    fn an_outdated_daemon_says_whether_it_is_running_a_turn() {
        assert_eq!(
            outdated_answer(Some("2.6.0"), Some(2)),
            serde_json::json!({
                "error": "daemon_outdated",
                "daemon_version": "2.6.0",
                "active_turns": 2,
            })
        );
        assert_eq!(
            outdated_answer(None, None)["active_turns"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn release_metadata_names_the_version_and_target_only() {
        let line = release_metadata_line("2.7.0", "x86_64-unknown-linux-musl");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"version": "2.7.0", "target": "x86_64-unknown-linux-musl"})
        );
        // A download's line adds the checksum, and never the binary.
        let fetched = FetchedRelease {
            version: "2.7.0".into(),
            target: "x86_64-unknown-linux-musl".into(),
            sha256: "ab".repeat(32),
            binary: vec![1, 2, 3],
        };
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&fetched).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "version": "2.7.0",
                "target": "x86_64-unknown-linux-musl",
                "sha256": "ab".repeat(32),
            })
        );
    }

    #[test]
    fn an_ssh_pairing_with_no_scopes_grants_the_safe_default() {
        assert_eq!(ssh_scopes(&[]), PairScope::MINIMAL.to_vec());
        assert_eq!(
            ssh_scopes(&[PairScope::Files]),
            vec![PairScope::View, PairScope::Files]
        );
    }

    #[test]
    fn only_the_published_linux_and_macos_targets_are_fetched() {
        for target in HOST_TARGETS {
            assert!(check_target(target).is_ok(), "{target}");
        }
        assert!(check_target("x86_64-pc-windows-msvc").is_err());
        assert!(check_target("../../etc/passwd").is_err());
        assert!(check_target("").is_err());
    }

    /// A host whose daemon answers each probe with the next state in turn.
    #[derive(Default)]
    struct FakeHost {
        states: std::collections::VecDeque<DaemonState>,
        active: bool,
        probed: Vec<(SocketAddr, bool)>,
        steps: Vec<&'static str>,
        relaunched: Vec<Relaunch>,
    }

    impl FakeHost {
        fn answering(states: impl IntoIterator<Item = DaemonState>, active: bool) -> Self {
            Self {
                states: states.into_iter().collect(),
                active,
                ..Self::default()
            }
        }
    }

    impl UpgradeHost for FakeHost {
        fn service_active(&self) -> bool {
            self.active
        }

        async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState {
            self.probed.push((addr, service_active));
            self.steps.push("probe");
            self.states
                .pop_front()
                .expect("a probe the test did not expect")
        }

        fn install(&mut self) -> Result<()> {
            self.steps.push("install");
            Ok(())
        }

        fn start(&mut self, how: Relaunch) -> Result<()> {
            self.steps.push("start");
            self.relaunched.push(how);
            Ok(())
        }

        fn restart(&mut self, how: Relaunch) -> Result<()> {
            self.steps.push("restart");
            self.relaunched.push(how);
            Ok(())
        }

        fn discard_staged(&mut self) {
            self.steps.push("discard");
        }
    }

    fn running(version: &str, turns: Option<usize>) -> DaemonState {
        DaemonState::Running {
            version: Some(version.into()),
            active_turns: turns,
        }
    }

    fn service_on(health: &str) -> UpdateTarget {
        UpdateTarget {
            registered: RegisteredTarget::Runs {
                binary: "/home/me/.rein/bin/reind".into(),
                health: health.parse().unwrap(),
                data_dir: None,
            },
            // The command's own bind, which must not be the one probed.
            standalone_health: "127.0.0.1:47800".parse().unwrap(),
        }
    }

    #[tokio::test]
    async fn an_active_service_that_does_not_answer_is_refused() {
        let target = service_on("127.0.0.1:47800");
        let mut host = FakeHost::answering(
            [DaemonState::Unreachable {
                addr: "127.0.0.1:47800".parse().unwrap(),
            }],
            true,
        );
        let upgraded = upgrade(&mut host, &target, "2.7.0").await.unwrap();
        assert!(
            matches!(
                upgraded,
                Upgraded::Busy {
                    replaced: false,
                    ..
                }
            ),
            "{upgraded:?}"
        );
        assert_eq!(host.steps, ["probe"], "nothing replaced or restarted");
        assert_eq!(
            host.probed,
            [("127.0.0.1:47800".parse().unwrap(), true)],
            "the service manager's view is asked, never forced to false"
        );
    }

    #[tokio::test]
    async fn a_daemon_that_turns_busy_before_the_restart_is_not_restarted() {
        let target = service_on("127.0.0.1:47800");
        let mut host =
            FakeHost::answering([running("2.6.0", Some(0)), running("2.6.0", Some(1))], true);
        let upgraded = upgrade(&mut host, &target, "2.7.0").await.unwrap();
        assert!(
            matches!(upgraded, Upgraded::Busy { replaced: true, .. }),
            "{upgraded:?}"
        );
        assert_eq!(
            host.steps,
            ["probe", "install", "probe"],
            "checked again right before the restart, which never ran"
        );
    }

    #[tokio::test]
    async fn a_daemon_busy_at_the_first_look_keeps_its_binary() {
        let target = service_on("127.0.0.1:47800");
        for state in [running("2.6.0", Some(2)), running("2.6.0", None)] {
            let mut host = FakeHost::answering([state], true);
            let upgraded = upgrade(&mut host, &target, "2.7.0").await.unwrap();
            assert!(
                matches!(
                    upgraded,
                    Upgraded::Busy {
                        replaced: false,
                        ..
                    }
                ),
                "{upgraded:?}"
            );
            assert_eq!(host.steps, ["probe"]);
        }
    }

    #[tokio::test]
    async fn an_idle_older_daemon_is_moved_and_restarted_after_a_second_look() {
        let target = service_on("127.0.0.1:47800");
        let mut host =
            FakeHost::answering([running("2.6.0", Some(0)), running("2.6.0", Some(0))], true);
        assert_eq!(
            upgrade(&mut host, &target, "2.7.0").await.unwrap(),
            Upgraded::Restarted
        );
        assert_eq!(host.steps, ["probe", "install", "probe", "restart"]);
        assert_eq!(
            host.relaunched,
            [Relaunch::Service],
            "a registered service restarts as registered, never reinstalled"
        );

        let standalone = UpdateTarget {
            registered: RegisteredTarget::NotInstalled,
            standalone_health: "127.0.0.1:47800".parse().unwrap(),
        };
        let mut host = FakeHost::answering(
            [running("2.6.0", Some(0)), running("2.6.0", Some(0))],
            false,
        );
        upgrade(&mut host, &standalone, "2.7.0").await.unwrap();
        assert_eq!(
            host.relaunched,
            [Relaunch::Install],
            "no service: set one up"
        );
    }

    #[tokio::test]
    async fn a_stopped_daemon_is_started_and_a_current_one_left_alone() {
        let target = service_on("127.0.0.1:47800");
        let mut host = FakeHost::answering([DaemonState::Stopped, DaemonState::Stopped], false);
        assert_eq!(
            upgrade(&mut host, &target, "2.7.0").await.unwrap(),
            Upgraded::Started
        );
        assert_eq!(host.steps, ["probe", "install", "probe", "start"]);

        let mut host = FakeHost::answering([running("2.7.0", Some(3))], true);
        assert_eq!(
            upgrade(&mut host, &target, "2.7.0").await.unwrap(),
            Upgraded::Current
        );
        assert_eq!(host.steps, ["probe"], "a current daemon is never touched");
    }

    #[tokio::test]
    async fn the_service_on_a_custom_bind_is_the_one_probed() {
        let target = service_on("127.0.0.1:48123");
        let mut host = FakeHost::answering([running("2.6.0", Some(1))], true);
        upgrade(&mut host, &target, "2.7.0").await.unwrap();
        assert_eq!(
            host.probed,
            [("127.0.0.1:48123".parse().unwrap(), true)],
            "the unit's bind, not the command's"
        );
        let login = Config::default();
        assert_eq!(
            daemon_for(&target, &login).0,
            "127.0.0.1:48123".parse().unwrap(),
            "and the pairing is minted for it"
        );
        let standalone = UpdateTarget {
            registered: RegisteredTarget::NotInstalled,
            standalone_health: "127.0.0.1:47811".parse().unwrap(),
        };
        assert_eq!(
            daemon_for(&standalone, &login).0,
            "127.0.0.1:47811".parse().unwrap()
        );
    }

    #[tokio::test]
    async fn a_service_that_cannot_be_verified_is_never_restarted() {
        let target = UpdateTarget {
            registered: RegisteredTarget::Unverified {
                reason: "ExecStart could not be read".into(),
            },
            standalone_health: "127.0.0.1:47800".parse().unwrap(),
        };
        let mut host = FakeHost::default();
        let upgraded = upgrade(&mut host, &target, "2.7.0").await.unwrap();
        assert!(
            matches!(
                upgraded,
                Upgraded::Busy {
                    replaced: false,
                    ..
                }
            ),
            "{upgraded:?}"
        );
        assert!(host.steps.is_empty(), "not even probed");
    }

    #[test]
    fn a_busy_answer_says_whether_the_binary_moved() {
        assert_eq!(
            busy_answer("reind 2.6.0 is running with 1 active turn(s)", true),
            serde_json::json!({
                "error": "daemon_busy",
                "detail": "reind 2.6.0 is running with 1 active turn(s)",
                "replaced": true,
            })
        );
    }

    // -----------------------------------------------------------------------
    // The service's own bind and data directory, end to end (ADR-142)
    // -----------------------------------------------------------------------

    /// A daemon's `/healthz` on loopback: its version, idle, or a 503 once it
    /// no longer listens there (`None`).
    async fn fake_daemon(
        version: Option<&str>,
    ) -> (SocketAddr, std::sync::Arc<std::sync::Mutex<Option<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = std::sync::Arc::new(std::sync::Mutex::new(version.map(str::to_owned)));
        let serving = std::sync::Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 1024];
                let _ = socket.read(&mut request).await;
                let current = serving.lock().unwrap().clone();
                let response = match current {
                    Some(version) => {
                        let body = serde_json::json!({
                            "status": "ok",
                            "version": version,
                            "active_turns": 0,
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    None => "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\
                             connection: close\r\n\r\n"
                        .to_owned(),
                };
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (addr, state)
    }

    /// The person's unit, written by `reind service install` and then edited
    /// in place to a custom bind: its daemon on `addr`, its data in `data_dir`.
    fn write_unit(fragment: &Path, binary: &Path, addr: SocketAddr, data_dir: &Path) {
        let rendered = crate::service::render_systemd_unit(binary, data_dir)
            .replace("127.0.0.1:47800", &addr.to_string());
        assert!(
            rendered.contains(&format!("REIN_BIND={addr}")),
            "{rendered}"
        );
        std::fs::create_dir_all(fragment.parent().unwrap()).unwrap();
        std::fs::write(fragment, rendered).unwrap();
    }

    /// The service as `reind update` and `pair --ssh` read it, from the unit
    /// on disk (no service manager answers here).
    fn resolve_unit(fragment: &Path, home: &Path) -> UpdateTarget {
        let run = |_: &crate::service::CommandSpec| -> Result<crate::service::CommandOutput> {
            bail!("no systemctl in this test")
        };
        UpdateTarget {
            registered: crate::service::systemd_target_from(fragment, home, &run),
            // The SSH login's own default, which is not where the service runs.
            standalone_health: "127.0.0.1:47800".parse().unwrap(),
        }
    }

    /// A host whose registered service is the unit at `fragment`: restarting
    /// it brings its daemon back on this reind wherever the unit then says.
    /// `Relaunch::Install` renders the unit again from the template, as
    /// `reind service install` does.
    struct UnitHost {
        fragment: std::path::PathBuf,
        home: std::path::PathBuf,
        binary: std::path::PathBuf,
        listens: SocketAddr,
        version: std::sync::Arc<std::sync::Mutex<Option<String>>>,
        relaunched: Vec<Relaunch>,
    }

    impl UnitHost {
        fn relaunch(&mut self, how: Relaunch) {
            self.relaunched.push(how);
            if how == Relaunch::Install {
                let data_dir = match resolve_unit(&self.fragment, &self.home).registered {
                    RegisteredTarget::Runs { data_dir, .. } => data_dir.unwrap(),
                    other => panic!("{other:?}"),
                };
                std::fs::write(
                    &self.fragment,
                    crate::service::render_systemd_unit(&self.binary, &data_dir),
                )
                .unwrap();
            }
            let now = daemon_for(
                &resolve_unit(&self.fragment, &self.home),
                &Config::default(),
            )
            .0;
            *self.version.lock().unwrap() =
                (now == self.listens).then(|| crate::version().to_owned());
        }
    }

    impl UpgradeHost for UnitHost {
        fn service_active(&self) -> bool {
            true
        }

        async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState {
            update::daemon_state(addr, service_active).await
        }

        fn install(&mut self) -> Result<()> {
            Ok(())
        }

        fn start(&mut self, how: Relaunch) -> Result<()> {
            self.relaunch(how);
            Ok(())
        }

        fn restart(&mut self, how: Relaunch) -> Result<()> {
            self.relaunch(how);
            Ok(())
        }

        fn discard_staged(&mut self) {}
    }

    /// The service's unit, with its data folder and a login default apart.
    struct Service {
        home: tempfile::TempDir,
        fragment: std::path::PathBuf,
        data_dir: std::path::PathBuf,
        login: Config,
    }

    fn service_with_own_data_dir(addr: SocketAddr) -> Service {
        let home = tempfile::tempdir().unwrap();
        let fragment = home.path().join(".config/systemd/user/rein.service");
        let data_dir = home.path().join("srv/rein");
        write_unit(
            &fragment,
            &home.path().join(".rein/bin/reind"),
            addr,
            &data_dir,
        );
        let login = Config {
            data_dir: home.path().join(".local/share/rein"),
            ..Config::default()
        };
        Service {
            home,
            fragment,
            data_dir,
            login,
        }
    }

    fn noise_key_in(data_dir: &Path) -> String {
        let identity =
            rein_transport::keys::load_or_create(&rein_transport::keys::FileKeyStore::new(
                Config::with_data_dir(data_dir).transport_identity_path(),
            ))
            .unwrap();
        hex::encode(identity.public().noise_public)
    }

    fn assert_minted_where_the_service_runs(service: &Service, offer: &SshPairingOffer) {
        assert!(
            crate::remote::pairing::read_direct_pairing(&service.data_dir)
                .unwrap()
                .is_some(),
            "the offer is in the folder the running daemon watches"
        );
        assert!(
            crate::remote::pairing::read_direct_pairing(&service.login.data_dir)
                .unwrap()
                .is_none(),
            "never in the SSH login's default folder"
        );
        assert_eq!(
            offer.daemon_key,
            noise_key_in(&service.data_dir),
            "under the running daemon's own key"
        );
    }

    #[tokio::test]
    async fn an_idle_upgrade_keeps_the_custom_bind_and_pairs_where_the_service_runs() {
        let (addr, version) = fake_daemon(Some("0.0.1")).await;
        let service = service_with_own_data_dir(addr);
        let unit_before = std::fs::read_to_string(&service.fragment).unwrap();
        let mut host = UnitHost {
            fragment: service.fragment.clone(),
            home: service.home.path().to_path_buf(),
            binary: service.home.path().join(".rein/bin/reind"),
            listens: addr,
            version,
            relaunched: Vec::new(),
        };
        let (fragment, home) = (service.fragment.clone(), service.home.path().to_path_buf());
        let paired = pair_flow(
            &service.login,
            Some("box".into()),
            &PairScope::ALL,
            Duration::from_secs(5),
            Some(&mut host),
            || resolve_unit(&fragment, &home),
            Duration::ZERO,
        )
        .await
        .unwrap();

        assert_eq!(host.relaunched, [Relaunch::Service]);
        assert_eq!(
            std::fs::read_to_string(&service.fragment).unwrap(),
            unit_before,
            "the unit, its bind and its data folder are as the person left them"
        );
        let Paired::Offer(offer) = paired else {
            panic!("the restarted daemon answers on its custom port: {paired:?}");
        };
        assert_eq!(offer.port, addr.port());
        assert_minted_where_the_service_runs(&service, &offer);
    }

    #[tokio::test]
    async fn a_current_service_is_paired_in_its_own_data_folder() {
        let (addr, _version) = fake_daemon(Some(crate::version())).await;
        let service = service_with_own_data_dir(addr);
        let (fragment, home) = (service.fragment.clone(), service.home.path().to_path_buf());
        let paired = pair_flow::<UnitHost>(
            &service.login,
            None,
            &PairScope::ALL,
            Duration::from_secs(5),
            None,
            || resolve_unit(&fragment, &home),
            Duration::ZERO,
        )
        .await
        .unwrap();
        let Paired::Offer(offer) = paired else {
            panic!("{paired:?}");
        };
        assert_eq!(offer.port, addr.port());
        assert_minted_where_the_service_runs(&service, &offer);
    }

    #[test]
    fn only_a_native_binary_that_answers_as_reind_is_reind() {
        assert!(version_line_is_reind("reind 2.6.0\n"));
        assert!(!version_line_is_reind("2025.1.0 linux-x64 (2025-01-01)\n"));
        assert!(!version_line_is_reind("reind\n"));
        assert!(!version_line_is_reind("echo (GNU coreutils) 9.4\n"));
        assert!(native_executable(b"\x7fELF\x02\x01"));
        assert!(native_executable(&[0xcf, 0xfa, 0xed, 0xfe]));
        assert!(!native_executable(b"#!/bin/sh\nexec reind \"$@\"\n"));
        assert!(!native_executable(b""));
    }

    // --- The service's launcher, and the background fallback (round 5) -----
    #[cfg(unix)]
    mod launcher_and_fallback {
        use super::*;

        /// A host with no user manager (a container): the service never reports
        /// active, and everything else is the real [`SystemHost`].
        struct NoUserManager(SystemHost);

        impl UpgradeHost for NoUserManager {
            fn service_active(&self) -> bool {
                false
            }

            async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState {
                update::daemon_state(addr, service_active).await
            }

            fn install(&mut self) -> Result<()> {
                self.0.install()
            }

            fn start(&mut self, how: Relaunch) -> Result<()> {
                self.0.start(how)
            }

            fn restart(&mut self, how: Relaunch) -> Result<()> {
                self.0.restart(how)
            }

            fn discard_staged(&mut self) {
                self.0.discard_staged();
            }
        }

        fn write_executable(path: &Path, text: &str) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// The staged reind the add copied over, and where it goes.
        fn staged_reind(home: &Path) -> (std::path::PathBuf, UpgradeRequest) {
            let staged = home.join(".rein/bin/.reind-new");
            std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
            std::fs::write(&staged, b"the new reind").unwrap();
            let request = UpgradeRequest {
                install_to: Some(home.join(".rein/bin/reind")),
            };
            (staged, request)
        }

        fn assert_nothing_moved(home: &Path, staged: &Path, launcher: &Path, before: &[u8]) {
            assert_eq!(
                std::fs::read(launcher).unwrap(),
                before,
                "the launcher is byte for byte as the person left it"
            );
            assert!(staged.exists(), "the staged reind did not move");
            assert!(
                !home.join(".rein/bin/reind").exists(),
                "nothing was put in place"
            );
        }

        #[tokio::test]
        async fn an_add_refuses_a_unit_started_through_a_version_manager() {
            let (addr, _version) = fake_daemon(Some("0.0.1")).await;
            let home = tempfile::tempdir().unwrap();
            // A version manager that runs reind: a native program, not reind.
            let mise = home.path().join(".local/bin/mise");
            std::fs::create_dir_all(mise.parent().unwrap()).unwrap();
            std::fs::copy("/bin/echo", &mise).unwrap();
            let before = std::fs::read(&mise).unwrap();
            let fragment = home.path().join(".config/systemd/user/rein.service");
            std::fs::create_dir_all(fragment.parent().unwrap()).unwrap();
            std::fs::write(
                &fragment,
                format!(
                    "[Service]\nExecStart=%h/.local/bin/mise exec -- reind serve\n\
                     Environment=REIN_BIND={addr}\n"
                ),
            )
            .unwrap();
            let target = resolve_unit(&fragment, home.path());
            assert!(
                matches!(&target.registered, RegisteredTarget::Runs { binary, .. } if *binary == mise),
                "{target:?}"
            );
            let (staged, request) = staged_reind(home.path());
            let mut host = NoUserManager(SystemHost::for_binary(staged.clone(), request, &target));
            host.0.home = Some(home.path().to_path_buf());
            let login = Config {
                data_dir: home.path().join(".local/share/rein"),
                ..Config::default()
            };

            let error = pair_flow(
                &login,
                None,
                &PairScope::ALL,
                Duration::from_secs(5),
                Some(&mut host),
                || target.clone(),
                Duration::ZERO,
            )
            .await
            .expect_err("the add fails");

            assert_eq!(error.to_string(), launcher_refusal(&mise));
            assert!(error.to_string().contains("update reind yourself"));
            assert_nothing_moved(home.path(), &staged, &mise, &before);
        }

        #[test]
        fn a_launch_agent_started_through_a_wrapper_script_is_refused() {
            let home = tempfile::tempdir().unwrap();
            // A wrapper that answers `--version` as reind does: still not reind.
            let wrapper = home.path().join("bin/run-reind");
            write_executable(&wrapper, "#!/bin/sh\necho reind 0.0.1\n");
            let before = std::fs::read(&wrapper).unwrap();
            let plist = home
                .path()
                .join("Library/LaunchAgents/dev.spwnd.rein.plist");
            std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
            std::fs::write(
                &plist,
                crate::service::render_launchd_plist(
                    &wrapper,
                    &home.path().join("data"),
                    home.path(),
                ),
            )
            .unwrap();
            let target = UpdateTarget {
                registered: crate::service::launchd_target_from(&plist),
                standalone_health: "127.0.0.1:47800".parse().unwrap(),
            };
            assert!(
                matches!(&target.registered, RegisteredTarget::Runs { binary, .. } if *binary == wrapper),
                "{target:?}"
            );
            let (staged, request) = staged_reind(home.path());
            let mut host = SystemHost::for_binary(staged.clone(), request, &target);

            let error = host.install().expect_err("refused before anything moves");

            assert_eq!(error.to_string(), launcher_refusal(&wrapper));
            assert_nothing_moved(home.path(), &staged, &wrapper, &before);
        }

        #[test]
        fn a_managed_service_binary_is_not_replaced_without_install_to_either() {
            let home = tempfile::tempdir().unwrap();
            let this = home.path().join("bin/reind");
            write_executable(&this, "the new reind");
            let service = home.path().join("service/reind");
            write_executable(&service, "the service's reind");
            let host_for = |service: &Path, install_to, updates: &str| {
                let target = UpdateTarget {
                    registered: RegisteredTarget::Runs {
                        binary: service.to_path_buf(),
                        health: "127.0.0.1:47800".parse().unwrap(),
                        data_dir: None,
                    },
                    standalone_health: "127.0.0.1:47800".parse().unwrap(),
                };
                let mut host =
                    SystemHost::for_binary(this.clone(), UpgradeRequest { install_to }, &target);
                let policy = format!(
                    r#"{{"schemaVersion": 1, "organization": "Example Corp", "updates": {updates}}}"#
                );
                host.policy = std::sync::Arc::new(
                    rein_managed_policy::ManagedPolicy::parse(policy.as_bytes()).unwrap(),
                );
                host
            };
            let installed = home.path().join(".rein/bin/reind");

            for updates in [
                r#"{"mode": "off"}"#,
                r#"{"feedUrl": "https://updates.example.com/rein"}"#,
            ] {
                for install_to in [None, Some(installed.clone())] {
                    let error = host_for(&service, install_to, updates)
                        .install()
                        .expect_err("refused before anything moves");
                    assert!(error.to_string().contains("Example Corp"), "{error}");
                    assert_eq!(std::fs::read(&service).unwrap(), b"the service's reind");
                    assert!(this.exists() && !installed.exists());
                }
                // The service already runs this reind: nothing is replaced.
                host_for(&this, None, updates).install().unwrap();
            }
        }

        /// A reind whose service manager always fails: no user manager. It notes
        /// each call in `~/calls`; `serve` is the background daemon starting.
        fn reind_without_user_manager(home: &Path) -> std::path::PathBuf {
            let reind = home.join(".rein/bin/reind");
            write_executable(
                &reind,
                "#!/bin/sh\necho \"$*\" >>\"$HOME/calls\"\n\
                 case \"$1\" in service) exit 1 ;; esac\nexit 0\n",
            );
            reind
        }

        /// The calls so far, once `serve` is among them or after a few seconds.
        fn calls_until_serve(home: &Path) -> Vec<String> {
            let path = home.join("calls");
            for _ in 0..100 {
                let calls = std::fs::read_to_string(&path).unwrap_or_default();
                if calls.lines().any(|line| line == "serve") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let calls = std::fs::read_to_string(&path).unwrap_or_default();
            let _ = std::fs::remove_file(&path);
            calls.lines().map(str::to_owned).collect()
        }

        fn unused_loopback() -> SocketAddr {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        }

        #[tokio::test]
        async fn a_unit_left_by_a_failed_install_does_not_block_the_background_daemon() {
            let home = tempfile::tempdir().unwrap();
            let reind = reind_without_user_manager(home.path());
            let addr = unused_loopback();
            let host_for = |target: &UpdateTarget| {
                let mut host = SystemHost::for_binary(
                    reind.clone(),
                    UpgradeRequest { install_to: None },
                    target,
                );
                host.home = Some(home.path().to_path_buf());
                NoUserManager(host)
            };

            // The first add: nothing registered, `service install` fails, and
            // the daemon starts in the background.
            let first = UpdateTarget {
                registered: RegisteredTarget::NotInstalled,
                standalone_health: addr,
            };
            let started = upgrade(&mut host_for(&first), &first, crate::version())
                .await
                .unwrap();
            assert_eq!(started, Upgraded::Started);
            assert_eq!(calls_until_serve(home.path()), ["service install", "serve"]);
            assert!(home.path().join(".rein").join(STANDALONE_MARKER).exists());

            // That install wrote its unit before `daemon-reload` failed; the
            // container restarts, and the next add reads a registered service.
            let fragment = home.path().join(".config/systemd/user/rein.service");
            write_unit(&fragment, &reind, addr, &home.path().join("data"));
            let left = resolve_unit(&fragment, home.path());
            assert!(
                matches!(&left.registered, RegisteredTarget::Runs { binary, .. } if *binary == reind),
                "{left:?}"
            );

            // The second add brings the daemon back in the background.
            let again = upgrade(&mut host_for(&left), &left, crate::version())
                .await
                .unwrap();
            assert_eq!(again, Upgraded::Started);
            assert_eq!(
                calls_until_serve(home.path()),
                ["service restart", "service install", "serve"]
            );

            // An idle upgrade in the same state replaces the background daemon.
            let (old, _version) = fake_daemon(Some("0.0.1")).await;
            let idle = UpdateTarget {
                registered: match left.registered.clone() {
                    RegisteredTarget::Runs {
                        binary, data_dir, ..
                    } => RegisteredTarget::Runs {
                        binary,
                        health: old,
                        data_dir,
                    },
                    other => other,
                },
                standalone_health: addr,
            };
            let restarted = upgrade(&mut host_for(&idle), &idle, crate::version())
                .await
                .unwrap();
            assert_eq!(restarted, Upgraded::Restarted);
            assert_eq!(calls_until_serve(home.path()), ["service restart", "serve"]);
        }

        #[test]
        fn a_background_daemon_writes_its_own_capped_log() {
            let home = tempfile::tempdir().unwrap();
            let reind = home.path().join("reind");
            write_executable(
                &reind,
                "#!/bin/sh\ncase \"$1\" in service) exit 1 ;; esac\n\
                 echo \"$REIN_LOG_FILE\" >\"$HOME/log-file.tmp\"\n\
                 mv \"$HOME/log-file.tmp\" \"$HOME/log-file\"\n",
            );
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(START_SCRIPT)
                .arg("sh")
                .arg(&reind)
                .env("HOME", home.path())
                .status()
                .unwrap();
            assert!(status.success());
            let noted = home.path().join("log-file");
            for _ in 0..100 {
                if noted.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let log = home.path().join(".rein").join("reind.log");
            assert_eq!(
                std::fs::read_to_string(&noted).unwrap().trim(),
                log.to_string_lossy()
            );
            // Nothing appends to the log behind reind's back.
            assert!(!log.exists());
            assert!(home.path().join(".rein").join("reind.err.log").exists());
        }

        #[test]
        fn a_failing_service_rein_never_ran_in_the_background_is_not_worked_around() {
            let home = tempfile::tempdir().unwrap();
            let reind = reind_without_user_manager(home.path());
            let target = service_on("127.0.0.1:47800");
            let mut host =
                SystemHost::for_binary(reind.clone(), UpgradeRequest { install_to: None }, &target);
            host.service_binary = Some(reind);
            host.home = Some(home.path().to_path_buf());

            assert!(host.start(Relaunch::Service).is_err());
            assert!(host.restart(Relaunch::Service).is_err());
            let calls = std::fs::read_to_string(home.path().join("calls")).unwrap();
            assert!(
                !calls.lines().any(|line| line == "serve"),
                "no background daemon without the marker: {calls}"
            );
        }
    }
}
