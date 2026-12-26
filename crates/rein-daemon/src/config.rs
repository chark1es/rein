//! Daemon configuration: data directory, listeners and logging.
//!
//! Configuration comes from CLI flags (see [`crate::cli`]), environment
//! variables and platform defaults, in that order. There is deliberately no
//! config file yet: Phase 1b needs one unambiguous source of truth for the
//! data directory so `serve`, `token` and `doctor` cannot disagree.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rein_managed_policy::ManagedPolicy;

use crate::remote::TailscaleMode;

/// The loopback address a fresh daemon listens on.
pub const DEFAULT_BIND: &str = "127.0.0.1:47800";

/// The desktop application directory name.
pub const APP_DIR: &str = "rein";

/// Resolved daemon configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Directory holding the SQLite cache, access token and future blobs.
    pub data_dir: PathBuf,
    /// Primary listen address.
    pub bind: SocketAddr,
    /// Extra address to listen on (for example a Tailscale IP); loopback only
    /// by default because remote access arrives through the transport crate.
    pub extra_bind: Option<SocketAddr>,
    /// Whether to detect and bind/advertise Tailscale automatically.
    pub tailscale: TailscaleMode,
    /// One-shot network access override from the CLI or environment.
    ///
    /// `None` uses the setting persisted in the data directory. A value is
    /// written through at startup, so a headless `reind serve
    /// --network-access on` and the UI agree on what is stored.
    pub network_access: Option<bool>,
    /// Port for the dedicated network listener.
    ///
    /// A separate wildcard port avoids a conflict with the loopback bind and
    /// keeps plaintext `/ws` off the LAN.
    pub network_port: u16,
    /// `tracing` filter directive.
    pub log_level: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            bind: DEFAULT_BIND
                .parse()
                .expect("the default bind address is valid"),
            extra_bind: None,
            tailscale: TailscaleMode::Auto,
            network_access: None,
            network_port: crate::network_access::DEFAULT_NETWORK_PORT,
            log_level: "rein_daemon=info".to_owned(),
        }
    }
}

impl Config {
    /// Builds a configuration rooted at `data_dir` with the default listener.
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            ..Self::default()
        }
    }

    /// Path of the local access token.
    pub fn access_token_path(&self) -> PathBuf {
        self.data_dir.join("access_token")
    }

    /// Path of the SQLite event cache.
    pub fn event_db_path(&self) -> PathBuf {
        self.data_dir.join("events.db")
    }

    /// Path of the MCP server and share registry (ADR-006).
    pub fn mcp_db_path(&self) -> PathBuf {
        self.data_dir.join("mcp.db")
    }

    /// Path of the encrypted fallback secret store used when no OS keychain is
    /// available. Values never live in [`Self::mcp_db_path`].
    pub fn mcp_secrets_path(&self) -> PathBuf {
        self.data_dir.join("mcp-secrets")
    }

    /// Path of the durable usage ledger.
    pub fn meter_db_path(&self) -> PathBuf {
        self.data_dir.join("meter.db")
    }

    /// Path of the Noise transport identity.
    pub fn transport_identity_path(&self) -> PathBuf {
        self.data_dir.join("transport-identity")
    }

    /// Path of the key that signs this daemon's rein-connect requests.
    ///
    /// Kept apart from the transport identity so a revoked connect device can
    /// get a new proof key without changing the Noise key clients have pinned.
    pub fn connect_identity_path(&self) -> PathBuf {
        self.data_dir.join("connect-identity")
    }

    /// Path of the paired-device allowlist written by the secure transport.
    pub fn allowlist_path(&self) -> PathBuf {
        self.data_dir.join("transport-allowlist")
    }

    /// Path of the persisted device registry (keys, scopes, provenance).
    pub fn devices_path(&self) -> PathBuf {
        self.data_dir.join("devices.json")
    }

    /// Path of the persisted rein-connect session.
    pub fn connect_credentials_path(&self) -> PathBuf {
        self.data_dir
            .join(crate::remote::credentials::CREDENTIALS_FILE)
    }

    /// Path of the pending direct-pairing file.
    pub fn direct_pairing_path(&self) -> PathBuf {
        crate::remote::pairing::direct_pairing_path(&self.data_dir)
    }

    /// Path of the remote-action audit trail.
    pub fn remote_audit_path(&self) -> PathBuf {
        self.data_dir.join(crate::remote::audit::AUDIT_FILE)
    }

    /// Path of the public forge-account metadata (no tokens).
    pub fn forge_accounts_path(&self) -> PathBuf {
        self.data_dir.join(crate::forge::ACCOUNTS_FILE)
    }

    /// Path of custom forge host mappings.
    pub fn forge_hosts_path(&self) -> PathBuf {
        self.data_dir.join(crate::forge::HOSTS_FILE)
    }

    /// Path of the local forge write audit trail.
    pub fn forge_audit_path(&self) -> PathBuf {
        self.data_dir.join(crate::forge::AUDIT_FILE)
    }

    /// Directory holding content-addressed attachment blobs (ADR-008).
    pub fn blob_dir(&self) -> PathBuf {
        self.data_dir.join("blobs")
    }

    /// Directory holding CLIProxyAPI profile metadata (ADR-015).
    pub fn proxy_dir(&self) -> PathBuf {
        self.data_dir.join("proxy")
    }

    /// Directory holding encrypted proxy secrets when no keychain is available.
    pub fn proxy_secret_dir(&self) -> PathBuf {
        self.proxy_dir().join("secrets")
    }

    /// Directory holding per-thread materialised attachment copies.
    pub fn attachments_dir(&self) -> PathBuf {
        self.data_dir.join("attachments")
    }

    /// Largest attachment this daemon accepts, in bytes.
    ///
    /// Defaults to 50 MiB. `REIN_MAX_BLOB_BYTES` overrides it for hosts that
    /// need a different ceiling; the UI reads the limit from the daemon's error
    /// rather than duplicating the number.
    pub fn max_blob_bytes(&self) -> u64 {
        std::env::var("REIN_MAX_BLOB_BYTES")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(50 * 1024 * 1024)
    }

    /// How long an unreferenced blob or an abandoned upload survives.
    ///
    /// Defaults to 24 hours. The grace window is what keeps a just-committed
    /// upload from being swept before the message that references it lands.
    pub fn blob_gc_grace(&self) -> std::time::Duration {
        std::env::var("REIN_BLOB_GRACE_SECS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_secs)
            .unwrap_or(std::time::Duration::from_secs(24 * 60 * 60))
    }

    /// How long a running turn's provider may stay silent before rein ends
    /// the turn as failed (ADR-201).
    ///
    /// Defaults to 15 minutes. `REIN_TURN_STALL_MINUTES` overrides it; `0`
    /// turns the watchdog off. Time a tool runs or an approval waits never
    /// counts.
    pub fn turn_stall_window(&self) -> Option<std::time::Duration> {
        stall_window(std::env::var(TURN_STALL_ENV).ok().as_deref())
    }

    /// How often the attachment GC runs.
    pub fn blob_gc_interval(&self) -> std::time::Duration {
        std::env::var("REIN_BLOB_GC_SECS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
            .map(std::time::Duration::from_secs)
            .unwrap_or(std::time::Duration::from_secs(60 * 60))
    }

    /// Path of the persisted network-access setting.
    pub fn network_access_path(&self) -> PathBuf {
        crate::network_access::network_access_path(&self.data_dir)
    }

    /// The effective network access setting, writing an override through.
    ///
    /// The CLI flag and environment variable are one-shot inputs for a start;
    /// persisting them keeps `reind pair --direct` and the UI reading the same
    /// value, whether or not this process is still the one serving.
    ///
    /// A value the administrator locked wins over both, and is never written
    /// to the person's own file.
    pub fn network_access_enabled(&self) -> bool {
        self.network_access_under(&crate::managed_policy::current())
    }

    /// A locked-off network setting leaves only explicit loopback sockets.
    /// Reject an incompatible primary address before starting any services.
    pub(crate) fn apply_listener_policy(&mut self, policy: &ManagedPolicy) -> anyhow::Result<()> {
        let access = crate::managed_policy::network_access(policy, || None);
        if access.locked && !access.enabled {
            if !self.bind.ip().is_loopback() {
                anyhow::bail!(
                    "{}; use a loopback address for --bind",
                    policy.locked_message("network.access")
                );
            }
            if self
                .extra_bind
                .is_some_and(|extra| !extra.ip().is_loopback())
            {
                tracing::warn!(
                    "ignoring --extra-bind because the administrator disabled network access"
                );
                self.extra_bind = None;
            }
            self.tailscale = TailscaleMode::Off;
        }
        Ok(())
    }

    /// [`Self::network_access_enabled`] under a given policy.
    pub(crate) fn network_access_under(&self, policy: &ManagedPolicy) -> bool {
        let managed = crate::managed_policy::network_access(policy, || {
            crate::network_access::chosen(&self.data_dir)
        });
        if managed.locked {
            return managed.enabled;
        }
        let stored = managed.enabled;
        match self.network_access {
            Some(enabled) => {
                if enabled != stored
                    && let Err(error) =
                        crate::network_access::write_enabled(&self.data_dir, enabled)
                {
                    tracing::warn!(%error, "could not persist the network access setting");
                }
                enabled
            }
            None => stored,
        }
    }

    /// Creates the data directory if it does not exist.
    ///
    /// On Unix the directory is created with `0700`; it holds the access token
    /// and, later, harness credentials and blob paths.
    pub fn ensure_data_dir(&self) -> Result<()> {
        create_private_dir(&self.data_dir)
    }
}

/// The platform data directory for rein.
///
/// `dirs::data_dir` is XDG on Linux (`$XDG_DATA_HOME` or
/// `~/.local/share`), `~/Library/Application Support` on macOS and
/// `%APPDATA%` on Windows. `REIN_DATA_DIR` wins when the CLI does not pass one.
///
/// This only looks: while an h4rn 1.x folder (`<data>/h4rn`) exists and the
/// rein one does not, that is the default. [`resolve_data_dir`] moves it.
pub fn default_data_dir() -> PathBuf {
    if let Some(value) = rein_protocol::legacy::env_var_os("REIN_DATA_DIR") {
        return PathBuf::from(value);
    }
    crate::legacy::peek_default_data_dir(&platform_data_dir())
}

/// The data directory a command runs with, given the `--data-dir` (or
/// `REIN_DATA_DIR`) it was started with, if any.
///
/// With none, an h4rn 1.x folder is first moved to the rein name when no
/// daemon is running on it (ADR-066). An explicit path to that same 1.x
/// default folder counts as the default: every 1.x service unit, launch
/// agent and scheduled task names it explicitly, and following the move
/// keeps such a service and the desktop app's daemon on one folder.
pub fn resolve_data_dir(explicit: Option<&Path>) -> PathBuf {
    let base = platform_data_dir();
    match explicit {
        Some(path) if !crate::legacy::is_legacy_default_data_dir(path, &base) => path.to_path_buf(),
        _ => crate::legacy::resolve_default_data_dir(&base),
    }
}

/// The platform data directory everything above lives in.
pub fn platform_data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Creates a directory with private permissions on Unix.
pub fn create_private_dir(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(path)
        .with_context(|| format!("create data directory {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(path, permissions)
            .with_context(|| format!("tighten permissions on {}", path.display()))?;
    }
    Ok(())
}

/// The environment variable that sets how many minutes an agent session may
/// sit idle before the daemon ends it (ADR-123). `0` never ends one.
pub const IDLE_SESSION_ENV: &str = "REIN_IDLE_SESSION_MINUTES";

/// The idle-session timeout from [`IDLE_SESSION_ENV`]'s value.
///
/// Unset, empty or unreadable falls back to the default (with a warning for a
/// value that is not a whole number of minutes); `0` turns the timeout off.
pub fn idle_session_timeout(value: Option<&str>) -> Option<std::time::Duration> {
    let default = Some(crate::threads::DEFAULT_IDLE_SESSION_TIMEOUT);
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return default;
    };
    match value.parse::<u64>() {
        Ok(0) => None,
        Ok(minutes) => Some(std::time::Duration::from_secs(minutes.saturating_mul(60))),
        Err(_) => {
            tracing::warn!(
                value,
                "{IDLE_SESSION_ENV} is not a whole number of minutes; using the default"
            );
            default
        }
    }
}

/// The environment variable that sets how many minutes a running turn's
/// provider may stay silent before rein ends the turn (ADR-201). `0` turns the
/// watchdog off.
pub const TURN_STALL_ENV: &str = "REIN_TURN_STALL_MINUTES";

/// The request window from [`TURN_STALL_ENV`]'s value.
///
/// Unset, empty or unreadable falls back to the default (with a warning for a
/// value that is not a whole number of minutes); `0` turns the watchdog off.
pub fn stall_window(value: Option<&str>) -> Option<std::time::Duration> {
    let default = Some(crate::threads::DEFAULT_STALL_WINDOW);
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return default;
    };
    match value.parse::<u64>() {
        Ok(0) => None,
        Ok(minutes) => Some(std::time::Duration::from_secs(minutes.saturating_mul(60))),
        Err(_) => {
            tracing::warn!(
                value,
                "{TURN_STALL_ENV} is not a whole number of minutes; using the default"
            );
            default
        }
    }
}

/// Parses a listen address, accepting a bare port for convenience.
pub fn parse_addr(value: &str) -> Result<SocketAddr> {
    let value = value.trim();
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(port) = value.parse::<u16>() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    anyhow::bail!("invalid listen address {value:?}; expected HOST:PORT, e.g. 127.0.0.1:47800")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_session_timeout_reads_minutes_and_zero_turns_it_off() {
        let default = Some(crate::threads::DEFAULT_IDLE_SESSION_TIMEOUT);
        assert_eq!(idle_session_timeout(None), default);
        assert_eq!(idle_session_timeout(Some("  ")), default);
        assert_eq!(idle_session_timeout(Some("soon")), default);
        assert_eq!(idle_session_timeout(Some("0")), None);
        assert_eq!(
            idle_session_timeout(Some(" 30 ")),
            Some(std::time::Duration::from_secs(30 * 60))
        );
    }

    #[test]
    fn stall_window_reads_minutes_and_zero_turns_it_off() {
        let default = Some(crate::threads::DEFAULT_STALL_WINDOW);
        assert_eq!(default, Some(std::time::Duration::from_secs(15 * 60)));
        assert_eq!(stall_window(None), default);
        assert_eq!(stall_window(Some("  ")), default);
        assert_eq!(stall_window(Some("later")), default);
        assert_eq!(stall_window(Some("0")), None);
        assert_eq!(
            stall_window(Some(" 40 ")),
            Some(std::time::Duration::from_secs(40 * 60))
        );
    }

    #[test]
    fn parses_full_and_bare_ports() {
        assert_eq!(
            parse_addr("127.0.0.1:47800").unwrap(),
            "127.0.0.1:47800".parse().unwrap()
        );
        assert_eq!(
            parse_addr("47801").unwrap(),
            "127.0.0.1:47801".parse().unwrap()
        );
        assert!(parse_addr("not-an-address").is_err());
    }

    #[test]
    fn token_and_database_live_in_the_data_dir() {
        let config = Config::with_data_dir("/tmp/rein-test");
        assert_eq!(
            config.access_token_path(),
            PathBuf::from("/tmp/rein-test/access_token")
        );
        assert_eq!(
            config.event_db_path(),
            PathBuf::from("/tmp/rein-test/events.db")
        );
        assert_eq!(config.blob_dir(), PathBuf::from("/tmp/rein-test/blobs"));
        assert_eq!(
            config.attachments_dir(),
            PathBuf::from("/tmp/rein-test/attachments")
        );
    }

    #[test]
    fn default_bind_is_loopback() {
        let config = Config::default();
        assert!(config.bind.ip().is_loopback());
        assert_eq!(config.bind.port(), 47800);
    }

    #[test]
    fn network_access_defaults_off_on_a_separate_port() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::with_data_dir(dir.path());
        assert!(!config.network_access_enabled());
        assert_eq!(
            config.network_port,
            crate::network_access::DEFAULT_NETWORK_PORT
        );
        assert_ne!(config.network_port, config.bind.port());

        let config = Config {
            network_access: Some(true),
            ..Config::with_data_dir(dir.path())
        };
        assert!(config.network_access_enabled());
        assert!(
            crate::network_access::read_enabled(dir.path()),
            "a CLI/env override is written through for other processes"
        );
    }
}
