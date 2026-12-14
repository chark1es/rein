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
use crate::update::{self, DaemonState, ReleaseClient, ReleaseRepository, UpdateTarget};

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

/// Where the daemon `pair --ssh` pairs with answers: the registered
/// service's own endpoint, read from its unit, plist or task the way `reind
/// update` reads it (a service on a custom `--bind` included), else this
/// command's bind.
pub(crate) fn daemon_endpoint(target: &UpdateTarget) -> SocketAddr {
    match &target.registered {
        RegisteredTarget::Runs { health, .. } => *health,
        RegisteredTarget::NotInstalled | RegisteredTarget::Unverified { .. } => {
            target.standalone_health
        }
    }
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
    let target = UpdateTarget::resolve(config);
    let addr = daemon_endpoint(&target);
    if let Some(request) = upgrade_to {
        let mut host = SystemHost::new(request)?;
        match upgrade(&mut host, &target, crate::version()).await? {
            Upgraded::Busy { problem, replaced } => {
                println!("{}", busy_answer(&problem, replaced));
                std::process::exit(DAEMON_BUSY_EXIT);
            }
            Upgraded::Current => host.discard_staged(),
            Upgraded::Started | Upgraded::Restarted => {}
        }
    }
    let Some(running) = wait_until_running(addr, wait).await else {
        println!("{}", serde_json::json!({ "error": "not_running" }));
        std::process::exit(NOT_RUNNING_EXIT);
    };
    if daemon_outdated(running.version.as_deref(), crate::version()) {
        println!(
            "{}",
            outdated_answer(running.version.as_deref(), running.active_turns)
        );
        std::process::exit(DAEMON_OUTDATED_EXIT);
    }
    let offer = mint(config, addr, label, scopes)?;
    tokio::time::sleep(ARM_WAIT).await;
    println!("{}", serde_json::to_string(&offer)?);
    Ok(())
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

/// The steps [`upgrade`] takes on the host; a test fakes them.
pub(crate) trait UpgradeHost {
    /// Whether the service manager reports the registered service active.
    fn service_active(&self) -> bool;
    /// The daemon at `addr`, as `reind update` reads it.
    async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState;
    /// Moves the staged binary into place; nothing when none is staged.
    fn install(&mut self) -> Result<()>;
    /// Starts the daemon on the installed binary.
    fn start(&mut self) -> Result<()>;
    /// Restarts the running daemon onto the installed binary.
    fn restart(&mut self) -> Result<()>;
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
    // Right before the start or restart.
    let active = registered && host.service_active();
    match step_for(&host.probe(addr, active).await, this) {
        Step::Current => Ok(Upgraded::Current),
        Step::Busy(problem) => Ok(Upgraded::Busy {
            problem,
            replaced: true,
        }),
        Step::Start => {
            host.start()?;
            Ok(Upgraded::Started)
        }
        Step::Restart => {
            host.restart()?;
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
    /// The binary the daemon runs on once it starts again.
    binary: std::path::PathBuf,
}

impl SystemHost {
    fn new(request: UpgradeRequest) -> Result<Self> {
        let this = std::env::current_exe().context("find this reind")?;
        let binary = request.install_to.clone().unwrap_or_else(|| this.clone());
        Ok(Self {
            this,
            install_to: request.install_to,
            binary,
        })
    }

    /// Deletes a staged copy that will not be used: a current daemon runs.
    fn discard_staged(&self) {
        if self.install_to.is_some() {
            let _ = std::fs::remove_file(&self.this);
        }
    }

    /// Runs `script` with `sh`, this binary as `$1`, and the logs in `~/.rein`.
    fn sh(&self, script: &str) -> Result<()> {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(&self.binary)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .context("run sh")?;
        if status.success() {
            Ok(())
        } else {
            bail!("the daemon could not be started ({status})")
        }
    }
}

/// Starts reind as the person's service, or in the background where no
/// service manager runs (a container).
const START_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service install >\"$HOME/.rein/service-install.log\" 2>&1; then exit 0; fi\n\
    nohup \"$1\" serve >>\"$HOME/.rein/reind.log\" 2>&1 </dev/null &\n";

/// Points the service at this binary and restarts it, or replaces the
/// background daemon rein started where no service manager runs.
const RESTART_SCRIPT: &str = "mkdir -p \"$HOME/.rein\"\n\
    if \"$1\" service install >\"$HOME/.rein/service-install.log\" 2>&1 && \
    \"$1\" service restart >>\"$HOME/.rein/service-install.log\" 2>&1; then exit 0; fi\n\
    pkill -x -f \"$1 serve\" >/dev/null 2>&1; sleep 1\n\
    nohup \"$1\" serve >>\"$HOME/.rein/reind.log\" 2>&1 </dev/null &\n";

impl UpgradeHost for SystemHost {
    fn service_active(&self) -> bool {
        crate::service::is_active()
    }

    async fn probe(&mut self, addr: SocketAddr, service_active: bool) -> DaemonState {
        update::daemon_state(addr, service_active).await
    }

    fn install(&mut self) -> Result<()> {
        let Some(to) = &self.install_to else {
            return Ok(());
        };
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::rename(&self.this, to)
            .with_context(|| format!("move {} to {}", self.this.display(), to.display()))
    }

    fn start(&mut self) -> Result<()> {
        self.sh(START_SCRIPT)
    }

    fn restart(&mut self) -> Result<()> {
        self.sh(RESTART_SCRIPT)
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
    let client = ReleaseClient::new(ReleaseRepository::configured()?)?;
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

        fn start(&mut self) -> Result<()> {
            self.steps.push("start");
            Ok(())
        }

        fn restart(&mut self) -> Result<()> {
            self.steps.push("restart");
            Ok(())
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
        assert_eq!(
            daemon_endpoint(&target),
            "127.0.0.1:48123".parse().unwrap(),
            "and the pairing is minted for it"
        );
        let standalone = UpdateTarget {
            registered: RegisteredTarget::NotInstalled,
            standalone_health: "127.0.0.1:47811".parse().unwrap(),
        };
        assert_eq!(
            daemon_endpoint(&standalone),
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
}
