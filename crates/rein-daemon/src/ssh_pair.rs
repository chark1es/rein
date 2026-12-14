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
use crate::update::{self, DaemonState, ReleaseClient, ReleaseRepository};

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
/// SSH forward reaches it. An unspecified bind listens on loopback too.
pub fn loopback_endpoint(bind: SocketAddr) -> (String, u16) {
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() || ip.is_loopback() => {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
        IpAddr::V6(ip) if ip.is_unspecified() || ip.is_loopback() => {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        }
        // A daemon bound to one interface only is reached there; the forward
        // still runs on this computer, so the address is never exposed.
        ip => ip,
    };
    (ip.to_string(), bind.port())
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
    label: Option<String>,
    scopes: &[PairScope],
) -> Result<SshPairingOffer> {
    config.ensure_data_dir()?;
    let identity = rein_transport::keys::load_or_create(&rein_transport::keys::FileKeyStore::new(
        config.transport_identity_path(),
    ))
    .map_err(|error| anyhow::anyhow!("load the transport identity: {error}"))?;
    let (host, port) = loopback_endpoint(config.bind);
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

/// Whether the daemon this configuration names answers its health check,
/// asking for up to `wait`.
async fn wait_until_running(config: &Config, wait: Duration) -> bool {
    let addr = update::health_addr(config.bind);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if matches!(
            update::daemon_state(addr, false).await,
            DaemonState::Running { .. }
        ) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

/// `reind pair --ssh`: prints the offer, or `{"error":"not_running"}` and
/// exits with [`NOT_RUNNING_EXIT`] when no daemon answers within `wait`.
pub async fn pair_command(
    config: &Config,
    label: Option<String>,
    scopes: &[PairScope],
    wait: Duration,
) -> Result<()> {
    if !wait_until_running(config, wait).await {
        println!("{}", serde_json::json!({ "error": "not_running" }));
        std::process::exit(NOT_RUNNING_EXIT);
    }
    let offer = mint(config, label, scopes)?;
    tokio::time::sleep(ARM_WAIT).await;
    println!("{}", serde_json::to_string(&offer)?);
    Ok(())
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
        println!(
            "{}",
            serde_json::json!({ "version": release, "target": target })
        );
        return Ok(());
    };
    let fetched = fetch_verified(&client, update::configured_public_key(), target, version).await?;
    write_binary(out, &fetched.binary)?;
    println!("{}", serde_json::to_string(&fetched)?);
    Ok(())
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
        assert_eq!(
            loopback_endpoint("127.0.0.1:47800".parse().unwrap()),
            ("127.0.0.1".to_owned(), 47800)
        );
        assert_eq!(
            loopback_endpoint("0.0.0.0:47801".parse().unwrap()),
            ("127.0.0.1".to_owned(), 47801)
        );
        assert_eq!(
            loopback_endpoint("[::]:47800".parse().unwrap()),
            ("::1".to_owned(), 47800)
        );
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
        let offer = mint(&config, Some("box".into()), &PairScope::ALL).unwrap();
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
        assert_eq!(file.scopes, PairScope::ALL.to_vec());
        let ttl = file.expires_at - chrono::Utc::now().timestamp();
        assert!(ttl > 0 && ttl <= SSH_PAIRING_TTL_SECS, "short-lived: {ttl}");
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
}
