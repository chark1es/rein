//! Relay configuration loaded from environment and an optional TOML file.
//!
//! There is no compiled-in relay URL, issuer or secret (ADR-018, ADR-025):
//! everything is deployment configuration. Environment variables win over the
//! TOML file so a container can be configured without rebuilding an image.

use std::collections::BTreeSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// Deployment shape (ADR-018).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// One relay, one team, the operator supplies the IdP and the host.
    #[default]
    SelfHosted,
    /// Multi-tenant hosting. Requires HTTPS and a public URL.
    Hosted,
}

impl Mode {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "self_hosted" | "self-hosted" | "single_tenant" | "single-tenant" => {
                Ok(Self::SelfHosted)
            }
            "hosted" | "multi_tenant" | "multi-tenant" => Ok(Self::Hosted),
            other => Err(AppError::config(
                "invalid_mode",
                format!("unknown mode `{other}`"),
                Some("Use `self_hosted` or `hosted`.".to_string()),
            )),
        }
    }
}

/// One configured OIDC provider.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Stable id used in `/v1/auth/:provider/*` routes.
    pub id: String,
    /// Name shown on the login screen.
    pub display_name: String,
    /// Issuer URL, no trailing slash and no path prefix.
    pub issuer: String,
    /// OIDC client id.
    pub client_id: String,
    /// Client secret for confidential clients; omitted for public clients.
    pub client_secret: Option<String>,
    /// Scopes to request. `openid` and `offline_access` are added when absent.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Redirect URIs this deployment accepts for the provider.
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    /// Whether the deployment may use the device grant. Discovery still has
    /// the final say (quirk 15).
    #[serde(default = "default_true")]
    pub device_grant: bool,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("scopes", &self.scopes)
            .field("redirect_uris", &self.redirect_uris)
            .field("device_grant", &self.device_grant)
            .finish()
    }
}

impl ProviderConfig {
    /// The provider's discovery URL.
    pub fn discovery_url(&self) -> String {
        format!("{}/.well-known/openid-configuration", self.issuer)
    }

    /// Scopes normalised for an authorization request.
    ///
    /// OrbitID treats the application's scopes as an allowlist, so we request
    /// exactly what was configured and always include `openid`; `offline_access`
    /// is required for a refresh token and therefore requested by default
    /// (quirk 6).
    pub fn requested_scopes(&self) -> Vec<String> {
        let mut scopes: BTreeSet<String> = self.scopes.iter().cloned().collect();
        scopes.insert("openid".to_string());
        scopes.insert("offline_access".to_string());
        scopes.into_iter().collect()
    }

    /// The callback this relay serves for the provider at `relay_url`.
    pub fn relay_callback(&self, relay_url: &str) -> String {
        format!("{}/v1/auth/{}/callback", relay_url, self.id)
    }

    /// Whether `redirect_uri` is acceptable for this provider.
    ///
    /// Exact match, plus the relay callback under any of `relay_urls` (the
    /// public base URL and its aliases, [`Config::relay_urls`]). The login
    /// flow lives in the database, so a callback on either domain finishes it,
    /// but the identity provider must list each callback the relay is reached
    /// by. OrbitID's TS build matches exactly (quirk 19), so the deployment
    /// must register the apps' `rein://callback` and, when it serves the web
    /// UI, that origin's `/auth/callback`.
    ///
    /// An app redirect listed under the pre-rename `h4rn://` scheme also
    /// allows the same `rein://` redirect, and the reverse, so a provider
    /// configured for 1.x keeps working for 2.x apps (ADR-066). The identity
    /// provider's own client must still list the redirect the app sends.
    pub fn allows_redirect(&self, redirect_uri: &str, relay_urls: &[&str]) -> bool {
        let wanted = rein_protocol::legacy::with_current_scheme(redirect_uri);
        relay_urls
            .iter()
            .any(|url| redirect_uri == self.relay_callback(url))
            || self
                .redirect_uris
                .iter()
                .any(|uri| rein_protocol::legacy::with_current_scheme(uri) == wanted)
    }
}

/// The hosted web app's callback path under a relay URL (ADR-098).
pub const WEB_APP_CALLBACK: &str = "/app/auth/callback";

fn default_true() -> bool {
    true
}

/// Rate limits. Zero disables a limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RateLimits {
    /// General API requests per IP per minute.
    pub per_ip_per_minute: u32,
    /// Auth start/complete/poll requests per IP per minute.
    pub auth_per_minute: u32,
    /// Pairing creates and claims per IP per hour.
    pub pairing_per_hour: u32,
    /// Relay WebSocket upgrades per IP per minute.
    pub relay_connects_per_minute: u32,
    /// Failed pairing claims before a pairing is burned.
    pub pairing_attempts: u32,
    /// Short-code claim attempts per user and per IP per hour. The code is 40
    /// bits, so this is what makes guessing it impractical.
    pub pairing_code_per_hour: u32,
    /// Activity frames one computer's daemon may have turned into alerts per
    /// minute (`REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE`). Past it the relay
    /// keeps only each thread's latest state and sends those when the minute
    /// is up, so a flapping thread cannot flood the database or the phones.
    pub activity_per_minute: u32,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            per_ip_per_minute: 240,
            auth_per_minute: 30,
            pairing_per_hour: 60,
            relay_connects_per_minute: 120,
            pairing_attempts: 10,
            pairing_code_per_hour: 10,
            activity_per_minute: 120,
        }
    }
}

/// Runtime configuration.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Public base URL clients use to reach this relay, no trailing slash.
    /// Links the relay hands out (pairing QR codes) always name it.
    pub public_base_url: String,
    /// Further URLs that reach this same relay
    /// (`REIN_CONNECT_PUBLIC_BASE_URL_ALIASES`, comma-separated), such as the
    /// domain it had before a rename. A pairing made for one of them, and the
    /// relay's login callback under it, are accepted as this relay's own.
    pub public_base_url_aliases: Vec<String>,
    /// Listen address (`REIN_CONNECT_BIND`).
    pub bind: SocketAddr,
    /// Postgres URL.
    pub database_url: String,
    /// Most Postgres connections the relay holds
    /// (`REIN_CONNECT_DATABASE_MAX_CONNECTIONS`, 16 by default).
    pub database_max_connections: u32,
    /// How long one statement may run before Postgres cancels it
    /// (`REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS`, 30 by default, 0 for no
    /// limit). A stuck query then frees its connection instead of holding
    /// one of the pool's few for good. Migrations run without it.
    pub database_statement_timeout_secs: u64,
    /// Base64 or hex encoded 32-byte key-encryption key (ADR-016).
    pub kek: String,
    /// Base64 or hex encoded 32-byte Ed25519 seed for rein session tokens.
    /// Generated ephemerally in self-hosted mode when omitted.
    pub signing_key: Option<String>,
    /// Deployment shape.
    pub mode: Mode,
    /// Allowed browser origins for the REST API. Empty disables CORS.
    pub cors_origins: Vec<String>,
    /// Directory holding the built web UI. `None` disables static serving.
    pub web_dir: Option<PathBuf>,
    /// OIDC providers.
    pub providers: Vec<ProviderConfig>,
    /// Rate limits.
    pub rate_limits: RateLimits,
    /// rein access-token lifetime.
    pub session_ttl_secs: i64,
    /// rein refresh-token lifetime.
    pub refresh_ttl_secs: i64,
    /// Pairing lifetime. Five minutes per the product contract.
    pub pairing_ttl_secs: i64,
    /// Login-flow lifetime.
    pub auth_flow_ttl_secs: i64,
    /// Window in which a rotated refresh token may be retried and receive the
    /// same successor instead of revoking the family (ADR-011).
    pub refresh_grace_secs: i64,
    /// DPoP proof timestamp tolerance.
    pub dpop_max_skew_secs: i64,
    /// Allow plain HTTP issuers and public URLs. Only for local development.
    pub allow_insecure: bool,
    /// Trust `X-Forwarded-For` for rate limiting. Enable only behind a proxy
    /// that overwrites the header.
    pub trust_forwarded_for: bool,
    /// How many proxies in front of the relay append to `X-Forwarded-For`
    /// (`REIN_CONNECT_FORWARDED_FOR_HOPS`, 1 by default). With
    /// [`Config::trust_forwarded_for`] the relay reads the client address that
    /// many entries from the right: the entries further left are whatever
    /// the client sent. Behind a CDN and a reverse proxy this is 2.
    pub forwarded_for_hops: u32,
    /// Maximum relay frame payload accepted from a peer
    /// (`REIN_CONNECT_RELAY_MAX_FRAME_BYTES`). The WebSocket refuses a
    /// message larger than this payload's JSON encoding, and the relay refuses
    /// a decoded payload above it.
    pub relay_max_frame_bytes: usize,
    /// How many events one relay socket may have queued
    /// (`REIN_CONNECT_RELAY_QUEUE_DEPTH`).
    pub relay_queue_depth: usize,
    /// How many bytes of routed data one relay socket may have queued but not
    /// yet written (`REIN_CONNECT_RELAY_QUEUE_BYTES`, ADR-089). A session data
    /// frame that does not fit is dropped at once, never answered with a
    /// session-ending error; the Noise session layer retransmits it. Only a
    /// guest exchange's own request task may wait for room, and it then fails.
    pub relay_queue_bytes: usize,
    /// Firebase service-account JSON, inline or a path to a file
    /// (`REIN_CONNECT_FCM_SERVICE_ACCOUNT`). Missing disables push without
    /// pretending to send.
    pub fcm_service_account: Option<String>,
    /// OAuth2 token endpoint used to exchange the service assertion.
    pub fcm_token_url: String,
    /// Base URL for the FCM v1 API. Tests point this at a mock server.
    pub fcm_url: String,
    /// APNs signing key (`.p8` contents, or a path to the file)
    /// (`REIN_CONNECT_APNS_KEY`). Together with the key id and team id it
    /// enables iOS alerts; any of the three missing disables them.
    pub apns_key: Option<String>,
    /// Key id of [`Config::apns_key`] (`REIN_CONNECT_APNS_KEY_ID`).
    pub apns_key_id: Option<String>,
    /// Apple Developer team id that owns the key
    /// (`REIN_CONNECT_APNS_TEAM_ID`).
    pub apns_team_id: Option<String>,
    /// APNs topic for an iOS registration that names no app
    /// (`REIN_CONNECT_APNS_TOPIC`). Only h4rn 1.x phones register without
    /// one, so the default is the 1.x bundle id (ADR-066).
    pub apns_topic: String,
    /// Bundle ids an iOS registration may name; each is sent as that phone's
    /// APNs topic (`REIN_CONNECT_APNS_TOPICS`, comma-separated).
    /// [`Config::apns_topic`] is always allowed too.
    pub apns_topics: Vec<String>,
    /// Base URL for APNs. Tests point this at a mock server, and a development
    /// build must use the sandbox host.
    pub apns_url: String,
    /// How long to collect activity transitions before grouping them. Tests
    /// shorten this; the default is one second.
    pub push_group_window_ms: u64,
    /// How old a completed/failed transition may be and still alert.
    pub push_completion_max_age_secs: i64,
    /// Whether this relay runs the push outbox loop that sends alerts a
    /// provider turned away again (ADR-219). Always on for a relay; a test
    /// that drives the outbox itself turns it off.
    pub push_outbox_loop: bool,
    /// How long Connect waits for a relayed guest exchange's answer.
    ///
    /// A daemon that takes longer is answered with an unavailable error and
    /// the exchange is forgotten, so no waiter or half-arrived body survives.
    pub guest_answer_timeout_secs: u64,
    /// How often expired sign-in state is deleted
    /// (`REIN_CONNECT_RETENTION_SWEEP_SECS`, ADR-070). Zero turns the sweep
    /// off.
    pub retention_sweep_secs: u64,
    /// Days to keep audit-log rows (`REIN_CONNECT_AUDIT_RETENTION_DAYS`,
    /// 90 by default). Zero keeps them while the account exists.
    pub audit_retention_days: u64,
    /// Days to keep synced usage rows (`REIN_CONNECT_USAGE_RETENTION_DAYS`).
    /// Zero keeps them while the account exists.
    pub usage_retention_days: u64,
    /// Days to keep a removed (revoked) device, and a computer whose every
    /// device was removed, before the sweep deletes them
    /// (`REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS`, 30 by default). Zero
    /// keeps them while the account exists.
    pub revoked_device_retention_days: u64,
    /// Days a phone's push registration may go without being renewed before
    /// the sweep deletes it (`REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS`, 270 by
    /// default, when FCM itself expires an idle token). The app renews it
    /// every time it opens. Zero keeps them. Registrations of removed devices
    /// go on every sweep regardless.
    pub push_device_retention_days: u64,
    /// How often every live relay socket's sign-in is re-read
    /// (`REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS`, 300 by default). A socket
    /// whose session was revoked or ran out is closed. Zero turns it off.
    pub relay_credential_recheck_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            public_base_url: String::new(),
            public_base_url_aliases: Vec::new(),
            bind: crate::default_addr(),
            database_url: String::new(),
            database_max_connections: 16,
            database_statement_timeout_secs: 30,
            kek: String::new(),
            signing_key: None,
            mode: Mode::SelfHosted,
            cors_origins: Vec::new(),
            web_dir: None,
            providers: Vec::new(),
            rate_limits: RateLimits::default(),
            session_ttl_secs: 600,
            refresh_ttl_secs: 30 * 24 * 60 * 60,
            pairing_ttl_secs: 300,
            auth_flow_ttl_secs: 600,
            refresh_grace_secs: 30,
            dpop_max_skew_secs: crate::dpop::DEFAULT_SKEW_SECS,
            allow_insecure: false,
            trust_forwarded_for: false,
            forwarded_for_hops: 1,
            relay_max_frame_bytes: 8 * 1024 * 1024,
            relay_queue_depth: 1024,
            relay_queue_bytes: 4 * 1024 * 1024,
            fcm_service_account: None,
            fcm_token_url: "https://oauth2.googleapis.com/token".to_string(),
            fcm_url: "https://fcm.googleapis.com".to_string(),
            apns_key: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: LEGACY_APNS_TOPIC.to_string(),
            apns_topics: vec![APNS_TOPIC.to_string(), LEGACY_APNS_TOPIC.to_string()],
            apns_url: "https://api.push.apple.com".to_string(),
            push_group_window_ms: 1_000,
            push_completion_max_age_secs: 120,
            push_outbox_loop: true,
            guest_answer_timeout_secs: 120,
            retention_sweep_secs: 3600,
            audit_retention_days: 90,
            usage_retention_days: 0,
            revoked_device_retention_days: 30,
            push_device_retention_days: 270,
            relay_credential_recheck_secs: 300,
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("public_base_url", &self.public_base_url)
            .field("public_base_url_aliases", &self.public_base_url_aliases)
            .field("bind", &self.bind)
            .field("database_url", &"<redacted>")
            .field("kek", &"<redacted>")
            .field(
                "signing_key",
                &self.signing_key.as_ref().map(|_| "<redacted>"),
            )
            .field("mode", &self.mode)
            .field("cors_origins", &self.cors_origins)
            .field("web_dir", &self.web_dir)
            .field("providers", &self.providers)
            .field("rate_limits", &self.rate_limits)
            .field("session_ttl_secs", &self.session_ttl_secs)
            .field("refresh_ttl_secs", &self.refresh_ttl_secs)
            .field("pairing_ttl_secs", &self.pairing_ttl_secs)
            .field("allow_insecure", &self.allow_insecure)
            .field(
                "fcm_service_account",
                &self.fcm_service_account.as_ref().map(|_| "<redacted>"),
            )
            .field("fcm_token_url", &self.fcm_token_url)
            .field("fcm_url", &self.fcm_url)
            .field("apns_key", &self.apns_key.as_ref().map(|_| "<redacted>"))
            .field("apns_key_id", &self.apns_key_id)
            .field("apns_team_id", &self.apns_team_id)
            .field("apns_topic", &self.apns_topic)
            .field("apns_topics", &self.apns_topics)
            .field("apns_url", &self.apns_url)
            .field("relay_max_frame_bytes", &self.relay_max_frame_bytes)
            .field("relay_queue_depth", &self.relay_queue_depth)
            .field("relay_queue_bytes", &self.relay_queue_bytes)
            .field("guest_answer_timeout_secs", &self.guest_answer_timeout_secs)
            .field("retention_sweep_secs", &self.retention_sweep_secs)
            .field("audit_retention_days", &self.audit_retention_days)
            .field("usage_retention_days", &self.usage_retention_days)
            .field(
                "revoked_device_retention_days",
                &self.revoked_device_retention_days,
            )
            .field(
                "push_device_retention_days",
                &self.push_device_retention_days,
            )
            .field(
                "relay_credential_recheck_secs",
                &self.relay_credential_recheck_secs,
            )
            .finish()
    }
}

/// The working-directory config file name before the rename (ADR-066).
const LEGACY_CONFIG_FILE: &str = "h4rn-connect.toml";

/// The rein iPhone app's bundle id, and so its APNs topic.
pub const APNS_TOPIC: &str = "dev.spwnd.rein";

/// h4rn 1.x's iPhone app bundle id (ADR-066). Its registrations name no app,
/// so they are sent under [`Config::apns_topic`], which defaults to this.
pub const LEGACY_APNS_TOPIC: &str = "dev.h4rn.app";

/// The APNs topic for one iOS registration: the bundle id it named when that
/// is allowed, `default` when it named none, and `None` for any other app.
pub fn apns_topic_for(default: &str, allowed: &[String], bundle: Option<&str>) -> Option<String> {
    match bundle.map(str::trim).filter(|bundle| !bundle.is_empty()) {
        None => Some(default.to_string()),
        Some(bundle) if bundle == default || allowed.iter().any(|topic| topic == bundle) => {
            Some(bundle.to_string())
        }
        Some(_) => None,
    }
}

impl Config {
    /// The APNs topic an iOS registration naming `bundle` is sent under, or
    /// `None` when this relay does not serve that app.
    pub fn apns_topic_for(&self, bundle: Option<&str>) -> Option<String> {
        apns_topic_for(&self.apns_topic, &self.apns_topics, bundle)
    }

    /// Loads configuration from an explicit TOML path, `REIN_CONNECT_CONFIG`,
    /// `./rein-connect.toml` when present, and environment overrides.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = explicit
            .map(Path::to_path_buf)
            .or_else(|| rein_protocol::legacy::env_var_os("REIN_CONNECT_CONFIG").map(PathBuf::from))
            .or_else(|| {
                // A 1.x deployment's file keeps working until it is renamed.
                [
                    PathBuf::from("rein-connect.toml"),
                    PathBuf::from(LEGACY_CONFIG_FILE),
                ]
                .into_iter()
                .find(|candidate| candidate.is_file())
            });

        let mut config = match path {
            Some(path) => {
                let text = std::fs::read_to_string(&path).map_err(|err| {
                    AppError::config(
                        "config_unreadable",
                        format!("could not read {}: {err}", path.display()),
                        Some("Set REIN_CONNECT_CONFIG to a readable TOML file.".to_string()),
                    )
                })?;
                toml::from_str(&text).map_err(|err| {
                    AppError::config(
                        "config_invalid",
                        format!("{} is not valid configuration: {err}", path.display()),
                        None,
                    )
                })?
            }
            None => Self::default(),
        };

        config.apply_env()?;
        config.normalise()?;
        Ok(config)
    }

    fn apply_env(&mut self) -> Result<()> {
        if let Some(value) = env("REIN_CONNECT_PUBLIC_BASE_URL") {
            self.public_base_url = value;
        }
        if let Some(value) = env("REIN_CONNECT_PUBLIC_BASE_URL_ALIASES") {
            self.public_base_url_aliases = split_list(&value);
        }
        if let Some(value) = env("REIN_CONNECT_BIND") {
            self.bind = value.parse().map_err(|_| {
                AppError::config("invalid_bind", format!("`{value}` is not an address"), None)
            })?;
        }
        if let Some(value) = env("REIN_CONNECT_DATABASE_URL").or_else(|| env("DATABASE_URL")) {
            self.database_url = value;
        }
        if let Some(value) = env("REIN_CONNECT_DATABASE_MAX_CONNECTIONS") {
            self.database_max_connections =
                parse_u64("REIN_CONNECT_DATABASE_MAX_CONNECTIONS", &value)?.clamp(1, 1_000) as u32;
        }
        if let Some(value) = env("REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS") {
            self.database_statement_timeout_secs =
                parse_u64("REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_KEK") {
            self.kek = value;
        }
        if let Some(value) = env("REIN_CONNECT_SIGNING_KEY") {
            self.signing_key = Some(value);
        }
        if let Some(value) = env("REIN_CONNECT_MODE") {
            self.mode = Mode::parse(&value)?;
        }
        if let Some(value) = env("REIN_CONNECT_CORS_ORIGINS") {
            self.cors_origins = split_list(&value);
        }
        if let Some(value) = env("REIN_CONNECT_WEB_DIR") {
            self.web_dir = (!value.trim().is_empty()).then(|| PathBuf::from(value));
        }
        if let Some(value) = env("REIN_CONNECT_ALLOW_INSECURE") {
            self.allow_insecure = parse_bool(&value)?;
        }
        if let Some(value) = env("REIN_CONNECT_TRUST_FORWARDED_FOR") {
            self.trust_forwarded_for = parse_bool(&value)?;
        }
        if let Some(value) = env("REIN_CONNECT_FORWARDED_FOR_HOPS") {
            self.forwarded_for_hops = parse_u32("REIN_CONNECT_FORWARDED_FOR_HOPS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_SESSION_TTL_SECS") {
            self.session_ttl_secs = parse_i64("REIN_CONNECT_SESSION_TTL_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_REFRESH_TTL_SECS") {
            self.refresh_ttl_secs = parse_i64("REIN_CONNECT_REFRESH_TTL_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_PAIRING_TTL_SECS") {
            self.pairing_ttl_secs = parse_i64("REIN_CONNECT_PAIRING_TTL_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_REFRESH_GRACE_SECS") {
            self.refresh_grace_secs = parse_i64("REIN_CONNECT_REFRESH_GRACE_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_OIDC_PROVIDERS") {
            self.providers = serde_json::from_str(&value).map_err(|err| {
                AppError::config(
                    "invalid_providers",
                    format!("REIN_CONNECT_OIDC_PROVIDERS is not valid JSON: {err}"),
                    Some(
                        "Provide a JSON array of {id, display_name, issuer, client_id, ...}."
                            .to_string(),
                    ),
                )
            })?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_PER_IP_PER_MINUTE") {
            self.rate_limits.per_ip_per_minute =
                parse_u32("REIN_CONNECT_RATE_PER_IP_PER_MINUTE", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_AUTH_PER_MINUTE") {
            self.rate_limits.auth_per_minute =
                parse_u32("REIN_CONNECT_RATE_AUTH_PER_MINUTE", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_PAIRING_PER_HOUR") {
            self.rate_limits.pairing_per_hour =
                parse_u32("REIN_CONNECT_RATE_PAIRING_PER_HOUR", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_RELAY_CONNECTS_PER_MINUTE") {
            self.rate_limits.relay_connects_per_minute =
                parse_u32("REIN_CONNECT_RATE_RELAY_CONNECTS_PER_MINUTE", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_PAIRING_CODE_PER_HOUR") {
            self.rate_limits.pairing_code_per_hour =
                parse_u32("REIN_CONNECT_RATE_PAIRING_CODE_PER_HOUR", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE") {
            self.rate_limits.activity_per_minute =
                parse_u32("REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_PAIRING_ATTEMPTS") {
            self.rate_limits.pairing_attempts = parse_u32("REIN_CONNECT_PAIRING_ATTEMPTS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_FCM_SERVICE_ACCOUNT") {
            self.fcm_service_account = Some(value);
        }
        if let Some(value) = env("REIN_CONNECT_FCM_TOKEN_URL") {
            self.fcm_token_url = value;
        }
        if let Some(value) = env("REIN_CONNECT_FCM_URL") {
            self.fcm_url = value;
        }
        if let Some(value) = env("REIN_CONNECT_APNS_KEY") {
            self.apns_key = Some(value);
        }
        if let Some(value) = env("REIN_CONNECT_APNS_KEY_ID") {
            self.apns_key_id = Some(value);
        }
        if let Some(value) = env("REIN_CONNECT_APNS_TEAM_ID") {
            self.apns_team_id = Some(value);
        }
        if let Some(value) = env("REIN_CONNECT_APNS_TOPIC") {
            self.apns_topic = value;
        }
        if let Some(value) = env("REIN_CONNECT_APNS_TOPICS") {
            self.apns_topics = split_list(&value);
        }
        if let Some(value) = env("REIN_CONNECT_APNS_URL") {
            self.apns_url = value;
        }
        if let Some(value) = env("REIN_CONNECT_PUSH_GROUP_WINDOW_MS") {
            self.push_group_window_ms = value.parse().map_err(|_| {
                AppError::config(
                    "invalid_number",
                    "REIN_CONNECT_PUSH_GROUP_WINDOW_MS is not a number",
                    None,
                )
            })?;
        }
        if let Some(value) = env("REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS") {
            self.push_completion_max_age_secs = value.parse().map_err(|_| {
                AppError::config(
                    "invalid_number",
                    "REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS is not a number",
                    None,
                )
            })?;
        }
        if let Some(value) = env("REIN_CONNECT_GUEST_ANSWER_TIMEOUT_SECS") {
            self.guest_answer_timeout_secs =
                parse_u64("REIN_CONNECT_GUEST_ANSWER_TIMEOUT_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RELAY_MAX_FRAME_BYTES") {
            self.relay_max_frame_bytes = parse_usize("REIN_CONNECT_RELAY_MAX_FRAME_BYTES", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RELAY_QUEUE_DEPTH") {
            self.relay_queue_depth = parse_usize("REIN_CONNECT_RELAY_QUEUE_DEPTH", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RELAY_QUEUE_BYTES") {
            self.relay_queue_bytes = parse_usize("REIN_CONNECT_RELAY_QUEUE_BYTES", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RETENTION_SWEEP_SECS") {
            self.retention_sweep_secs = parse_u64("REIN_CONNECT_RETENTION_SWEEP_SECS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_AUDIT_RETENTION_DAYS") {
            self.audit_retention_days = parse_u64("REIN_CONNECT_AUDIT_RETENTION_DAYS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_USAGE_RETENTION_DAYS") {
            self.usage_retention_days = parse_u64("REIN_CONNECT_USAGE_RETENTION_DAYS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS") {
            self.revoked_device_retention_days =
                parse_u64("REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS") {
            self.push_device_retention_days =
                parse_u64("REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS", &value)?;
        }
        if let Some(value) = env("REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS") {
            self.relay_credential_recheck_secs =
                parse_u64("REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS", &value)?;
        }
        Ok(())
    }

    /// Validates and normalises the configuration. Called by [`Config::load`];
    /// public so tests and embedders can validate a programmatic config.
    pub fn normalise(&mut self) -> Result<()> {
        self.public_base_url = self
            .public_base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        if self.public_base_url.is_empty() {
            return Err(AppError::config(
                "missing_public_base_url",
                "public_base_url is required",
                Some("Set REIN_CONNECT_PUBLIC_BASE_URL to the URL clients use.".to_string()),
            ));
        }
        let base = url::Url::parse(&self.public_base_url).map_err(|_| {
            AppError::config(
                "invalid_public_base_url",
                "public_base_url is not a URL",
                None,
            )
        })?;
        if self.mode == Mode::Hosted && !self.allow_insecure && base.scheme() != "https" {
            return Err(AppError::config(
                "https_required",
                "hosted mode requires an https public_base_url",
                Some(
                    "Terminate TLS in front of rein-connect, or set allow_insecure for local dev."
                        .to_string(),
                ),
            ));
        }
        self.normalise_aliases(&base)?;
        if self.database_url.trim().is_empty() {
            return Err(AppError::config(
                "missing_database_url",
                "database_url is required",
                Some("Set REIN_CONNECT_DATABASE_URL or DATABASE_URL.".to_string()),
            ));
        }
        if self.kek.trim().is_empty() {
            return Err(AppError::config(
                "missing_kek",
                "kek is required",
                Some("Set REIN_CONNECT_KEK to a 32-byte key, base64 or hex.".to_string()),
            ));
        }
        if self.signing_key.is_none() {
            if self.mode == Mode::Hosted {
                return Err(AppError::config(
                    "missing_signing_key",
                    "signing_key is required in hosted mode",
                    Some("Set REIN_CONNECT_SIGNING_KEY so sessions survive a restart.".to_string()),
                ));
            }
            tracing::warn!(
                "REIN_CONNECT_SIGNING_KEY is unset; generating an ephemeral key (sessions end on restart)"
            );
            self.signing_key = Some(crate::crypto::random_b64(32));
        }
        if self.pairing_ttl_secs <= 0 || self.pairing_ttl_secs > 3600 {
            return Err(AppError::config(
                "invalid_pairing_ttl",
                "pairing_ttl_secs must be between 1 and 3600",
                Some("The product contract is 300 seconds.".to_string()),
            ));
        }

        let mut seen = BTreeSet::new();
        for provider in &mut self.providers {
            provider.id = provider.id.trim().to_ascii_lowercase();
            if provider.id.is_empty()
                || !provider
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err(AppError::config(
                    "invalid_provider_id",
                    "provider id must be lowercase letters, digits or `-`",
                    None,
                ));
            }
            if !seen.insert(provider.id.clone()) {
                return Err(AppError::config(
                    "duplicate_provider",
                    format!("provider `{}` is configured twice", provider.id),
                    None,
                ));
            }
            provider.issuer = provider.issuer.trim().trim_end_matches('/').to_string();
            let issuer = url::Url::parse(&provider.issuer).map_err(|_| {
                AppError::config(
                    "invalid_issuer",
                    format!("provider `{}` has an invalid issuer", provider.id),
                    None,
                )
            })?;
            // Quirk 2 and 3: OrbitID's issuer is root-mounted with no trailing
            // slash, and its TS discovery only answers at the root path.
            if issuer.path() != "/" && !issuer.path().is_empty() {
                return Err(AppError::config(
                    "issuer_path_prefix",
                    format!(
                        "provider `{}` issuer has a path prefix ({})",
                        provider.id,
                        issuer.path()
                    ),
                    Some(
                        "Mount the provider at the root; OrbitID discovery does not resolve a prefixed issuer."
                            .to_string(),
                    ),
                ));
            }
            if !self.allow_insecure && issuer.scheme() != "https" {
                return Err(AppError::config(
                    "insecure_issuer",
                    format!("provider `{}` issuer must use https", provider.id),
                    Some("Set allow_insecure for local development only.".to_string()),
                ));
            }
            if provider.client_id.trim().is_empty() {
                return Err(AppError::config(
                    "missing_client_id",
                    format!("provider `{}` has no client_id", provider.id),
                    None,
                ));
            }
            if provider.client_secret.as_deref() == Some("") {
                provider.client_secret = None;
            }
            provider.scopes = provider.requested_scopes();
        }

        Ok(())
    }

    /// Validates the aliases like the base URL. Each must also use the base
    /// URL's scheme, because the relay decides cookie security from that one
    /// scheme. Duplicates and the base URL itself are dropped.
    fn normalise_aliases(&mut self, base: &url::Url) -> Result<()> {
        let mut aliases: Vec<String> = Vec::new();
        for alias in std::mem::take(&mut self.public_base_url_aliases) {
            let alias = alias.trim().trim_end_matches('/').to_string();
            if alias.is_empty() {
                continue;
            }
            let parsed = url::Url::parse(&alias)
                .ok()
                .filter(|parsed| parsed.has_host())
                .ok_or_else(|| {
                    AppError::config(
                        "invalid_public_base_url_alias",
                        format!("public_base_url alias `{alias}` is not a URL"),
                        None,
                    )
                })?;
            if parsed.scheme() != base.scheme() {
                return Err(AppError::config(
                    "public_base_url_alias_scheme",
                    format!(
                        "public_base_url alias `{alias}` must use {}, like public_base_url",
                        base.scheme()
                    ),
                    Some(
                        "Serve every domain of the relay the same way, all https or (local dev) all http."
                            .to_string(),
                    ),
                ));
            }
            if alias != self.public_base_url && !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        self.public_base_url_aliases = aliases;
        Ok(())
    }

    /// Every URL this relay is reached by: the public base URL first, then its
    /// aliases, without a trailing slash. Trimmed here as well as in
    /// [`Config::normalise`], so a config built in code without it still
    /// matches.
    pub fn relay_urls(&self) -> Vec<&str> {
        std::iter::once(self.public_base_url.as_str())
            .chain(self.public_base_url_aliases.iter().map(String::as_str))
            .map(|url| url.trim().trim_end_matches('/'))
            .filter(|url| !url.is_empty())
            .collect()
    }

    /// Whether `redirect_uri` is the hosted web app's sign-in callback on one
    /// of this relay's own URLs: exactly `<relay url>/app/auth/callback`, and
    /// only while the web directory holds the app (ADR-098). The identity
    /// provider must still list it; this only spares operators repeating it
    /// in `redirect_uris`.
    pub fn is_web_app_callback(&self, redirect_uri: &str) -> bool {
        let Some(dir) = &self.web_dir else {
            return false;
        };
        let matches = self.relay_urls().iter().any(|url| {
            redirect_uri
                .strip_prefix(url)
                .is_some_and(|rest| rest == WEB_APP_CALLBACK)
        });
        matches && crate::web::serves_app(dir)
    }

    /// Whether `url` names this relay (the base URL or an alias). A trailing
    /// slash is ignored.
    pub fn is_relay_url(&self, url: &str) -> bool {
        let url = url.trim().trim_end_matches('/');
        self.relay_urls().contains(&url)
    }

    /// Access-token lifetime.
    pub fn session_ttl(&self) -> Duration {
        Duration::from_secs(self.session_ttl_secs.max(1) as u64)
    }

    /// Refresh-token lifetime.
    pub fn refresh_ttl(&self) -> Duration {
        Duration::from_secs(self.refresh_ttl_secs.max(1) as u64)
    }

    /// Pairing lifetime.
    pub fn pairing_ttl(&self) -> Duration {
        Duration::from_secs(self.pairing_ttl_secs.max(1) as u64)
    }

    /// Login-flow lifetime.
    pub fn auth_flow_ttl(&self) -> Duration {
        Duration::from_secs(self.auth_flow_ttl_secs.max(1) as u64)
    }

    /// Finds a provider by id.
    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|provider| provider.id == id)
    }
}

/// A `REIN_CONNECT_*` setting, falling back to its pre-rename `H4RN_CONNECT_*`
/// name so an existing deployment keeps its configuration (ADR-066).
fn env(name: &str) -> Option<String> {
    rein_protocol::legacy::env_var(name).filter(|value| !value.is_empty())
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_bool(value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(AppError::config(
            "invalid_boolean",
            format!("`{value}` is not a boolean"),
            None,
        )),
    }
}

fn parse_i64(name: &str, value: &str) -> Result<i64> {
    value
        .parse()
        .map_err(|_| AppError::config("invalid_number", format!("{name} is not a number"), None))
}

fn parse_usize(name: &str, value: &str) -> Result<usize> {
    value.parse().map_err(|_| {
        AppError::config(
            "invalid_number",
            format!("{name} is not a non-negative integer"),
            None,
        )
    })
}

fn parse_u64(name: &str, value: &str) -> Result<u64> {
    value.parse().map_err(|_| {
        AppError::config(
            "invalid_number",
            format!("{name} is not a non-negative integer"),
            None,
        )
    })
}

fn parse_u32(name: &str, value: &str) -> Result<u32> {
    value.parse().map_err(|_| {
        AppError::config(
            "invalid_number",
            format!("{name} is not a non-negative integer"),
            None,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Config {
        Config {
            public_base_url: "http://localhost:8787".to_string(),
            database_url: "postgres://localhost/rein".to_string(),
            kek: crate::crypto::random_b64(32),
            signing_key: Some(crate::crypto::random_b64(32)),
            allow_insecure: true,
            ..Config::default()
        }
    }

    #[test]
    fn the_documented_completion_age_variable_is_read() {
        // SAFETY: this is the only test that touches this variable, and no
        // other test reads it.
        unsafe {
            std::env::set_var("REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS", "45");
        }
        let mut config = base();
        let applied = config.apply_env();
        unsafe {
            std::env::remove_var("REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS");
        }
        applied.expect("apply env");
        assert_eq!(config.push_completion_max_age_secs, 45);
    }

    #[test]
    fn retention_variables_are_read() {
        // SAFETY: this is the only test that touches these variables, and no
        // other test reads them.
        unsafe {
            std::env::set_var("REIN_CONNECT_RETENTION_SWEEP_SECS", "0");
            std::env::set_var("REIN_CONNECT_DATABASE_MAX_CONNECTIONS", "40");
            std::env::set_var("REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS", "0");
            std::env::set_var("REIN_CONNECT_AUDIT_RETENTION_DAYS", "0");
            std::env::set_var("REIN_CONNECT_USAGE_RETENTION_DAYS", "400");
            std::env::set_var("REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS", "7");
            std::env::set_var("REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS", "0");
            std::env::set_var("REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS", "60");
            std::env::set_var("REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE", "30");
        }
        let mut config = base();
        let applied = config.apply_env();
        unsafe {
            std::env::remove_var("REIN_CONNECT_RETENTION_SWEEP_SECS");
            std::env::remove_var("REIN_CONNECT_DATABASE_MAX_CONNECTIONS");
            std::env::remove_var("REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS");
            std::env::remove_var("REIN_CONNECT_AUDIT_RETENTION_DAYS");
            std::env::remove_var("REIN_CONNECT_USAGE_RETENTION_DAYS");
            std::env::remove_var("REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS");
            std::env::remove_var("REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS");
            std::env::remove_var("REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS");
            std::env::remove_var("REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE");
        }
        applied.expect("apply env");
        assert_eq!(config.retention_sweep_secs, 0);
        assert_eq!(config.database_max_connections, 40);
        assert_eq!(config.database_statement_timeout_secs, 0);
        // Zero still keeps the audit log for good.
        assert_eq!(config.audit_retention_days, 0);
        assert_eq!(config.usage_retention_days, 400);
        assert_eq!(config.revoked_device_retention_days, 7);
        assert_eq!(config.push_device_retention_days, 0);
        assert_eq!(config.relay_credential_recheck_secs, 60);
        assert_eq!(config.rate_limits.activity_per_minute, 30);
        let defaults = Config::default();
        assert_eq!(defaults.revoked_device_retention_days, 30);
        assert_eq!(defaults.push_device_retention_days, 270);
        assert_eq!(defaults.relay_credential_recheck_secs, 300);
        assert_eq!(defaults.rate_limits.activity_per_minute, 120);
    }

    #[test]
    fn relay_queue_and_frame_limits_come_from_the_environment() {
        let defaults = Config::default();
        assert_eq!(defaults.relay_queue_bytes, 4 * 1024 * 1024);
        assert_eq!(defaults.relay_queue_depth, 1024);
        // SAFETY: this is the only test that touches these variables.
        unsafe {
            std::env::set_var("REIN_CONNECT_RELAY_QUEUE_BYTES", "131072");
            std::env::set_var("REIN_CONNECT_RELAY_QUEUE_DEPTH", "32");
            std::env::set_var("REIN_CONNECT_RELAY_MAX_FRAME_BYTES", "65536");
        }
        let mut config = base();
        let applied = config.apply_env();
        unsafe {
            std::env::remove_var("REIN_CONNECT_RELAY_QUEUE_BYTES");
            std::env::remove_var("REIN_CONNECT_RELAY_QUEUE_DEPTH");
            std::env::remove_var("REIN_CONNECT_RELAY_MAX_FRAME_BYTES");
        }
        applied.expect("apply env");
        assert_eq!(config.relay_queue_bytes, 131_072);
        assert_eq!(config.relay_queue_depth, 32);
        assert_eq!(config.relay_max_frame_bytes, 65_536);
    }

    #[test]
    fn a_1x_deployment_s_variables_still_configure_the_relay() {
        // SAFETY: this is the only test that touches these variables.
        unsafe {
            std::env::set_var("H4RN_CONNECT_GUEST_ANSWER_TIMEOUT_SECS", "77");
            std::env::set_var("H4RN_CONNECT_PAIRING_ATTEMPTS", "3");
            std::env::set_var("REIN_CONNECT_PAIRING_ATTEMPTS", "4");
        }
        let mut config = base();
        let applied = config.apply_env();
        unsafe {
            std::env::remove_var("H4RN_CONNECT_GUEST_ANSWER_TIMEOUT_SECS");
            std::env::remove_var("H4RN_CONNECT_PAIRING_ATTEMPTS");
            std::env::remove_var("REIN_CONNECT_PAIRING_ATTEMPTS");
        }
        applied.expect("apply env");
        assert_eq!(config.guest_answer_timeout_secs, 77);
        // The new name wins when both are set.
        assert_eq!(config.rate_limits.pairing_attempts, 4);
    }

    #[test]
    fn an_empty_database_url_from_compose_falls_back_to_database_url() {
        // deploy/*.compose.yml renders REIN_CONNECT_DATABASE_URL only for an
        // h4rn deployment and leaves it empty otherwise (ADR-066).
        // SAFETY: this is the only test that touches these variables.
        unsafe {
            std::env::set_var("REIN_CONNECT_DATABASE_URL", "");
            std::env::set_var("DATABASE_URL", "postgres://rein:pw@postgres:5432/rein");
        }
        let mut config = base();
        let applied = config.apply_env();
        unsafe {
            std::env::set_var(
                "REIN_CONNECT_DATABASE_URL",
                "postgres://h4rn:pw@postgres:5432/h4rn",
            );
        }
        let mut legacy = base();
        let applied_legacy = legacy.apply_env();
        unsafe {
            std::env::remove_var("REIN_CONNECT_DATABASE_URL");
            std::env::remove_var("DATABASE_URL");
        }
        applied.expect("apply env");
        applied_legacy.expect("apply env");
        assert_eq!(config.database_url, "postgres://rein:pw@postgres:5432/rein");
        assert_eq!(legacy.database_url, "postgres://h4rn:pw@postgres:5432/h4rn");
    }

    #[test]
    fn normalises_public_url_and_issuer() {
        let mut config = base();
        config.public_base_url = "http://localhost:8787/".to_string();
        config.providers = vec![ProviderConfig {
            id: "OrbitID".to_string(),
            display_name: "OrbitID".to_string(),
            issuer: "http://localhost:4000/".to_string(),
            client_id: "oa_x".to_string(),
            client_secret: None,
            scopes: vec!["profile".to_string()],
            redirect_uris: vec!["rein://callback".to_string()],
            device_grant: true,
        }];
        config.normalise().unwrap();
        assert_eq!(config.public_base_url, "http://localhost:8787");
        assert_eq!(config.providers[0].id, "orbitid");
        assert_eq!(config.providers[0].issuer, "http://localhost:4000");
        assert!(config.providers[0].scopes.contains(&"openid".to_string()));
        assert!(
            config.providers[0]
                .scopes
                .contains(&"offline_access".to_string())
        );
    }

    #[test]
    fn rejects_prefixed_issuer() {
        let mut config = base();
        config.providers = vec![ProviderConfig {
            id: "orbitid".to_string(),
            display_name: "OrbitID".to_string(),
            issuer: "http://localhost:4000/auth".to_string(),
            client_id: "oa_x".to_string(),
            client_secret: None,
            scopes: Vec::new(),
            redirect_uris: Vec::new(),
            device_grant: true,
        }];
        let error = config.normalise().unwrap_err();
        assert_eq!(error.body().code, "issuer_path_prefix");
    }

    #[test]
    fn hosted_mode_requires_https() {
        let mut config = base();
        config.mode = Mode::Hosted;
        config.allow_insecure = false;
        let error = config.normalise().unwrap_err();
        assert_eq!(error.body().code, "https_required");
    }

    #[test]
    fn redirect_allowlist_includes_relay_callback() {
        let provider = ProviderConfig {
            id: "orbitid".to_string(),
            display_name: "OrbitID".to_string(),
            issuer: "https://auth.example.com".to_string(),
            client_id: "oa_x".to_string(),
            client_secret: None,
            scopes: Vec::new(),
            redirect_uris: vec!["rein://callback".to_string()],
            device_grant: true,
        };
        let relay = ["https://connect.example.com"];
        assert!(provider.allows_redirect("rein://callback", &relay));
        assert!(provider.allows_redirect(
            "https://connect.example.com/v1/auth/orbitid/callback",
            &relay
        ));
        assert!(!provider.allows_redirect("https://evil.test/cb", &relay));
    }

    #[test]
    fn the_relay_callback_is_allowed_on_every_domain_of_the_relay() {
        let provider = ProviderConfig {
            id: "orbitid".to_string(),
            display_name: "OrbitID".to_string(),
            issuer: "https://auth.example.com".to_string(),
            client_id: "oa_x".to_string(),
            client_secret: None,
            scopes: Vec::new(),
            redirect_uris: Vec::new(),
            device_grant: true,
        };
        let mut config = base();
        config.public_base_url = "https://rein.example".to_string();
        config.public_base_url_aliases = vec!["https://h4rn.example/".to_string()];
        config.normalise().unwrap();
        let relay = config.relay_urls();
        assert!(provider.allows_redirect("https://rein.example/v1/auth/orbitid/callback", &relay));
        assert!(provider.allows_redirect("https://h4rn.example/v1/auth/orbitid/callback", &relay));
        assert!(
            !provider.allows_redirect("https://other.example/v1/auth/orbitid/callback", &relay)
        );
    }

    #[test]
    fn the_hosted_app_callback_is_allowed_only_on_the_relay_while_it_serves_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = base();
        config.public_base_url = "https://rein.example".to_string();
        config.public_base_url_aliases = vec!["https://h4rn.example/".to_string()];
        config.normalise().unwrap();

        // No web directory: nothing new is accepted.
        assert!(!config.is_web_app_callback("https://rein.example/app/auth/callback"));

        // A web directory without the app: still nothing.
        config.web_dir = Some(dir.path().to_path_buf());
        assert!(!config.is_web_app_callback("https://rein.example/app/auth/callback"));

        std::fs::create_dir_all(dir.path().join("app")).unwrap();
        std::fs::write(dir.path().join("app/index.html"), "app").unwrap();
        assert!(config.is_web_app_callback("https://rein.example/app/auth/callback"));
        assert!(config.is_web_app_callback("https://h4rn.example/app/auth/callback"));
        for refused in [
            "https://other.example/app/auth/callback",
            "https://rein.example.evil.test/app/auth/callback",
            "https://rein.example/app/auth/callback/",
            "https://rein.example/app/auth/callback?next=x",
            "https://rein.example/app/auth/callback#x",
            "https://rein.example/demo/auth/callback",
            "https://rein.example/auth/callback",
            "http://rein.example/app/auth/callback",
            "https://rein.example//app/auth/callback",
        ] {
            assert!(!config.is_web_app_callback(refused), "{refused}");
        }
    }

    #[test]
    fn aliases_are_normalised_and_validated_like_the_base_url() {
        let mut config = base();
        config.public_base_url = "https://rein.example/".to_string();
        config.public_base_url_aliases = vec![
            " https://h4rn.example/ ".to_string(),
            "https://h4rn.example".to_string(),
            "https://rein.example".to_string(),
            String::new(),
        ];
        config.normalise().unwrap();
        assert_eq!(config.public_base_url_aliases, vec!["https://h4rn.example"]);
        assert_eq!(
            config.relay_urls(),
            vec!["https://rein.example", "https://h4rn.example"]
        );
        assert!(config.is_relay_url("https://h4rn.example/"));
        assert!(config.is_relay_url("https://rein.example"));
        assert!(!config.is_relay_url("https://other.example"));
        assert!(!config.is_relay_url("http://h4rn.example"));

        let mut config = base();
        config.public_base_url_aliases = vec!["not a url".to_string()];
        let error = config.normalise().unwrap_err();
        assert_eq!(error.body().code, "invalid_public_base_url_alias");

        // Hosted mode needs https on every domain, like the base URL.
        let mut config = base();
        config.mode = Mode::Hosted;
        config.allow_insecure = false;
        config.public_base_url = "https://rein.example".to_string();
        config.public_base_url_aliases = vec!["http://h4rn.example".to_string()];
        let error = config.normalise().unwrap_err();
        assert_eq!(error.body().code, "public_base_url_alias_scheme");
    }

    #[test]
    fn aliases_are_read_from_either_variable_name() {
        // SAFETY: this is the only test that touches these variables.
        unsafe {
            std::env::set_var(
                "H4RN_CONNECT_PUBLIC_BASE_URL_ALIASES",
                "https://h4rn.example, https://old.example/",
            );
        }
        let mut legacy = base();
        let applied_legacy = legacy.apply_env();
        unsafe {
            std::env::set_var(
                "REIN_CONNECT_PUBLIC_BASE_URL_ALIASES",
                "https://h4rn.example",
            );
        }
        let mut current = base();
        let applied = current.apply_env();
        unsafe {
            std::env::remove_var("H4RN_CONNECT_PUBLIC_BASE_URL_ALIASES");
            std::env::remove_var("REIN_CONNECT_PUBLIC_BASE_URL_ALIASES");
        }
        applied_legacy.expect("apply env");
        applied.expect("apply env");
        assert_eq!(
            legacy.public_base_url_aliases,
            vec!["https://h4rn.example", "https://old.example/"]
        );
        // The rein name wins when both are set.
        assert_eq!(
            current.public_base_url_aliases,
            vec!["https://h4rn.example"]
        );
    }

    #[test]
    fn a_provider_configured_for_1x_also_allows_the_rein_redirect() {
        let mut provider = ProviderConfig {
            id: "orbitid".to_string(),
            display_name: "OrbitID".to_string(),
            issuer: "https://auth.example.com".to_string(),
            client_id: "oa_x".to_string(),
            client_secret: None,
            scopes: Vec::new(),
            redirect_uris: vec!["h4rn://callback".to_string()],
            device_grant: true,
        };
        let base = ["https://connect.example.com"];
        assert!(provider.allows_redirect("rein://callback", &base));
        assert!(provider.allows_redirect("h4rn://callback", &base));
        assert!(!provider.allows_redirect("rein://elsewhere", &base));
        provider.redirect_uris = vec!["rein://callback".to_string()];
        assert!(provider.allows_redirect("h4rn://callback", &base));
    }

    #[test]
    fn each_iphone_app_gets_its_own_apns_topic() {
        let config = Config::default();
        // A 2.0 phone names its bundle id; a 1.x phone names none.
        assert_eq!(
            config.apns_topic_for(Some("dev.spwnd.rein")).as_deref(),
            Some("dev.spwnd.rein")
        );
        assert_eq!(
            config.apns_topic_for(Some("dev.h4rn.app")).as_deref(),
            Some("dev.h4rn.app")
        );
        assert_eq!(config.apns_topic_for(None).as_deref(), Some("dev.h4rn.app"));
        assert_eq!(
            config.apns_topic_for(Some("  ")).as_deref(),
            Some("dev.h4rn.app")
        );
        // Anything else is not this relay's app.
        assert_eq!(config.apns_topic_for(Some("com.example.other")), None);

        // An operator's own build: its topic is the default and always allowed.
        let custom = Config {
            apns_topic: "com.example.rein".to_string(),
            apns_topics: Vec::new(),
            ..Config::default()
        };
        assert_eq!(
            custom.apns_topic_for(Some("com.example.rein")).as_deref(),
            Some("com.example.rein")
        );
        assert_eq!(custom.apns_topic_for(Some("dev.spwnd.rein")), None);
        assert_eq!(
            custom.apns_topic_for(None).as_deref(),
            Some("com.example.rein")
        );
    }
}
