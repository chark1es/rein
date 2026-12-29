//! Authenticated rein-connect client used by the daemon.
//!
//! The daemon signs in with the OIDC device authorization grant, proves
//! possession of its Ed25519 key on every request (the relay's DPoP-style
//! profile), refreshes its short-lived token, and exposes just the control-plane
//! calls the daemon needs: hosts, addresses, pairings and audit ingest.
//!
//! No prompt, terminal byte or file content ever travels through this module;
//! those go through the Noise session and the relay, which cannot read them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rein_protocol::{
    AccountLimitsMachineSnapshot, AccountLimitsReport, AccountLimitsSnapshots, AuditIngestRequest,
    ConnectDeviceKind, ConnectMeResponse, ConnectSessionTokens, DeviceGrantPollRequest,
    DeviceGrantPollResponse, DeviceGrantStartRequest, DeviceGrantStartResponse, DeviceGrantStatus,
    DeviceRegistration, MachineAddressesUpdate, MachineHostInput, MachineHostsUpdate,
    PairingClaimRequest, PairingClaimResponse, PairingCreateRequest, PairingCreateResponse,
    UsageSyncRequest, UsageSyncResponse,
};
use rein_transport::keys::{DeviceIdentity, FileKeyStore, KeyStore as _};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::credentials::Credentials;
use crate::account_limits::remote::{RemoteError, RemoteLimits};
use crate::hosts;

/// How early a token is refreshed before it expires.
const REFRESH_SKEW_SECS: i64 = 60;

/// How long a stopping daemon waits for a token refresh in flight to store
/// its tokens. It waits alongside the rest of the shutdown, and the desktop
/// shell gives a quit 3.5 s, the last second of it for a forced stop, so this
/// must stay under 2.5 s.
pub const SHUTDOWN_REFRESH_WAIT: Duration = Duration::from_secs(2);

/// How far rein-connect's clock may be from this computer's before proofs
/// are signed with rein-connect's time. Well inside the relay's ±60 s proof
/// window, and well above the error of a `Date` header (whole seconds, plus
/// the time the answer took to arrive).
const CLOCK_SLACK_SECS: i64 = 10;

/// How much two readings of rein-connect's clock may differ and still count
/// as the same: a `Date` header has whole seconds, and an answer takes time
/// to arrive.
const CLOCK_JITTER_SECS: i64 = 3;

/// rein-connect's clock as this computer sees it.
///
/// Every proof carries a timestamp the relay accepts only within ±60 s of
/// its own clock. A computer whose clock drifted (a WSL clock after the
/// Windows host slept, a dual-boot machine keeping local time in the RTC)
/// could never connect, and retried forever with the same bad clock. Each
/// answer's `Date` header says what time rein-connect thinks it is; past
/// [`CLOCK_SLACK_SECS`] the difference is kept and added to every proof's
/// timestamp. Trusting the relay's clock for a proof the relay itself checks
/// adds no trust, and the nonce still makes each proof single-use.
#[derive(Debug, Default)]
struct RelayClock {
    /// Seconds to add to this computer's clock.
    offset: std::sync::atomic::AtomicI64,
}

impl RelayClock {
    /// The time to sign a proof with.
    fn now(&self) -> i64 {
        Utc::now().timestamp() + self.offset()
    }

    fn offset(&self) -> i64 {
        self.offset.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Learns rein-connect's time from an answer. Returns whether the
    /// offset changed, which is when a refused proof is worth signing again.
    fn observe(&self, headers: &reqwest::header::HeaderMap) -> bool {
        let Some(relay) = headers
            .get(reqwest::header::DATE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| chrono::DateTime::parse_from_rfc2822(value).ok())
        else {
            return false;
        };
        self.learn(relay.timestamp() - Utc::now().timestamp())
    }

    /// Keeps `measured` (rein-connect's time minus this computer's) when it
    /// is past the slack, and forgets any offset once the clocks agree. A
    /// measurement within [`CLOCK_JITTER_SECS`] of the offset in use changes
    /// nothing, so a clock right at the slack does not flip back and forth.
    fn learn(&self, measured: i64) -> bool {
        let previous = self.offset();
        if (measured - previous).abs() < CLOCK_JITTER_SECS {
            return false;
        }
        let offset = if measured.abs() >= CLOCK_SLACK_SECS {
            measured
        } else {
            0
        };
        if previous == offset {
            return false;
        }
        self.offset
            .store(offset, std::sync::atomic::Ordering::Relaxed);
        if offset != 0 {
            tracing::warn!(
                offset_secs = offset,
                "this computer's clock is off from rein-connect's; signing with rein-connect's time"
            );
        } else {
            tracing::info!("this computer's clock agrees with rein-connect's again");
        }
        true
    }
}

/// What the terminal shows while the user approves a login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceGrantSummary {
    /// Where to enter the code.
    pub verification_uri: String,
    /// Same URL with the code pre-filled, when the provider offers it.
    pub verification_uri_complete: Option<String>,
    /// The code to type.
    pub user_code: String,
    /// Seconds until the grant expires.
    pub expires_in: i64,
    /// Minimum poll interval in seconds.
    pub interval: i64,
}

/// Result of a completed login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginOutcome {
    /// Signed-in user, when the provider released an email.
    pub email: Option<String>,
    /// This daemon's connect device id.
    pub device_id: String,
    /// The machine the daemon owns.
    pub machine_id: String,
}

/// Connect's code for a proof key whose device was revoked.
const DEVICE_REVOKED: &str = "device_revoked";

/// A non-success answer from rein-connect, kept typed so a caller can act on
/// its code.
#[derive(Debug)]
pub struct ConnectStatusError {
    what: String,
    status: reqwest::StatusCode,
    code: Option<String>,
    body: String,
}

impl ConnectStatusError {
    /// Connect's stable error code, when the body carried one.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The HTTP status.
    pub fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    /// An answer as `decode` would build it, for tests elsewhere in the crate.
    #[cfg(test)]
    pub(crate) fn for_test(status: u16, code: Option<&str>) -> Self {
        Self {
            what: "test".to_owned(),
            status: reqwest::StatusCode::from_u16(status).expect("a valid status"),
            code: code.map(str::to_owned),
            body: String::new(),
        }
    }
}

impl std::fmt::Display for ConnectStatusError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}: rein-connect returned status {}: {}",
            self.what, self.status, self.body
        )
    }
}

impl std::error::Error for ConnectStatusError {}

/// Why a device grant ended without a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantFailure {
    /// The code expired before it was approved.
    Expired,
    /// The request was denied.
    Denied,
    /// This daemon's key was revoked while the code waited; a new key is
    /// ready for the next sign-in.
    Revoked,
}

impl std::fmt::Display for GrantFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Expired => "the device code expired before it was approved",
            Self::Denied => "the login request was denied",
            Self::Revoked => {
                "this daemon's connect device was revoked while the code was waiting; \
                 a new sign-in key is ready, run `reind login` again"
            }
        })
    }
}

impl std::error::Error for GrantFailure {}

/// A refresh finished after the stored session changed (a logout or a new
/// login in another process); its tokens were discarded.
#[derive(Debug)]
pub struct SessionChanged;

impl std::fmt::Display for SessionChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the stored rein-connect session changed during a refresh")
    }
}

impl std::error::Error for SessionChanged {}

/// Whether `error` is rein-connect refusing a session outright (an invalid
/// refresh token, a revoked device), as opposed to a failure worth retrying.
///
/// Only rein-connect's own refusal codes count. A bare 401 or 403 (a proxy or
/// CDN error page, or a proof the relay could not check yet, such as
/// `invalid_proof` after clock skew) is retried: treating it as a refusal
/// would mark a valid session refused until the next `reind login`.
pub fn refuses_session(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConnectStatusError>())
        .is_some_and(|status| matches!(status.code(), Some("invalid_grant" | DEVICE_REVOKED)))
}

/// A call made with a session rein-connect already refused; it was not sent.
#[derive(Debug)]
pub struct SessionRefused;

impl std::fmt::Display for SessionRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "rein-connect refused this computer's session; sign in again with `reind login`",
        )
    }
}

impl std::error::Error for SessionRefused {}

/// Saves an approved session, and with it the candidate key the grant was
/// registered with, if any. The key lands first, so a reload that sees the new
/// session reads the key that goes with it; if the session cannot be saved,
/// the previous key goes back.
fn save_session_with_key(
    data_dir: &Path,
    credentials: &Credentials,
    key_path: Option<PathBuf>,
    staged: Option<(DeviceIdentity, DeviceIdentity)>,
) -> Result<()> {
    let (Some(path), Some((candidate, previous))) = (key_path, staged) else {
        return credentials.save(data_dir);
    };
    store_atomically(&path, &candidate).context("store the new connect identity")?;
    if let Err(error) = credentials.save(data_dir) {
        if let Err(restore) = store_atomically(&path, &previous) {
            tracing::warn!(error = %restore, "could not put the previous connect identity back");
        }
        return Err(error);
    }
    Ok(())
}

/// An approved device grant whose session is not saved yet; see
/// [`ConnectClient::commit_device_grant`].
#[derive(Clone, Debug)]
pub struct ApprovedGrant {
    credentials: Credentials,
    outcome: LoginOutcome,
}

#[cfg(test)]
impl ApprovedGrant {
    /// An approved grant for `credentials`, as a finished poll returns it.
    pub(crate) fn for_tests(credentials: Credentials) -> Self {
        Self {
            outcome: LoginOutcome {
                email: None,
                device_id: credentials.device_id.clone(),
                machine_id: credentials.machine_id.clone(),
            },
            credentials,
        }
    }
}

/// What a person needs to finish a started grant.
fn grant_summary(start: DeviceGrantStartResponse) -> (String, DeviceGrantSummary) {
    (
        start.grant_id,
        DeviceGrantSummary {
            verification_uri: start.verification_uri,
            verification_uri_complete: start.verification_uri_complete,
            user_code: start.user_code,
            expires_in: start.expires_in,
            interval: start.interval,
        },
    )
}

/// Runs a credentials-file operation (a file lock and a write) off the async
/// runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .context("the credentials file task stopped")?
}

/// Whether `error` is connect refusing this daemon's proof key as revoked.
fn is_device_revoked(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ConnectStatusError>()
        .and_then(ConnectStatusError::code)
        == Some(DEVICE_REVOKED)
}

/// Whether a failed call may work in a moment: the network, a rate limit or a
/// relay that is restarting.
fn is_passing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if let Some(status) = cause.downcast_ref::<ConnectStatusError>() {
            let status = status.status().as_u16();
            return status == 429 || (500..600).contains(&status);
        }
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|error| error.is_connect() || error.is_timeout() || error.is_request())
    })
}

/// The key this daemon proves itself to rein-connect with.
///
/// It is separate from the transport identity. Every client paired with this
/// daemon pins the transport identity's Noise key, so that key must outlive a
/// connect revocation; the proof key must not, because connect refuses a
/// revoked proof key for good.
pub struct ProofKey {
    identity: RwLock<DeviceIdentity>,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for ProofKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProofKey")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ProofKey {
    /// Loads the proof key stored at `path`.
    ///
    /// The first load after an upgrade seeds it from the transport identity,
    /// which used to be the proof key, so an already signed-in daemon keeps
    /// its connect device and stays signed in.
    pub fn load(path: impl Into<PathBuf>, transport_identity_path: &Path) -> Result<Self> {
        let path = path.into();
        let store = FileKeyStore::new(&path);
        let identity = match store.load().context("load the connect identity")? {
            Some(identity) => identity,
            None => {
                let seed = FileKeyStore::new(transport_identity_path)
                    .load()
                    .context("load the transport identity")?;
                let identity = match seed {
                    Some(identity) => identity,
                    None => DeviceIdentity::generate().context("generate a connect identity")?,
                };
                // Written like a rotation: a crash part-way through the first
                // write must not leave a file that fails to decode at every
                // later start.
                store_atomically(&path, &identity).context("seed the connect identity")?;
                identity
            }
        };
        Ok(Self {
            identity: RwLock::new(identity),
            path: Some(path),
        })
    }

    /// A key held only in memory, for tests and callers that persist nothing.
    pub fn ephemeral(identity: DeviceIdentity) -> Self {
        Self {
            identity: RwLock::new(identity),
            path: None,
        }
    }

    fn current(&self) -> DeviceIdentity {
        self.identity
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Re-reads the stored key, picking up a rotation another process made
    /// (`reind login` replaces a revoked key before signing in again).
    /// Returns whether the key changed; a missing or unreadable file keeps
    /// the key in memory.
    fn reload(&self) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let stored = match FileKeyStore::new(path).load() {
            Ok(Some(identity)) => identity,
            Ok(None) => return false,
            Err(error) => {
                tracing::debug!(%error, "could not re-read the connect identity");
                return false;
            }
        };
        let mut current = self
            .identity
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if current.public().signing_public == stored.public().signing_public {
            return false;
        }
        *current = stored;
        true
    }

    /// Replaces the key with a new one.
    ///
    /// The new key is written beside the old file and renamed over it, so a
    /// crash leaves either the old key or the new one, never half of either.
    fn rotate(&self) -> Result<()> {
        let identity = DeviceIdentity::generate().context("generate a connect identity")?;
        if let Some(path) = &self.path {
            store_atomically(path, &identity).context("store the new connect identity")?;
        }
        *self
            .identity
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = identity;
        Ok(())
    }

    /// Makes `identity` the key in memory.
    fn adopt(&self, identity: DeviceIdentity) {
        *self
            .identity
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = identity;
    }
}

/// Writes `identity` beside `path` and renames it over `path`, so a crash
/// leaves either the old file or the new one, never half of either.
fn store_atomically(path: &Path, identity: &DeviceIdentity) -> Result<()> {
    let mut staged = path.to_path_buf().into_os_string();
    staged.push(".new");
    let staged = PathBuf::from(staged);
    FileKeyStore::new(&staged)
        .store(identity)
        .context("write the staged connect identity")?;
    std::fs::rename(&staged, path).context("move the connect identity into place")?;
    Ok(())
}

/// How a detached token refresh ended.
enum RefreshEnd {
    /// The rotated pair is stored on disk and in memory.
    Stored(ConnectSessionTokens),
    /// rein-connect refused the refresh, or it never got an answer.
    Failed(anyhow::Error),
    /// The stored session changed while the refresh was in flight; its
    /// tokens were discarded.
    Superseded,
}

/// One token refresh, detached from its caller (see
/// [`ConnectClient::refresh_from`]).
struct RefreshExchange {
    http: reqwest::Client,
    data_dir: PathBuf,
    /// The client's session in memory.
    held: Arc<RwLock<Option<Credentials>>>,
    /// The session the refresh spends.
    credentials: Credentials,
    clock: Arc<RelayClock>,
}

impl RefreshExchange {
    async fn run(self) -> RefreshEnd {
        let Self {
            http,
            data_dir,
            held,
            credentials,
            clock,
        } = self;
        let base = credentials.connect_url.trim_end_matches('/');
        let sent = http
            .post(format!("{base}/v1/auth/refresh"))
            .json(&rein_protocol::RefreshRequest {
                refresh_token: credentials.refresh_token.clone(),
                // A daemon's name is its machine's, set when it signs in.
                device_name: None,
                platform: None,
                host_machine_id: None,
            })
            .send()
            .await
            .context("refresh the connect session");
        let response = match sent {
            Ok(response) => response,
            Err(error) => return RefreshEnd::Failed(error),
        };
        clock.observe(response.headers());
        let tokens: ConnectSessionTokens = match decode(response, "refresh the session").await {
            Ok(tokens) => tokens,
            Err(error) => return RefreshEnd::Failed(error),
        };
        let refreshed = Credentials {
            access_token: tokens.access_token.clone(),
            refresh_token: tokens.refresh_token.clone(),
            expires_at: Utc::now().timestamp() + tokens.expires_in,
            token_type: tokens.token_type.clone(),
            ..credentials.clone()
        };
        // `reind logout` or a new `reind login` may have run while this
        // refresh was in flight. Their session wins: writing this one would
        // sign the old session back in.
        let saved = {
            let refreshed = refreshed.clone();
            blocking(move || refreshed.save_if_current(&data_dir, &credentials)).await
        };
        match saved {
            Ok(true) => {}
            Ok(false) => return RefreshEnd::Superseded,
            Err(error) => return RefreshEnd::Failed(error),
        }
        *held
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(refreshed);
        RefreshEnd::Stored(tokens)
    }
}

/// The daemon's connect session and API client.
pub struct ConnectClient {
    data_dir: PathBuf,
    /// The Noise identity clients pin; only its public key is registered.
    identity: DeviceIdentity,
    proof_key: ProofKey,
    http: reqwest::Client,
    /// Shared with a refresh in flight, which stores the rotated pair even
    /// when its caller stopped waiting.
    credentials: Arc<RwLock<Option<Credentials>>>,
    connect_url: RwLock<Option<String>>,
    /// One token refresh at a time: two callers near expiry would otherwise
    /// spend the same refresh token twice. The refresh itself holds it, not
    /// its caller, so a caller that gives up does not let a second refresh
    /// spend the token the first one is still rotating.
    refreshing: Arc<tokio::sync::Mutex<()>>,
    /// rein-connect's clock, which proofs are signed with.
    clock: Arc<RelayClock>,
    /// The session rein-connect refused (identity and refresh token). Calls
    /// with it fail at once instead of reaching connect; a new sign-in has a
    /// new refresh token and clears this by not matching.
    refused: RwLock<Option<(super::SessionIdentity, String)>>,
    /// Told the session this client holds whenever it changes; see
    /// [`Self::observe_identity`].
    identity_observers: RwLock<Vec<IdentityObserver>>,
}

/// Told the session a [`ConnectClient`] now holds (`None` when it holds
/// none, or holds one rein-connect refused).
pub type IdentityObserver = std::sync::Arc<dyn Fn(Option<super::SessionIdentity>) + Send + Sync>;

impl std::fmt::Debug for ConnectClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectClient")
            .field("data_dir", &self.data_dir)
            .field("logged_in", &self.is_logged_in())
            .finish_non_exhaustive()
    }
}

impl ConnectClient {
    /// Loads persisted credentials and builds the HTTP client.
    ///
    /// `identity` is the transport identity, whose Noise key is registered
    /// with connect; `proof_key` signs every request.
    pub fn new(
        data_dir: impl Into<PathBuf>,
        identity: DeviceIdentity,
        proof_key: ProofKey,
    ) -> Result<Self> {
        let data_dir = data_dir.into();
        let credentials = Credentials::load_or_set_aside(&data_dir)?;
        let connect_url = credentials
            .as_ref()
            .map(|credentials| credentials.connect_url.clone());
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .context("build the connect HTTP client")?;
        Ok(Self {
            data_dir,
            identity,
            proof_key,
            http,
            credentials: Arc::new(RwLock::new(credentials)),
            connect_url: RwLock::new(connect_url),
            refreshing: Arc::new(tokio::sync::Mutex::new(())),
            clock: Arc::default(),
            refused: RwLock::new(None),
            identity_observers: RwLock::new(Vec::new()),
        })
    }

    /// Has `observer` told, at the moment it changes, which session this
    /// client holds: a sign-in committing, a `reind login` or `reind logout`
    /// this client picks up, a sign-out, or a session rein-connect refused
    /// (ADR-097). It runs while the change is being made, so nothing can use
    /// the new session before the observer has seen it.
    pub fn observe_identity(&self, observer: IdentityObserver) {
        self.identity_observers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(observer);
    }

    fn announce(&self, identity: Option<super::SessionIdentity>) {
        let observers = self
            .identity_observers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for observer in observers {
            observer(identity.clone());
        }
    }

    /// Records that rein-connect refused the stored session (an invalid
    /// refresh token, this computer revoked). Every call with it then fails
    /// with [`SessionRefused`] without reaching connect, until another
    /// session is stored.
    ///
    /// `refused` is the session connect actually refused, and
    /// `refresh_token` the token that was sent, when the refusal was of a
    /// token rather than of the whole device. The mark applies only while the
    /// stored session is still that one: a `reind login` that landed in the
    /// meantime is a different session and must not inherit the refusal.
    pub fn mark_refused(&self, refused: &super::SessionIdentity, refresh_token: Option<&str>) {
        let Some(current) = self.credentials() else {
            return;
        };
        if current.identity() != *refused
            || refresh_token.is_some_and(|sent| sent != current.refresh_token)
        {
            return;
        }
        *self
            .refused
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((current.identity(), current.refresh_token));
        // A refused session owns nothing on this computer any more.
        self.announce(None);
    }

    /// Whether the stored session is the one connect refused.
    pub fn is_refused(&self) -> bool {
        let Some(credentials) = self.credentials() else {
            return false;
        };
        self.refused
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|(identity, refresh)| {
                *identity == credentials.identity() && *refresh == credentials.refresh_token
            })
    }

    fn ensure_not_refused(&self) -> Result<()> {
        if self.is_refused() {
            return Err(SessionRefused.into());
        }
        Ok(())
    }

    /// This daemon's transport identity; its Noise key is what connect
    /// registers.
    pub fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// The public half of the key that signs connect requests.
    pub fn proof_public_key(&self) -> [u8; 32] {
        self.proof_key.current().public().signing_public
    }

    /// A new proof key for a sign-in that replaces this computer's session
    /// (ADR-096). It is held by the caller only: nothing on disk or in this
    /// client changes until the grant registered with it is approved and
    /// [`Self::finish_device_grant`] saves it together with the new session.
    pub fn candidate_proof_key(&self) -> Result<DeviceIdentity> {
        DeviceIdentity::generate().context("generate a connect identity")
    }

    /// The current credentials, if signed in.
    pub fn credentials(&self) -> Option<Credentials> {
        self.credentials
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Whether the daemon has a stored session.
    pub fn is_logged_in(&self) -> bool {
        self.credentials().is_some()
    }

    /// Re-reads the stored session, picking up a `reind login` or `reind
    /// logout` that ran in another process after this client was built.
    /// Returns whether the session changed. An unreadable file keeps the
    /// session this client already has.
    pub fn reload_credentials(&self) -> bool {
        let stored = match Credentials::load(&self.data_dir) {
            Ok(stored) => stored,
            Err(error) => {
                tracing::debug!(%error, "could not re-read the connect session");
                return false;
            }
        };
        let mut current = self
            .credentials
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == stored {
            return false;
        }
        // A new session from `reind login` may come with a new proof key: a
        // login after connect revoked this device rotates the key first, and
        // signing with the old one would be refused.
        if stored.is_some() {
            self.proof_key.reload();
        }
        if let Some(credentials) = &stored {
            *self
                .connect_url
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(credentials.connect_url.clone());
        }
        let identity = stored.as_ref().map(Credentials::identity);
        *current = stored;
        self.announce(identity);
        true
    }

    /// The machine id, when signed in as a daemon.
    pub fn machine_id(&self) -> Option<String> {
        self.credentials().and_then(|credentials| {
            (!credentials.machine_id.is_empty()).then_some(credentials.machine_id)
        })
    }

    /// The public Connect base URL, when signed in.
    ///
    /// Used for guest links: the relay forwards a guest's HTTP requests to this
    /// machine, so the URL names Connect rather than a LAN address.
    pub fn public_base_url(&self) -> Option<String> {
        self.base_url().ok()
    }

    /// Sets the connect URL used before the first login.
    pub fn set_connect_url(&self, url: &str) {
        *self
            .connect_url
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(url.trim_end_matches('/').to_owned());
    }

    fn base_url(&self) -> Result<String> {
        self.credentials()
            .map(|credentials| credentials.connect_url.trim_end_matches('/').to_owned())
            .or_else(|| {
                self.connect_url
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            })
            .ok_or_else(|| anyhow::anyhow!("no connect URL: run `reind login --connect <url>`"))
    }

    // ------------------------------------------------------------------
    // Device authorization grant
    // ------------------------------------------------------------------

    /// Starts a device grant for this daemon.
    pub async fn start_device_grant(
        &self,
        connect_url: &str,
        provider: &str,
        machine_name: Option<&str>,
    ) -> Result<(String, DeviceGrantSummary)> {
        self.start_device_grant_as(
            connect_url,
            provider,
            ConnectDeviceKind::Daemon,
            machine_name,
        )
        .await
    }

    /// Starts a device grant for any device kind.
    ///
    /// The daemon registers as [`ConnectDeviceKind::Daemon`]; a native client
    /// registers as desktop, mobile or web. Only a non-daemon device may open a
    /// relay session.
    pub async fn start_device_grant_as(
        &self,
        connect_url: &str,
        provider: &str,
        kind: ConnectDeviceKind,
        machine_name: Option<&str>,
    ) -> Result<(String, DeviceGrantSummary)> {
        let base = connect_url.trim_end_matches('/');
        self.set_connect_url(base);
        let start = match self
            .post_device_start(base, provider, kind, machine_name, self.proof_public_key())
            .await
        {
            Err(error) if is_device_revoked(&error) => {
                // This key's device was revoked, and connect never accepts it
                // again. A new key registers as a new device; clients paired
                // through the old one pair again.
                self.proof_key.rotate()?;
                tracing::warn!(
                    "this daemon's connect device was revoked; registering a new sign-in key"
                );
                self.post_device_start(base, provider, kind, machine_name, self.proof_public_key())
                    .await?
            }
            other => other?,
        };
        Ok(grant_summary(start))
    }

    /// Starts a daemon device grant that registers `candidate` rather than
    /// the current proof key (ADR-096). Neither the key nor the stored
    /// session changes here, and the unsigned connect URL is left alone: a
    /// sign-in that never completes leaves this computer as it was.
    pub async fn start_device_grant_with_key(
        &self,
        connect_url: &str,
        provider: &str,
        machine_name: Option<&str>,
        candidate: &DeviceIdentity,
    ) -> Result<(String, DeviceGrantSummary)> {
        let base = connect_url.trim_end_matches('/');
        let start = self
            .post_device_start(
                base,
                provider,
                ConnectDeviceKind::Daemon,
                machine_name,
                candidate.public().signing_public,
            )
            .await?;
        Ok(grant_summary(start))
    }

    async fn post_device_start(
        &self,
        base: &str,
        provider: &str,
        kind: ConnectDeviceKind,
        machine_name: Option<&str>,
        proof_public_key: [u8; 32],
    ) -> Result<DeviceGrantStartResponse> {
        let platform = if let Some(distro) = hosts::wsl_distro_name() {
            format!("wsl:{distro}")
        } else {
            std::env::consts::OS.to_owned()
        };
        let name = machine_name
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| sign_in_name(&self.data_dir));
        let request = DeviceGrantStartRequest {
            provider: provider.to_owned(),
            device: DeviceRegistration {
                name: name.clone(),
                kind,
                proof_public_key: URL_SAFE_NO_PAD.encode(proof_public_key),
                noise_static_public_key: Some(
                    URL_SAFE_NO_PAD.encode(self.identity.public().noise_public),
                ),
                platform: Some(platform),
                machine_name: Some(name),
            },
        };
        let response = self
            .http
            .post(format!("{base}/v1/auth/device/start"))
            .json(&request)
            .send()
            .await
            .context("start the device authorization grant")?;
        self.clock.observe(response.headers());
        decode(response, "start the device grant").await
    }

    /// Polls a device grant once.
    pub async fn poll_device_grant(&self, grant_id: &str) -> Result<DeviceGrantPollResponse> {
        let base = self.base_url()?;
        self.poll_device_grant_at(&base, grant_id).await
    }

    /// Polls a device grant once on the rein-connect at `base`, which need
    /// not be the one a stored session names: a sign-in that replaces a
    /// session on another relay polls the new one.
    async fn poll_device_grant_at(
        &self,
        base: &str,
        grant_id: &str,
    ) -> Result<DeviceGrantPollResponse> {
        let base = base.trim_end_matches('/');
        let response = self
            .http
            .post(format!("{base}/v1/auth/device/poll"))
            .json(&DeviceGrantPollRequest {
                grant_id: grant_id.to_owned(),
            })
            .send()
            .await
            .context("poll the device authorization grant")?;
        self.clock.observe(response.headers());
        decode(response, "poll the device grant").await
    }

    /// Runs a full device grant, calling `on_code` once the user must act.
    pub async fn login(
        &self,
        connect_url: &str,
        provider: &str,
        machine_name: Option<&str>,
        on_code: impl FnMut(&DeviceGrantSummary),
    ) -> Result<LoginOutcome> {
        self.login_as(
            connect_url,
            provider,
            ConnectDeviceKind::Daemon,
            machine_name,
            on_code,
        )
        .await
    }

    /// Runs a full device grant for a specific device kind.
    pub async fn login_as(
        &self,
        connect_url: &str,
        provider: &str,
        kind: ConnectDeviceKind,
        machine_name: Option<&str>,
        mut on_code: impl FnMut(&DeviceGrantSummary),
    ) -> Result<LoginOutcome> {
        let (grant_id, summary) = self
            .start_device_grant_as(connect_url, provider, kind, machine_name)
            .await?;
        on_code(&summary);
        self.finish_device_grant(connect_url, &grant_id, &summary, kind, None)
            .await
    }

    /// Polls a started device grant until it is approved, then saves the
    /// session exactly as `reind login` does.
    ///
    /// A grant that ends without a session fails with a [`GrantFailure`].
    ///
    /// `candidate` is the key a replacing sign-in registered the grant with
    /// ([`Self::start_device_grant_with_key`]). It is written to disk only
    /// with the approved session, and put back if that session cannot be
    /// saved: any failure leaves the old key and session as they were.
    ///
    /// `reind login` runs this in the foreground, where nothing cancels it;
    /// the desktop's background sign-in commits under its own lock instead
    /// (`sign_in.rs`).
    pub async fn finish_device_grant(
        &self,
        connect_url: &str,
        grant_id: &str,
        summary: &DeviceGrantSummary,
        kind: ConnectDeviceKind,
        candidate: Option<DeviceIdentity>,
    ) -> Result<LoginOutcome> {
        let approved = self
            .await_device_grant(connect_url, grant_id, summary, kind, candidate.is_some())
            .await?;
        self.commit_device_grant(approved, candidate)
    }

    /// Polls a started device grant until it is approved. Nothing is saved:
    /// the caller commits the answer with [`Self::commit_device_grant`], so
    /// dropping this future (a cancelled sign-in) leaves no trace on disk.
    /// The desktop's sign-in of this computer (ADR-096) uses it directly.
    ///
    /// `candidate` says the grant registered a key held only in memory: a
    /// revoked answer then leaves the stored key alone, since the next
    /// sign-in makes a new candidate anyway.
    pub async fn await_device_grant(
        &self,
        connect_url: &str,
        grant_id: &str,
        summary: &DeviceGrantSummary,
        kind: ConnectDeviceKind,
        candidate: bool,
    ) -> Result<ApprovedGrant> {
        let base = connect_url.trim_end_matches('/');
        let mut interval = Duration::from_secs(summary.interval.max(1) as u64);
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(summary.expires_in.max(1) as u64);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(GrantFailure::Expired.into());
            }
            let poll = match self.poll_device_grant_at(base, grant_id).await {
                Err(error) if is_device_revoked(&error) => {
                    // Revoked after the code was issued: the approval cannot
                    // register this key any more. Replace it so the next login
                    // works; a candidate key is simply dropped, and the next
                    // sign-in makes a new one.
                    if !candidate {
                        self.proof_key.rotate()?;
                    }
                    return Err(GrantFailure::Revoked.into());
                }
                // The person may be typing the code right now: a dropped
                // connection or a busy relay is asked again until it expires.
                Err(error) if is_passing(&error) => {
                    tracing::debug!(%error, "could not ask whether the sign-in was approved; asking again");
                    tokio::time::sleep(interval.max(Duration::from_secs(5))).await;
                    continue;
                }
                other => other?,
            };
            match poll.status {
                DeviceGrantStatus::Approved => {
                    let tokens = poll
                        .tokens
                        .ok_or_else(|| anyhow::anyhow!("approved grant returned no tokens"))?;
                    let device = poll
                        .device
                        .ok_or_else(|| anyhow::anyhow!("approved grant returned no device"))?;
                    let user = poll.user;
                    // Only a daemon owns a machine; a desktop, mobile or web
                    // client signs in without one.
                    if kind == ConnectDeviceKind::Daemon && device.machine_id.is_none() {
                        bail!("the relay did not assign this daemon a machine");
                    }
                    let machine_id = device.machine_id.clone().unwrap_or_default();
                    let credentials = Credentials {
                        connect_url: base.to_owned(),
                        user_id: user
                            .as_ref()
                            .map(|user| user.id.clone())
                            .unwrap_or_default(),
                        device_id: device.id.clone(),
                        machine_id: machine_id.clone(),
                        access_token: tokens.access_token.clone(),
                        refresh_token: tokens.refresh_token.clone(),
                        expires_at: Utc::now().timestamp() + tokens.expires_in,
                        token_type: tokens.token_type.clone(),
                        sign_in_id: Credentials::new_sign_in_id(),
                    };
                    return Ok(ApprovedGrant {
                        credentials,
                        outcome: LoginOutcome {
                            email: user.and_then(|user| user.email),
                            device_id: device.id,
                            machine_id,
                        },
                    });
                }
                DeviceGrantStatus::Pending => {}
                DeviceGrantStatus::SlowDown => {
                    let retry = poll.retry_after.unwrap_or(5).max(1) as u64;
                    interval = Duration::from_secs(retry);
                }
                DeviceGrantStatus::Denied => return Err(GrantFailure::Denied.into()),
                DeviceGrantStatus::Expired => return Err(GrantFailure::Expired.into()),
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// Saves an approved grant: the candidate key (if any), then the session,
    /// on disk and in memory. It blocks on file I/O, so run it off the async
    /// runtime; it is synchronous so no cancellation can stop it half way,
    /// with the key saved and the session not, or the disk updated and the
    /// running client not.
    pub fn commit_device_grant(
        &self,
        approved: ApprovedGrant,
        candidate: Option<DeviceIdentity>,
    ) -> Result<LoginOutcome> {
        let ApprovedGrant {
            credentials,
            outcome,
        } = approved;
        let staged = candidate.clone().map(|key| (key, self.proof_key.current()));
        save_session_with_key(
            &self.data_dir,
            &credentials,
            self.proof_key.path.clone(),
            staged,
        )?;
        if let Some(key) = candidate {
            self.proof_key.adopt(key);
        }
        let mut held = self
            .credentials
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let identity = credentials.identity();
        *held = Some(credentials);
        // The commit point of a sign-in (ADR-096) is also where the previous
        // session's devices leave (ADR-097).
        self.announce(Some(identity));
        drop(held);
        Ok(outcome)
    }

    // ------------------------------------------------------------------
    // Tokens
    // ------------------------------------------------------------------

    /// Refreshes the session tokens, replacing the stored pair.
    pub async fn refresh(&self) -> Result<ConnectSessionTokens> {
        let started = self
            .credentials()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        self.refresh_from(started).await
    }

    /// Refreshes the tokens of `started`, the session the caller holds:
    /// fails with [`SessionChanged`], refreshing nothing, once the stored
    /// session is another one.
    ///
    /// rein-connect rotates the refresh token, so the exchange and the save
    /// run in a task of their own that holds the single-flight lock: a caller
    /// that stops waiting (a timeout, a dropped request, shutdown) no longer
    /// cancels it between "connect rotated the token" and "the new one is
    /// stored", which lost the only valid token and signed the computer out
    /// at its next refresh. The HTTP client's 20 s timeout bounds the task.
    async fn refresh_from(&self, started: Credentials) -> Result<ConnectSessionTokens> {
        self.ensure_not_refused()?;
        let flight = Arc::clone(&self.refreshing).lock_owned().await;
        let credentials = self
            .credentials()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        if credentials.identity() != started.identity() {
            return Err(SessionChanged.into());
        }
        if credentials.refresh_token != started.refresh_token {
            // Another caller refreshed while this one waited: its tokens are
            // this caller's answer too.
            return Ok(ConnectSessionTokens {
                access_token: credentials.access_token.clone(),
                refresh_token: credentials.refresh_token.clone(),
                expires_in: (credentials.expires_at - Utc::now().timestamp()).max(0),
                token_type: credentials.token_type.clone(),
            });
        }
        let exchange = RefreshExchange {
            http: self.http.clone(),
            data_dir: self.data_dir.clone(),
            held: Arc::clone(&self.credentials),
            credentials: credentials.clone(),
            clock: Arc::clone(&self.clock),
        };
        let ended = tokio::spawn(async move {
            let ended = exchange.run().await;
            drop(flight);
            ended
        })
        .await
        .context("the session refresh stopped")?;
        match ended {
            RefreshEnd::Stored(tokens) => Ok(tokens),
            RefreshEnd::Failed(error) => {
                if refuses_session(&error) {
                    // Exactly the session this refresh sent was refused.
                    self.mark_refused(&credentials.identity(), Some(&credentials.refresh_token));
                }
                Err(error)
            }
            RefreshEnd::Superseded => {
                self.reload_credentials();
                Err(SessionChanged.into())
            }
        }
    }

    /// Waits up to `wait` for a token refresh in flight to store its tokens,
    /// so a daemon that stops does not end the process between rein-connect
    /// rotating the refresh token and the new one reaching the disk.
    pub async fn settle_refresh(&self, wait: Duration) {
        if tokio::time::timeout(wait, self.refreshing.lock())
            .await
            .is_err()
        {
            tracing::warn!("a session refresh was still running at shutdown");
        }
    }

    /// A valid access token, refreshing when it is close to expiry.
    pub async fn fresh_access_token(&self) -> Result<String> {
        let credentials = self
            .credentials()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        if credentials.expires_within(REFRESH_SKEW_SECS) {
            return Ok(self.refresh().await?.access_token);
        }
        Ok(credentials.access_token)
    }

    /// Signs out and removes the local credentials.
    pub async fn logout(&self) -> Result<()> {
        let Some(credentials) = self.credentials() else {
            // One that another version could still sign in with.
            return Credentials::forget_kept(&self.data_dir);
        };
        let logout = rein_protocol::LogoutRequest {
            refresh_token: Some(credentials.refresh_token.clone()),
        };
        let result = self
            .authorized_empty(Method::POST, "/v1/auth/logout", Some(&logout))
            .await;
        {
            let dir = self.data_dir.clone();
            blocking(move || Credentials::remove(&dir)).await?;
        }
        {
            let mut held = self
                .credentials
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *held = None;
            self.announce(None);
        }
        // A revoked or expired session already means the goal state; only a
        // transport failure is worth reporting.
        match result {
            Ok(()) => Ok(()),
            Err(error) if error.to_string().contains("status 401") => Ok(()),
            Err(error) => Err(error),
        }
    }

    // ------------------------------------------------------------------
    // Control plane
    // ------------------------------------------------------------------

    /// The signed-in user and devices.
    ///
    /// A device of a kind this build does not know is left out, not the
    /// whole answer.
    pub async fn me(&self) -> Result<ConnectMeResponse> {
        let value: serde_json::Value = self
            .authorized_json(Method::GET, "/v1/me", None::<&()>)
            .await?;
        lenient_me(value)
    }

    /// The machines owned by the signed-in user.
    ///
    /// A machine or host connect describes with a value this build does not
    /// know (a newer host kind) is left out, not the whole list.
    pub async fn machines(&self) -> Result<Vec<rein_protocol::MachineSummary>> {
        let machines: Vec<serde_json::Value> = self
            .authorized_json(Method::GET, "/v1/machines", None::<&()>)
            .await?;
        Ok(lenient_machines(machines))
    }

    /// Old relays ignore the query and return the ordinary machine array.
    /// Reuse it, fetching just the missing device keys from /me.
    pub(super) async fn peer_machines(
        &self,
    ) -> Result<(Vec<rein_protocol::MachineSummary>, super::peers::PeerKeys)> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Listing {
            Scoped {
                machines: Vec<serde_json::Value>,
                keys: std::collections::HashMap<String, String>,
            },
            Legacy(Vec<serde_json::Value>),
        }
        let listing = self
            .authorized_json(Method::GET, "/v1/machines?peers=true", None::<&()>)
            .await?;
        match listing {
            Listing::Scoped { machines, keys } => {
                let machines = lenient_machines(machines);
                let by_machine = machines
                    .iter()
                    .filter_map(|machine| {
                        let id = machine.daemon_device_id.as_ref()?;
                        Some((machine.id.clone(), (id.clone(), keys.get(id)?.clone())))
                    })
                    .collect();
                Ok((machines, by_machine))
            }
            Listing::Legacy(machines) => Ok((
                lenient_machines(machines),
                super::peers::legacy_keys(&self.me().await?),
            )),
        }
    }

    /// Builds the authenticated `/relay` WebSocket URL for a client that
    /// reads only JSON frames.
    ///
    /// The proof is in the query string because WebSocket clients cannot set
    /// arbitrary headers from a browser; the daemon is native but uses the same
    /// shape as the web client.
    ///
    /// The URL does not ask for binary `data` frames: a socket that asks gets
    /// them as binary messages, which a JSON-only reader would skip. The
    /// daemon's own relay link reads both and uses
    /// [`Self::binary_relay_websocket_url`] (ADR-211).
    pub async fn relay_websocket_url(&self) -> Result<String> {
        let base = self.base_url()?;
        let token = self.fresh_access_token().await?;
        let (proof, timestamp, nonce) = self.proof_headers(&Method::GET, "/relay");
        let mut url = url::Url::parse(&format!("{base}/relay"))
            .with_context(|| format!("invalid connect URL {base}"))?;
        // rein-connect is configured with an `http(s)` public base URL, while a
        // WebSocket client only accepts `ws(s)`. Map the scheme without changing
        // the host or path the proof was computed over.
        let scheme = match url.scheme() {
            "https" => Some("wss"),
            "http" => Some("ws"),
            _ => None,
        };
        if let Some(scheme) = scheme {
            url.set_scheme(scheme)
                .map_err(|_| anyhow::anyhow!("could not build a WebSocket URL from {base}"))?;
        }
        if !matches!(url.scheme(), "ws" | "wss") {
            bail!("the connect URL must be http or https, got {base}");
        }
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("access_token", &token);
            query.append_pair("proof", &proof);
            query.append_pair("timestamp", &timestamp.to_string());
            query.append_pair("nonce", &nonce);
            // This socket sends a relay hello before any guest exchange. The
            // marker is the connection's protocol, not a version guess: the
            // relay fails closed for a marked socket whose hello is late, and
            // keeps the legacy upload path only for a socket without it.
            query.append_pair("hello", "1");
        }
        Ok(url.to_string())
    }

    /// [`Self::relay_websocket_url`] for a socket that reads `data` frames as
    /// binary messages and sends its own that way once the relay has
    /// (ADR-211). Only a caller that decodes binary frames may ask; an older
    /// relay ignores the parameter and keeps JSON. The proof covers the
    /// method and path, not the query, so adding it changes nothing there.
    pub async fn binary_relay_websocket_url(&self) -> Result<String> {
        let mut url = url::Url::parse(&self.relay_websocket_url().await?)
            .context("the relay URL just built")?;
        url.query_pairs_mut()
            .append_pair(rein_protocol::RELAY_BINARY_QUERY, "1");
        Ok(url.to_string())
    }

    /// Creates a pairing for this daemon's machine.
    ///
    /// `scopes` of `None` takes connect's default (every scope).
    pub async fn create_pairing(
        &self,
        scopes: Option<Vec<rein_protocol::PairScope>>,
    ) -> Result<PairingCreateResponse> {
        let machine_id = self
            .machine_id()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        let request = PairingCreateRequest { machine_id, scopes };
        self.authorized_json(Method::POST, "/v1/pairings", Some(&request))
            .await
    }

    /// Claims a scanned pairing QR as this device.
    pub async fn claim_pairing(
        &self,
        request: PairingClaimRequest,
    ) -> Result<PairingClaimResponse> {
        self.authorized_json(Method::POST, "/v1/pairings/claim", Some(&request))
            .await
    }

    /// Revokes another device in the same account.
    pub async fn revoke_device(&self, device_id: &str) -> Result<()> {
        let path = format!("/v1/devices/{device_id}");
        self.authorized_empty(Method::DELETE, &path, None::<&()>)
            .await
    }

    /// Replaces the host list for this daemon's machine.
    pub async fn update_hosts(&self, hosts: Vec<MachineHostInput>) -> Result<()> {
        let machine_id = self
            .machine_id()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        let path = format!("/v1/machines/{machine_id}/hosts");
        self.authorized_empty(Method::PUT, &path, Some(&MachineHostsUpdate { hosts }))
            .await
    }

    /// Gives this daemon's machine its name on rein-connect (ADR-141).
    /// Answers with the name rein-connect recorded.
    pub async fn rename_machine(&self, name: &str) -> Result<rein_protocol::MachineRenamed> {
        let machine_id = self
            .machine_id()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        let path = format!("/v1/machines/{machine_id}/name");
        let request = rein_protocol::MachineRenameRequest {
            name: Some(name.to_owned()),
        };
        let body = serde_json::to_vec(&request).context("serialise request body")?;
        // Decoded with its status and code, so a rein-connect older than
        // computer names (no such route) is told apart from a refusal.
        let response = self.authorized_any(Method::PUT, &path, Some(body)).await?;
        decode(response, "rename this computer on rein-connect").await
    }

    /// Replaces the advertised address list for this daemon's machine.
    pub async fn update_addresses(&self, addresses: Vec<String>) -> Result<()> {
        let machine_id = self
            .machine_id()
            .ok_or_else(|| anyhow::anyhow!("not signed in"))?;
        let path = format!("/v1/machines/{machine_id}/addresses");
        self.authorized_empty(
            Method::PUT,
            &path,
            Some(&MachineAddressesUpdate { addresses }),
        )
        .await
    }

    /// Mirrors one remote-action audit entry.
    pub async fn post_audit(&self, request: AuditIngestRequest) -> Result<()> {
        self.authorized_empty(Method::POST, "/v1/audit", Some(&request))
            .await
    }

    /// Publishes local skill versions to connect as `session`, carrying the
    /// sync switch revision the daemon just read as on (ADR-135): connect
    /// refuses the push unless the switch is still on at exactly that
    /// revision. A refusal keeps connect's error code
    /// ([`ConnectStatusError`]).
    pub async fn skills_push(
        &self,
        session: &str,
        request: &rein_protocol::SkillSyncPush,
        revision: Option<i64>,
    ) -> Result<rein_protocol::SkillSyncPushResponse> {
        let body = serde_json::to_vec(request).context("serialise the skill push")?;
        let headers: Vec<(&'static str, String)> = revision
            .map(|revision| {
                (
                    rein_protocol::LIBRARY_SYNC_REVISION_HEADER,
                    revision.to_string(),
                )
            })
            .into_iter()
            .collect();
        let response = self
            .authorized_as(
                session,
                Method::POST,
                "/v1/skills/sync/push",
                Some(body),
                &headers,
            )
            .await?;
        decode(response, "the skill push").await
    }

    /// Reads skill versions changed on another machine, as `session`. A
    /// refusal keeps connect's error code ([`ConnectStatusError`]).
    pub async fn skills_pull(
        &self,
        session: &str,
        request: &rein_protocol::SkillSyncPull,
    ) -> Result<rein_protocol::SkillSyncPullResponse> {
        let body = serde_json::to_vec(request).context("serialise the skill pull")?;
        let response = self
            .authorized_as(
                session,
                Method::POST,
                "/v1/skills/sync/pull",
                Some(body),
                &[],
            )
            .await?;
        decode(response, "the skill pull").await
    }

    /// The account's sync switch and its revision, read now as `session`
    /// (ADR-135). A connect without `GET /v1/me/library-sync` predates the
    /// switch and always syncs.
    pub async fn library_sync(&self, session: &str) -> Result<rein_skills::LibrarySwitch> {
        let response = self
            .authorized_as(session, Method::GET, "/v1/me/library-sync", None, &[])
            .await?;
        if matches!(
            response.status(),
            reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
        ) {
            return Ok(rein_skills::LibrarySwitch::ALWAYS_ON);
        }
        let switch: rein_protocol::LibrarySyncResponse =
            decode(response, "the sync switch").await?;
        Ok(rein_skills::LibrarySwitch {
            on: switch.library_sync,
            revision: Some(switch.revision),
        })
    }

    /// Pushes one idempotent usage batch to connect.
    pub async fn post_usage(&self, request: &UsageSyncRequest) -> Result<UsageSyncResponse> {
        self.authorized_json(Method::POST, "/v1/usage", Some(request))
            .await
    }

    // ------------------------------------------------------------------
    // Proof-authenticated requests
    // ------------------------------------------------------------------

    fn proof_headers(&self, method: &Method, path: &str) -> (String, i64, String) {
        let timestamp = self.clock.now();
        let nonce = random_nonce();
        let canonical = format!(
            "{}\n{}\n{}\n{timestamp}\n{nonce}",
            rein_protocol::legacy::LEGACY_DPOP_DOMAIN,
            method.as_str().to_ascii_uppercase(),
            path
        );
        let signature = self.proof_key.current().sign(canonical.as_bytes());
        (URL_SAFE_NO_PAD.encode(signature), timestamp, nonce)
    }

    /// Sends one proof-authenticated request. A 401 that taught this client
    /// rein-connect's clock is sent once more at once, signed with that
    /// time: the proof was most likely refused as stale, and waiting for the
    /// caller's next retry would sign it with the same bad clock again.
    async fn send_once(
        &self,
        base: &str,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&'static str, String)],
        access_token: &str,
    ) -> Result<reqwest::Response> {
        let response = self
            .send_signed(base, method.clone(), path, body, headers, access_token)
            .await?;
        if self.clock.observe(response.headers())
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            let response = self
                .send_signed(base, method, path, body, headers, access_token)
                .await?;
            self.clock.observe(response.headers());
            return Ok(response);
        }
        Ok(response)
    }

    async fn send_signed(
        &self,
        base: &str,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&'static str, String)],
        access_token: &str,
    ) -> Result<reqwest::Response> {
        // As on the relay, the proof covers the URI path without its query.
        let signed_path = path.split_once('?').map_or(path, |(path, _)| path);
        let (proof, timestamp, nonce) = self.proof_headers(&method, signed_path);
        let mut request = self
            .http
            .request(method, format!("{base}{path}"))
            .bearer_auth(access_token)
            .header(rein_protocol::legacy::PROOF_HEADER, &proof)
            .header(rein_protocol::legacy::TIMESTAMP_HEADER, timestamp.to_string())
            .header(rein_protocol::legacy::NONCE_HEADER, &nonce)
            // A 1.x relay reads only the pre-rename names (ADR-066).
            .header(rein_protocol::legacy::LEGACY_PROOF_HEADER, proof)
            .header(rein_protocol::legacy::LEGACY_TIMESTAMP_HEADER, timestamp.to_string())
            .header(rein_protocol::legacy::LEGACY_NONCE_HEADER, nonce);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec());
        }
        request.send().await.context("call rein-connect")
    }

    async fn authorized(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response> {
        let response = self.authorized_any(method, path, body).await?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            bail!("rein-connect returned status {status}: {text}");
        }
        Ok(response)
    }

    /// Sends a proof-authenticated request, refreshing the token once on a
    /// 401, and returns whatever connect answered.
    async fn authorized_any(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response> {
        self.ensure_not_refused()?;
        let mut refreshed = false;
        loop {
            let token = self.fresh_access_token().await?;
            let base = self.base_url()?;
            let response = self
                .send_once(&base, method.clone(), path, body.as_deref(), &[], &token)
                .await?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed {
                refreshed = true;
                self.refresh().await?;
                continue;
            }
            return Ok(response);
        }
    }

    /// The stored session, while it is still `session`
    /// ([`super::SessionIdentity::sync_session`]); [`SessionChanged`] once
    /// it is another one or none.
    fn credentials_of(&self, session: &str) -> Result<Credentials> {
        match self.credentials() {
            Some(credentials) if credentials.identity().sync_session() == session => {
                Ok(credentials)
            }
            _ => Err(SessionChanged.into()),
        }
    }

    /// [`Self::authorized_any`] for one session only (ADR-135): the request
    /// goes out with that session's token to its rein-connect, and the
    /// token refresh and the retry after a 401 happen only while it is
    /// still the session stored. Once another one is (a sign-in to another
    /// account, a sign-out), it fails with [`SessionChanged`]: nothing is
    /// ever sent, refreshed or retried as the new session.
    async fn authorized_as(
        &self,
        session: &str,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        headers: &[(&'static str, String)],
    ) -> Result<reqwest::Response> {
        self.ensure_not_refused()?;
        let mut refreshed = false;
        loop {
            let credentials = self.credentials_of(session)?;
            let token = if credentials.expires_within(REFRESH_SKEW_SECS) {
                self.refresh_from(credentials.clone()).await?.access_token
            } else {
                credentials.access_token.clone()
            };
            let base = credentials.connect_url.trim_end_matches('/');
            let response = self
                .send_once(base, method.clone(), path, body.as_deref(), headers, &token)
                .await?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed {
                refreshed = true;
                self.refresh_from(self.credentials_of(session)?).await?;
                continue;
            }
            return Ok(response);
        }
    }

    /// An account-limits call (ADR-065): 404 from a connect that predates
    /// the routes is [`RemoteError::Unsupported`]; nothing from the body is
    /// kept but the parsed reply.
    async fn account_limits_call(
        &self,
        method: Method,
        body: Option<Vec<u8>>,
    ) -> std::result::Result<reqwest::Response, RemoteError> {
        if !self.is_logged_in() {
            return Err(RemoteError::SignedOut);
        }
        let response = self
            .authorized_any(method, ACCOUNT_LIMITS_PATH, body)
            .await
            .map_err(|error| account_limits_failure(&error))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(RemoteError::Unsupported);
        }
        if !status.is_success() {
            return Err(RemoteError::Failed(format!(
                "rein-connect answered HTTP {}",
                status.as_u16()
            )));
        }
        Ok(response)
    }

    async fn authorized_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T> {
        let bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .context("serialise request body")?;
        let response = self.authorized(method, path, bytes).await?;
        response
            .json::<T>()
            .await
            .context("decode the rein-connect response")
    }

    async fn authorized_empty(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<()> {
        let bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .context("serialise request body")?;
        self.authorized(method, path, bytes).await?;
        Ok(())
    }
}

/// Connect's account-limits route (ADR-065).
const ACCOUNT_LIMITS_PATH: &str = "/v1/account-limits";

/// Reads each machine on its own, so one value from a newer connect or daemon
/// (a host kind this build does not know) does not hide every computer.
///
/// A secondary host this build cannot read is left out: it is not the
/// daemon's own host, so it never decides whether the machine is switched on.
/// The machine's main host (the first `kind = host` entry, else the first
/// entry, as [`rein_protocol::MachineSummary::main_host`] picks it) keeps its
/// place and its switch even when its kind is unknown: it is read as the main
/// host, with its id, name, distribution and `enabled` as sent, so a switched-off
/// machine stays switched off (ADR-057) and this daemon's own switches are not
/// cleared. A main host whose name or id cannot be read leaves the whole
/// machine out, which is the closed side: it is not a peer, and this daemon
/// does not apply switches from it.
pub(crate) fn lenient_machines(
    machines: Vec<serde_json::Value>,
) -> Vec<rein_protocol::MachineSummary> {
    let mut skipped_machines = 0usize;
    let mut skipped_hosts = 0usize;
    let list = machines
        .into_iter()
        .filter_map(|mut machine| {
            let hosts = match machine.as_object_mut().map(|object| object.remove("hosts")) {
                Some(Some(serde_json::Value::Array(hosts))) => hosts,
                _ => Vec::new(),
            };
            if let Some(object) = machine.as_object_mut() {
                object.insert("hosts".into(), serde_json::Value::Array(Vec::new()));
            }
            let Ok(mut summary) = serde_json::from_value::<rein_protocol::MachineSummary>(machine)
            else {
                skipped_machines += 1;
                return None;
            };
            let primary = hosts
                .iter()
                .position(|host| {
                    host.get("kind").and_then(serde_json::Value::as_str) == Some("host")
                })
                .or_else(|| (!hosts.is_empty()).then_some(0));
            let mut read = Vec::with_capacity(hosts.len());
            for (index, host) in hosts.into_iter().enumerate() {
                if let Ok(host) = serde_json::from_value::<rein_protocol::MachineHost>(host.clone())
                {
                    read.push(host);
                } else if Some(index) == primary {
                    let Some(host) = unreadable_main_host(&host) else {
                        skipped_machines += 1;
                        return None;
                    };
                    skipped_hosts += 1;
                    read.push(host);
                } else {
                    skipped_hosts += 1;
                }
            }
            summary.hosts = read;
            Some(summary)
        })
        .collect();
    note_skips("machines", skipped_machines);
    note_skips("machine hosts", skipped_hosts);
    list
}

/// A main host whose kind this build does not know, read as the main host
/// with its own switch. `enabled` that is present but not a boolean reads as
/// switched off. `None` when its id or name cannot be read.
fn unreadable_main_host(host: &serde_json::Value) -> Option<rein_protocol::MachineHost> {
    let text = |key: &str| host.get(key)?.as_str().map(str::to_owned);
    Some(rein_protocol::MachineHost {
        id: text("id")?,
        name: text("name")?,
        kind: rein_protocol::MachineHostKind::Host,
        distro: text("distro"),
        enabled: match host.get("enabled") {
            None | Some(serde_json::Value::Null) => true,
            Some(value) => value.as_bool().unwrap_or(false),
        },
    })
}

/// Reads `/v1/me` leaving out a device this build cannot read (a device kind
/// a newer connect added), instead of failing the whole answer: peer
/// discovery and the session check read the rest. A device of an unknown kind
/// is never a daemon, so it is never a peer.
pub(crate) fn lenient_me(mut value: serde_json::Value) -> Result<ConnectMeResponse> {
    let mut skipped = 0usize;
    if let Some(serde_json::Value::Array(devices)) = value.get_mut("devices") {
        devices.retain(|device| {
            let readable =
                serde_json::from_value::<rein_protocol::ConnectDevice>(device.clone()).is_ok();
            skipped += usize::from(!readable);
            readable
        });
    }
    note_skips("account devices", skipped);
    serde_json::from_value(value).context("decode the rein-connect response")
}

/// Logs how many entries of one list a lenient read left out, once per
/// change, so a refresh every few minutes does not repeat the line. Only the
/// count is logged, never a name or other value from the payload.
fn note_skips(list: &'static str, skipped: usize) {
    static LAST: std::sync::Mutex<Vec<(&'static str, usize)>> = std::sync::Mutex::new(Vec::new());
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = last
        .iter()
        .find(|(name, _)| *name == list)
        .map_or(0, |(_, count)| *count);
    if previous == skipped {
        return;
    }
    last.retain(|(name, _)| *name != list);
    last.push((list, skipped));
    drop(last);
    if skipped > 0 {
        tracing::warn!(
            list,
            skipped,
            "left out entries this rein cannot read (another computer or rein-connect is newer)"
        );
    }
}

/// Fixed words for a failed account-limits call, which the service logs.
///
/// Only a status number survives: a refresh's error body, a transport error
/// (which names the URL) or any other text from connect is dropped, so a
/// gateway that echoes a token or a credential-bearing URL never reaches the
/// log.
fn account_limits_failure(error: &anyhow::Error) -> RemoteError {
    if let Some(status) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConnectStatusError>())
    {
        return RemoteError::Failed(format!(
            "rein-connect answered HTTP {} to a session refresh",
            status.status().as_u16()
        ));
    }
    if let Some(cause) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
    {
        return RemoteError::Failed(
            if cause.is_timeout() {
                "rein-connect did not answer in time"
            } else if cause.is_decode() {
                "rein-connect sent an unreadable reply"
            } else {
                "could not reach rein-connect"
            }
            .into(),
        );
    }
    RemoteError::Failed("the rein-connect session could not be used".into())
}

#[async_trait::async_trait]
impl RemoteLimits for ConnectClient {
    fn machine_id(&self) -> Option<String> {
        ConnectClient::machine_id(self)
    }

    async fn push(&self, report: &AccountLimitsReport) -> std::result::Result<(), RemoteError> {
        let body = serde_json::to_vec(report)
            .map_err(|_| RemoteError::Failed("could not encode this machine's limits".into()))?;
        self.account_limits_call(Method::PUT, Some(body)).await?;
        Ok(())
    }

    async fn fetch(&self) -> std::result::Result<Vec<AccountLimitsMachineSnapshot>, RemoteError> {
        let response = self.account_limits_call(Method::GET, None).await?;
        let unreadable = || RemoteError::Failed("rein-connect sent an unreadable reply".into());
        let bytes = response.bytes().await.map_err(|_| unreadable())?;
        // A computer on a newer rein may report a harness, state or window
        // kind this build does not know: leave out only those items, so the
        // other computers' limits still show.
        let (snapshots, skips) =
            AccountLimitsSnapshots::from_slice_lenient(&bytes).map_err(|_| unreadable())?;
        note_skips("account-limit machines", skips.machines);
        note_skips("account-limit items", skips.items);
        Ok(snapshots.machines)
    }
}

/// A skill sync failure as the skill service reads it: the account's sync
/// switch being off and the session having changed are their own states
/// (ADR-135), anything else is "offline".
fn skill_sync_error(error: &anyhow::Error) -> rein_skills::SkillError {
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<SessionChanged>().is_some())
    {
        return rein_skills::SkillError::SessionChanged;
    }
    let off = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConnectStatusError>())
        .is_some_and(|status| status.code() == Some(rein_protocol::LIBRARY_SYNC_OFF));
    if off {
        rein_skills::SkillError::SyncOff
    } else {
        rein_skills::SkillError::Sync(error.to_string())
    }
}

#[async_trait::async_trait]
impl rein_skills::SkillSyncApi for ConnectClient {
    /// The stored session's [`super::SessionIdentity::sync_session`],
    /// re-read from disk first, so a `reind login` or `reind logout` in
    /// another process is seen.
    fn session(&self) -> Option<String> {
        self.reload_credentials();
        self.credentials()
            .map(|credentials| credentials.identity().sync_session())
    }

    async fn push(
        &self,
        session: &str,
        request: rein_protocol::SkillSyncPush,
        revision: Option<i64>,
    ) -> std::result::Result<rein_protocol::SkillSyncPushResponse, rein_skills::SkillError> {
        self.skills_push(session, &request, revision)
            .await
            .map_err(|error| skill_sync_error(&error))
    }

    async fn pull(
        &self,
        session: &str,
        request: rein_protocol::SkillSyncPull,
    ) -> std::result::Result<rein_protocol::SkillSyncPullResponse, rein_skills::SkillError> {
        self.skills_pull(session, &request)
            .await
            .map_err(|error| skill_sync_error(&error))
    }

    /// The account's sync switch, read now (ADR-135).
    async fn library_sync(
        &self,
        session: &str,
    ) -> std::result::Result<rein_skills::LibrarySwitch, rein_skills::SkillError> {
        ConnectClient::library_sync(self, session)
            .await
            .map_err(|error| skill_sync_error(&error))
    }
}

/// An MCP sync failure as the sync reads it (ADR-136): the same states as
/// skills, and a connect without the MCP routes is told apart.
fn mcp_sync_error(error: &anyhow::Error) -> rein_mcp::sync::SyncError {
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<SessionChanged>().is_some())
    {
        return rein_mcp::sync::SyncError::SessionChanged;
    }
    let status = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConnectStatusError>());
    match status {
        Some(status) if status.code() == Some(rein_protocol::LIBRARY_SYNC_OFF) => {
            rein_mcp::sync::SyncError::Off
        }
        Some(status)
            if matches!(
                status.status(),
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
            ) =>
        {
            rein_mcp::sync::SyncError::Unsupported
        }
        _ => rein_mcp::sync::SyncError::Failed(error.to_string()),
    }
}

#[async_trait::async_trait]
impl rein_mcp::sync::McpSyncApi for ConnectClient {
    fn session(&self) -> Option<String> {
        rein_skills::SkillSyncApi::session(self)
    }

    fn account(&self, session: &str) -> Option<rein_mcp::sync::SyncAccount> {
        let credentials = self.credentials_of(session).ok()?;
        Some(rein_mcp::sync::SyncAccount {
            user_id: credentials.user_id.clone(),
            device_id: credentials.device_id.clone(),
        })
    }

    async fn devices(
        &self,
        session: &str,
    ) -> std::result::Result<Vec<rein_mcp::sync::SyncDevice>, rein_mcp::sync::SyncError> {
        let response = self
            .authorized_as(session, Method::GET, "/v1/me", None, &[])
            .await
            .map_err(|error| mcp_sync_error(&error))?;
        let me: ConnectMeResponse = decode(response, "the account")
            .await
            .map_err(|error| mcp_sync_error(&error))?;
        Ok(rein_mcp::sync::sync_devices(me))
    }

    async fn library_sync(
        &self,
        session: &str,
    ) -> std::result::Result<rein_skills::LibrarySwitch, rein_mcp::sync::SyncError> {
        ConnectClient::library_sync(self, session)
            .await
            .map_err(|error| mcp_sync_error(&error))
    }

    async fn push(
        &self,
        session: &str,
        request: rein_protocol::McpSyncPush,
        revision: Option<i64>,
    ) -> std::result::Result<rein_protocol::McpSyncPushResponse, rein_mcp::sync::SyncError> {
        let body = serde_json::to_vec(&request)
            .map_err(|error| rein_mcp::sync::SyncError::Local(error.to_string()))?;
        let headers: Vec<(&'static str, String)> = revision
            .map(|revision| {
                (
                    rein_protocol::LIBRARY_SYNC_REVISION_HEADER,
                    revision.to_string(),
                )
            })
            .into_iter()
            .collect();
        let response = self
            .authorized_as(
                session,
                Method::POST,
                "/v1/mcp/sync/push",
                Some(body),
                &headers,
            )
            .await
            .map_err(|error| mcp_sync_error(&error))?;
        decode(response, "the MCP push")
            .await
            .map_err(|error| mcp_sync_error(&error))
    }

    async fn pull(
        &self,
        session: &str,
        request: rein_protocol::McpSyncPull,
    ) -> std::result::Result<rein_protocol::McpSyncPullResponse, rein_mcp::sync::SyncError> {
        let body = serde_json::to_vec(&request)
            .map_err(|error| rein_mcp::sync::SyncError::Local(error.to_string()))?;
        let response = self
            .authorized_as(session, Method::POST, "/v1/mcp/sync/pull", Some(body), &[])
            .await
            .map_err(|error| mcp_sync_error(&error))?;
        decode(response, "the MCP pull")
            .await
            .map_err(|error| mcp_sync_error(&error))
    }
}

/// The vault's way out to rein-connect (ADR-249): one authorized request as
/// one Connect session, and that session's account. Kept here because it
/// needs the session-scoped token handling; the vault worker owns the rest.
impl ConnectClient {
    /// `(connect_url, user_id, device_id)` of `session`, while it is the one
    /// signed in.
    pub(crate) fn vault_account(&self, session: &str) -> Option<(String, String, String)> {
        let credentials = self.credentials_of(session).ok()?;
        Some((
            credentials.connect_url.clone(),
            credentials.user_id.clone(),
            credentials.device_id.clone(),
        ))
    }

    /// Sends one `/v1/vault/*` request as `session` and returns the answer
    /// whatever its status; the vault client reads it.
    pub(crate) async fn vault_send(
        &self,
        session: &str,
        request: rein_vault::client::VaultRequest,
    ) -> std::result::Result<rein_vault::client::VaultResponse, rein_vault::client::ClientError>
    {
        let method = match request.method {
            rein_vault::client::Method::Get => Method::GET,
            rein_vault::client::Method::Post => Method::POST,
            rein_vault::client::Method::Put => Method::PUT,
        };
        let response = self
            .authorized_as(
                session,
                method,
                request.path,
                request.body,
                &request.headers,
            )
            .await
            .map_err(|error| rein_vault::client::ClientError::Unreachable(error.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|error| rein_vault::client::ClientError::Unreachable(error.to_string()))?;
        Ok(rein_vault::client::VaultResponse {
            status,
            body: body.to_vec(),
        })
    }
}

/// The name a computer signs in under when no `--name` was given (ADR-141):
/// the one a person gave it, or else its host name, the Windows computer's
/// inside WSL, as before computer names. A WSL distribution's name is the
/// same on every PC ("Ubuntu"), so it is not what tells computers apart on
/// rein-connect; the first reconcile treats the host name as no name
/// (`computer_name::reconcile`) and pushes the distribution's.
fn sign_in_name(data_dir: &std::path::Path) -> String {
    crate::computer_name::read(data_dir)
        .ok()
        .and_then(|stored| stored.name)
        .unwrap_or_else(hosts::hostname)
}

async fn decode<T: DeserializeOwned>(response: reqwest::Response, what: &str) -> Result<T> {
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let code = serde_json::from_str::<rein_protocol::ConnectErrorBody>(&body)
            .ok()
            .map(|error| error.code);
        return Err(ConnectStatusError {
            what: what.to_owned(),
            status,
            code,
            body,
        }
        .into());
    }
    response
        .json::<T>()
        .await
        .with_context(|| format!("decode the response from {what}"))
}

fn random_nonce() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_transport::keys::load_or_create;

    /// A computer nobody named signs in under its host name, the Windows
    /// computer's inside WSL, which tells PCs apart where a distribution's
    /// name does not (ADR-141).
    #[test]
    fn a_computer_signs_in_under_its_own_name_or_its_host_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(sign_in_name(dir.path()), hosts::hostname());
        crate::computer_name::rename_on_disk(dir.path(), Some("Studio".into())).unwrap();
        assert_eq!(sign_in_name(dir.path()), "Studio");
        crate::computer_name::rename_on_disk(dir.path(), None).unwrap();
        assert_eq!(sign_in_name(dir.path()), hosts::hostname());
    }

    #[test]
    fn proof_binds_method_path_timestamp_and_nonce() {
        let identity = DeviceIdentity::generate().unwrap();
        let client = ConnectClient::new(
            "/tmp/rein-connect-test",
            identity.clone(),
            ProofKey::ephemeral(identity.clone()),
        )
        .unwrap();
        let (signature, timestamp, nonce) = client.proof_headers(&Method::GET, "/v1/me");
        let canonical = format!(
            "{}\nGET\n/v1/me\n{timestamp}\n{nonce}",
            rein_protocol::legacy::LEGACY_DPOP_DOMAIN
        );
        let bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
        let signature: [u8; 64] = bytes.try_into().unwrap();
        DeviceIdentity::verify(&identity.public(), canonical.as_bytes(), &signature).unwrap();
    }

    #[test]
    fn sync_off_on_the_account_is_its_own_skill_state() {
        let off = anyhow::Error::from(ConnectStatusError::for_test(
            403,
            Some(rein_protocol::LIBRARY_SYNC_OFF),
        ));
        assert!(matches!(
            skill_sync_error(&off),
            rein_skills::SkillError::SyncOff
        ));
        let disabled =
            anyhow::Error::from(ConnectStatusError::for_test(403, Some("host_disabled")));
        assert!(matches!(
            skill_sync_error(&disabled),
            rein_skills::SkillError::Sync(_)
        ));
    }

    /// A signed-in client of a local stand-in for rein-connect.
    async fn client_of(router: axum::Router) -> (tempfile::TempDir, ConnectClient) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let dir = tempfile::tempdir().unwrap();
        let token = |label: &str| format!("{label}-{}", uuid::Uuid::now_v7().simple());
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: url,
            user_id: "user-1".into(),
            device_id: "device-1".into(),
            machine_id: "machine-1".into(),
            access_token: token("access"),
            refresh_token: token("refresh"),
            expires_at: Utc::now().timestamp() + 600,
            token_type: "Bearer".into(),
        }
        .save(dir.path())
        .unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let client =
            ConnectClient::new(dir.path(), identity.clone(), ProofKey::ephemeral(identity))
                .unwrap();
        (dir, client)
    }

    #[tokio::test]
    async fn discovery_uses_one_request_or_reuses_the_old_relays_machine_list() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        for legacy in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let router = Router::new().route("/v1/machines", get(move |uri: axum::http::Uri| async move {
                assert_eq!(uri.query(), Some("peers=true"));
                let machines = json!([{"id":"m", "name":"renamed","online":true,"hosts":[],"daemon_device_id":"d"}]);
                Json(if legacy { machines } else { json!({"machines":machines,"keys":{"d":"key"}}) })
            })).route("/v1/me", get(move || {
                count.fetch_add(1, Ordering::Relaxed);
                async {
                    Json(json!({"user":{"id":"u"},"devices":[{
                        "id":"d","name":"daemon","kind":"daemon","machine_id":"m",
                        "noise_static_public_key":"key","proof_public_key":"proof","created_at":Utc::now()
                    }]}))
                }
            }));
            let (_dir, client) = client_of(router).await;
            let (machines, keys) = client.peer_machines().await.unwrap();
            assert_eq!(machines[0].name, "renamed");
            assert_eq!(keys["m"], ("d".into(), "key".into()));
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(legacy));
        }
    }

    // ADR-135 round 3: right before a push the daemon reads the switch and
    // its revision; the push carries that revision; connect refusing it as
    // off reaches the skill service as "sync is off" (the plain-text error
    // it used to be read as "offline"). A relay without the read predates
    // the switch and always syncs.
    #[tokio::test]
    async fn a_push_carries_the_switch_revision_and_a_refusal_reads_as_off() {
        use rein_skills::SkillSyncApi as _;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let router = axum::Router::new()
            .route(
                "/v1/me/library-sync",
                axum::routing::get(|| async {
                    axum::Json(rein_protocol::LibrarySyncResponse {
                        library_sync: true,
                        revision: 4,
                    })
                }),
            )
            .route(
                "/v1/skills/sync/push",
                axum::routing::post({
                    let seen = std::sync::Arc::clone(&seen);
                    move |headers: axum::http::HeaderMap| async move {
                        *seen.lock().unwrap() = headers
                            .get(rein_protocol::LIBRARY_SYNC_REVISION_HEADER)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned);
                        (
                            axum::http::StatusCode::FORBIDDEN,
                            axum::Json(rein_protocol::ConnectErrorBody::new(
                                rein_protocol::LIBRARY_SYNC_OFF,
                                "sync is off",
                                None,
                            )),
                        )
                    }
                }),
            );
        let (_dir, client) = client_of(router).await;
        let session = client.session().expect("signed in");
        let switch = rein_skills::SkillSyncApi::library_sync(&client, &session)
            .await
            .unwrap();
        assert_eq!(
            switch,
            rein_skills::LibrarySwitch {
                on: true,
                revision: Some(4)
            }
        );
        let refused = rein_skills::SkillSyncApi::push(
            &client,
            &session,
            rein_protocol::SkillSyncPush {
                entries: Vec::new(),
            },
            switch.revision,
        )
        .await;
        assert!(
            matches!(refused, Err(rein_skills::SkillError::SyncOff)),
            "{refused:?}"
        );
        assert_eq!(seen.lock().unwrap().as_deref(), Some("4"));

        let (_old_dir, old_relay) = client_of(axum::Router::new()).await;
        let old_session = old_relay.session().expect("signed in");
        assert_eq!(
            rein_skills::SkillSyncApi::library_sync(&old_relay, &old_session)
                .await
                .unwrap(),
            rein_skills::LibrarySwitch::ALWAYS_ON
        );
    }

    // GPT round 5 P0 (ADR-135 rule 1): a push prepared for account A gets a
    // 401 after the daemon loaded account B's session. The refresh and the
    // retry belonged to whichever session was stored by then, so A's
    // skills went to B. A sync's requests now belong to the session it
    // started with: the push ends as "session changed", and nothing is
    // refreshed or sent as B.
    #[tokio::test]
    async fn a_push_for_one_account_is_never_retried_as_another() {
        a_push_is_never_retried_after(|current| Credentials {
            user_id: "user-2".into(),
            device_id: "device-2".into(),
            access_token: ["access", "b"].join("-"),
            refresh_token: ["refresh", "b"].join("-"),
            sign_in_id: Credentials::new_sign_in_id(),
            ..current
        })
        .await;
    }

    // GPT round 6 P1 (ADR-135 rule 1): signing in again to the same
    // account keeps this computer's device id (rein-connect reuses the
    // device for its proof key), so a session named by device and account
    // let a push from the old sign-in retry with the new sign-in's token
    // and keep the old sign-in's sync state. Each approved grant now has
    // its own sign-in id, and the old sign-in's push ends there.
    #[tokio::test]
    async fn a_push_is_never_retried_with_a_new_sign_in_to_the_same_account() {
        a_push_is_never_retried_after(|current| Credentials {
            access_token: ["access", "again"].join("-"),
            refresh_token: ["refresh", "again"].join("-"),
            sign_in_id: Credentials::new_sign_in_id(),
            ..current
        })
        .await;
    }

    /// A push goes out for the stored session; while it is out the daemon
    /// loads `next(stored)` (a `reind login` in another process) and the
    /// push gets a 401. Nothing is refreshed or sent as the new session.
    async fn a_push_is_never_retried_after(next: fn(Credentials) -> Credentials) {
        use rein_skills::SkillSyncApi as _;
        let held: std::sync::Arc<std::sync::OnceLock<(PathBuf, std::sync::Arc<ConnectClient>)>> =
            std::sync::Arc::default();
        let pushes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let refreshes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let router = axum::Router::new()
            .route(
                "/v1/skills/sync/push",
                axum::routing::post({
                    let held = std::sync::Arc::clone(&held);
                    let pushes = std::sync::Arc::clone(&pushes);
                    move |headers: axum::http::HeaderMap| async move {
                        let bearer = headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default()
                            .to_owned();
                        pushes.lock().unwrap().push(bearer);
                        // While A's push is out, the daemon loads the next
                        // session, and A's token is refused.
                        let (dir, client) = held.get().expect("client");
                        let current = client.credentials().expect("signed in");
                        next(current).save(dir).unwrap();
                        assert!(client.reload_credentials());
                        axum::http::StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/v1/auth/refresh",
                axum::routing::post({
                    let refreshes = std::sync::Arc::clone(&refreshes);
                    move || async move {
                        refreshes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        axum::Json(serde_json::json!({
                            "access_token": (["access", "b", "2"].join("-")),
                            "refresh_token": (["refresh", "b", "2"].join("-")),
                            "expires_in": 600,
                            "token_type": "Bearer",
                        }))
                    }
                }),
            );
        let (dir, client) = client_of(router).await;
        let client = std::sync::Arc::new(client);
        held.set((dir.path().to_path_buf(), std::sync::Arc::clone(&client)))
            .unwrap_or_else(|_| unreachable!());
        let session_a = client.session().expect("signed in as A");
        let token_a = client.credentials().unwrap().access_token;

        let pushed = rein_skills::SkillSyncApi::push(
            client.as_ref(),
            &session_a,
            rein_protocol::SkillSyncPush {
                entries: Vec::new(),
            },
            None,
        )
        .await;

        assert!(
            matches!(pushed, Err(rein_skills::SkillError::SessionChanged)),
            "{pushed:?}"
        );
        assert_eq!(
            *pushes.lock().unwrap(),
            vec![format!("Bearer {token_a}")],
            "only A's push went out, once"
        );
        assert_eq!(
            refreshes.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "B's session is not refreshed for A's push"
        );
        assert_ne!(client.session().as_deref(), Some(session_a.as_str()));
        // The switch read and the pull of A's sync end the same way.
        assert!(matches!(
            client.library_sync(&session_a).await,
            Err(error) if error.downcast_ref::<SessionChanged>().is_some()
        ));
        assert!(matches!(
            client
                .pull(&session_a, rein_protocol::SkillSyncPull { since: None })
                .await,
            Err(rein_skills::SkillError::SessionChanged)
        ));
        assert_eq!(pushes.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_client_without_credentials_is_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let client =
            ConnectClient::new(dir.path(), identity.clone(), ProofKey::ephemeral(identity))
                .unwrap();
        assert!(!client.is_logged_in());
        assert!(client.machine_id().is_none());
    }

    // Regression: skill sync read the session once, when the daemon started.
    // `reind login` runs in another process, so a sign-in after startup kept
    // the Skills screen saying the daemon was not signed in.
    #[test]
    fn skill_sync_sees_a_session_stored_by_another_process() {
        use rein_skills::SkillSyncApi as _;
        let dir = tempfile::tempdir().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let daemon =
            ConnectClient::new(dir.path(), identity.clone(), ProofKey::ephemeral(identity))
                .unwrap();
        assert!(daemon.session().is_none());

        // What `reind login` writes from its own process.
        let token = |label: &str| format!("{label}-{}", uuid::Uuid::now_v7().simple());
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.example.com".into(),
            user_id: "user-1".into(),
            device_id: "device-1".into(),
            machine_id: "machine-1".into(),
            access_token: token("access"),
            refresh_token: token("refresh"),
            expires_at: Utc::now().timestamp() + 600,
            token_type: "Bearer".into(),
        }
        .save(dir.path())
        .unwrap();
        assert!(daemon.session().is_some());
        assert_eq!(daemon.machine_id().as_deref(), Some("machine-1"));
        assert_eq!(
            daemon.public_base_url().as_deref(),
            Some("https://connect.example.com")
        );

        // And what `reind logout` removes.
        Credentials::remove(dir.path()).unwrap();
        assert!(daemon.session().is_none());
    }

    // P1 (#7): after connect revoked this device, `reind login` (another
    // process) rotates the proof key and stores a new session. The running
    // daemon must sign with the new key, not just see the new session.
    #[test]
    fn a_relogin_after_revocation_switches_to_the_rotated_proof_key() {
        use rein_skills::SkillSyncApi as _;
        let dir = tempfile::tempdir().unwrap();
        let transport = dir.path().join("transport.key");
        let proof_path = dir.path().join("connect.key");
        let identity = DeviceIdentity::generate().unwrap();
        FileKeyStore::new(&transport).store(&identity).unwrap();
        let daemon = ConnectClient::new(
            dir.path(),
            identity.clone(),
            ProofKey::load(&proof_path, &transport).unwrap(),
        )
        .unwrap();
        let old_key = daemon.proof_public_key();

        // The CLI's own client, as `reind login` builds it.
        let cli = ProofKey::load(&proof_path, &transport).unwrap();
        cli.rotate().unwrap();
        let rotated = cli.current().public().signing_public;
        assert_ne!(rotated, old_key);
        let token = |label: &str| format!("{label}-{}", uuid::Uuid::now_v7().simple());
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.example.com".into(),
            user_id: "user-1".into(),
            device_id: "device-2".into(),
            machine_id: "machine-1".into(),
            access_token: token("access"),
            refresh_token: token("refresh"),
            expires_at: Utc::now().timestamp() + 600,
            token_type: "Bearer".into(),
        }
        .save(dir.path())
        .unwrap();

        assert!(daemon.session().is_some());
        assert_eq!(daemon.proof_public_key(), rotated);
    }

    fn stored(path: &Path) -> DeviceIdentity {
        FileKeyStore::new(path)
            .load()
            .unwrap()
            .expect("a stored identity")
    }

    #[test]
    fn the_first_load_seeds_the_proof_key_from_the_transport_identity() {
        let dir = tempfile::tempdir().unwrap();
        let transport_path = dir.path().join("transport-identity");
        let connect_path = dir.path().join("connect-identity");
        let transport = load_or_create(&FileKeyStore::new(&transport_path)).unwrap();

        let proof = ProofKey::load(&connect_path, &transport_path).unwrap();

        // An already registered daemon keeps its proof key and its session.
        assert_eq!(proof.current().public(), transport.public());
        assert_eq!(stored(&connect_path).public(), transport.public());
        // The seed went through a staged file that was renamed into place.
        assert!(!dir.path().join("connect-identity.new").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&connect_path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Later loads read the connect identity itself.
        let again = ProofKey::load(&connect_path, &transport_path).unwrap();
        assert_eq!(again.current().public(), transport.public());
    }

    #[test]
    fn a_fresh_data_dir_gets_its_own_proof_key() {
        let dir = tempfile::tempdir().unwrap();
        let connect_path = dir.path().join("connect-identity");
        let proof = ProofKey::load(&connect_path, &dir.path().join("transport-identity")).unwrap();
        assert_eq!(stored(&connect_path).public(), proof.current().public());
    }

    #[test]
    fn rotation_replaces_only_the_proof_key() {
        let dir = tempfile::tempdir().unwrap();
        let transport_path = dir.path().join("transport-identity");
        let connect_path = dir.path().join("connect-identity");
        let transport = load_or_create(&FileKeyStore::new(&transport_path)).unwrap();
        let client = ConnectClient::new(
            dir.path(),
            transport.clone(),
            ProofKey::load(&connect_path, &transport_path).unwrap(),
        )
        .unwrap();
        let before = client.proof_public_key();

        client.proof_key.rotate().unwrap();

        assert_ne!(client.proof_public_key(), before);
        assert_eq!(
            stored(&connect_path).public().signing_public,
            client.proof_public_key(),
            "the new key is what a restart loads"
        );
        assert!(!dir.path().join("connect-identity.new").exists());
        // The Noise key every paired client pins does not move.
        assert_eq!(client.identity().public(), transport.public());
        assert_eq!(stored(&transport_path).public(), transport.public());
    }

    #[tokio::test]
    async fn a_revoked_proof_key_is_replaced_and_the_start_retried_once() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        /// Refuses the first start as revoked and accepts the next.
        struct RefuseTheFirstKey(std::sync::atomic::AtomicUsize);

        impl Respond for RefuseTheFirstKey {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    return ResponseTemplate::new(403).set_body_json(serde_json::json!({
                        "code": "device_revoked",
                        "message": "device was revoked; register a new key",
                        "hint": null,
                    }));
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "grant_id": "grant-1",
                    "user_code": "ABCD-EFGH",
                    "verification_uri": "https://id.example/device",
                    "verification_uri_complete": null,
                    "expires_in": 600,
                    "interval": 5,
                }))
            }
        }

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(RefuseTheFirstKey(Default::default()))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let transport_path = dir.path().join("transport-identity");
        let transport = load_or_create(&FileKeyStore::new(&transport_path)).unwrap();
        let client = ConnectClient::new(
            dir.path(),
            transport.clone(),
            ProofKey::load(dir.path().join("connect-identity"), &transport_path).unwrap(),
        )
        .unwrap();
        let old_proof = client.proof_public_key();

        let (grant_id, _) = client
            .start_device_grant(&server.uri(), "orbitid", Some("atlas"))
            .await
            .expect("the retry with a new key starts the grant");

        assert_eq!(grant_id, "grant-1");
        let seen: Vec<DeviceRegistration> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                serde_json::from_slice::<DeviceGrantStartRequest>(&request.body)
                    .unwrap()
                    .device
            })
            .collect();
        assert_eq!(seen.len(), 2, "exactly one retry");
        assert_eq!(seen[0].proof_public_key, URL_SAFE_NO_PAD.encode(old_proof));
        assert_eq!(
            seen[1].proof_public_key,
            URL_SAFE_NO_PAD.encode(client.proof_public_key())
        );
        assert_ne!(seen[0].proof_public_key, seen[1].proof_public_key);
        let noise = Some(URL_SAFE_NO_PAD.encode(transport.public().noise_public));
        assert_eq!(seen[0].noise_static_public_key, noise);
        assert_eq!(seen[1].noise_static_public_key, noise);
    }

    /// A client signed in to `server` as machine `m-1`.
    fn signed_in_client(dir: &Path, server: &str) -> ConnectClient {
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: server.to_owned(),
            user_id: "u-1".into(),
            device_id: "d-1".into(),
            machine_id: "m-1".into(),
            access_token: ["access", "fixture"].join("-"),
            refresh_token: ["refresh", "fixture"].join("-"),
            expires_at: Utc::now().timestamp() + 3600,
            token_type: "Bearer".into(),
        }
        .save(dir)
        .expect("save credentials");
        let transport_path = dir.join("transport-identity");
        let transport = load_or_create(&FileKeyStore::new(&transport_path)).unwrap();
        ConnectClient::new(
            dir,
            transport,
            ProofKey::load(dir.join("connect-identity"), &transport_path).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn account_limits_degrade_cleanly_against_an_older_or_failing_connect() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let report = AccountLimitsReport::default();

        // Signed out: connect is never called.
        let dir = tempfile::tempdir().unwrap();
        let transport_path = dir.path().join("transport-identity");
        let transport = load_or_create(&FileKeyStore::new(&transport_path)).unwrap();
        let signed_out = ConnectClient::new(
            dir.path(),
            transport,
            ProofKey::load(dir.path().join("connect-identity"), &transport_path).unwrap(),
        )
        .unwrap();
        assert_eq!(RemoteLimits::machine_id(&signed_out), None);
        assert_eq!(
            RemoteLimits::fetch(&signed_out).await,
            Err(RemoteError::SignedOut)
        );

        // An older connect without the routes answers 404.
        let older = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), &older.uri());
        assert_eq!(RemoteLimits::machine_id(&client), Some("m-1".into()));
        assert_eq!(
            RemoteLimits::push(&client, &report).await,
            Err(RemoteError::Unsupported)
        );
        assert_eq!(
            RemoteLimits::fetch(&client).await,
            Err(RemoteError::Unsupported)
        );

        // A failing connect names only the status.
        let failing = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/account-limits"))
            .respond_with(ResponseTemplate::new(502).set_body_string("upstream detail"))
            .mount(&failing)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), &failing.uri());
        assert_eq!(
            RemoteLimits::fetch(&client).await,
            Err(RemoteError::Failed("rein-connect answered HTTP 502".into()))
        );

        // A rejected session whose refresh fails with a body echoing a
        // secret: only the status survives, never the body.
        let sentinel = ["refresh", "SENTINEL", "0123456789"].join("-");
        let rejecting = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/account-limits"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&rejecting)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(ResponseTemplate::new(401).set_body_string(format!(
                "{{\"code\":\"invalid_grant\",\"message\":\"bad token {sentinel} at https://upstream.example/\"}}"
            )))
            .mount(&rejecting)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), &rejecting.uri());
        let error = RemoteLimits::fetch(&client).await.expect_err("refused");
        let RemoteError::Failed(text) = &error else {
            panic!("{error:?}");
        };
        assert_eq!(text, "rein-connect answered HTTP 401 to a session refresh");
        assert!(!format!("{error:?}").contains(&sentinel));

        // An unreachable connect names no URL.
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), "http://127.0.0.1:9");
        assert_eq!(
            RemoteLimits::fetch(&client).await,
            Err(RemoteError::Failed("could not reach rein-connect".into()))
        );

        // A current connect stores the push and lists every machine.
        let current = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/v1/account-limits"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&current)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/account-limits"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "machines": [{"machine_id": "m-2", "machine_name": "orion",
                              "received_at": "2026-12-02T12:00:00Z", "stale": false,
                              "report": {"sources": []}}]
            })))
            .mount(&current)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), &current.uri());
        RemoteLimits::push(&client, &report).await.expect("push");
        let machines = RemoteLimits::fetch(&client).await.expect("fetch");
        assert_eq!(machines.len(), 1);
        assert_eq!(machines[0].machine_name, "orion");
        let pushed = current.received_requests().await.unwrap();
        assert!(pushed.iter().any(|request| {
            request.headers.contains_key("x-rein-proof")
                // A 1.x relay reads only the pre-rename names (ADR-066).
                && request.headers.contains_key("x-h4rn-proof")
                && request.headers.contains_key("x-h4rn-nonce")
                && request.method == wiremock::http::Method::PUT
        }));
    }

    /// A host kind this build does not know leaves out only that host; the
    /// machine and every other machine are still listed.
    #[test]
    fn a_machine_list_with_an_unknown_host_kind_keeps_the_rest() {
        let machines = vec![
            serde_json::json!({"id": "m-1", "name": "desk", "online": true,
            "last_seen": null, "daemon_device_id": null,
            "hosts": [
                {"id": "h-1", "name": "desk", "kind": "host", "distro": null},
                {"id": "h-2", "name": "box", "kind": "container", "distro": null}
            ]}),
            serde_json::json!({"id": "m-2", "name": "laptop", "online": false,
                "last_seen": null, "daemon_device_id": null,
                "hosts": [{"id": "h-3", "name": "laptop", "kind": "host", "distro": null}]}),
            serde_json::json!({"id": "m-3"}),
        ];
        assert!(
            serde_json::from_value::<Vec<rein_protocol::MachineSummary>>(serde_json::Value::Array(
                machines.clone()
            ))
            .is_err(),
            "the strict read rejects the whole list"
        );
        let list = lenient_machines(machines);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].hosts.len(), 1);
        assert_eq!(list[0].hosts[0].id, "h-1");
        assert_eq!(list[1].name, "laptop");
    }

    /// The main host keeps its switch when its kind is unknown; an unknown
    /// secondary host is left out without deciding anything.
    #[test]
    fn an_unknown_main_host_keeps_its_switch() {
        let base = |id: &str, hosts: serde_json::Value| {
            serde_json::json!({"id": id, "name": id, "online": true, "last_seen": null,
                "daemon_device_id": null, "hosts": hosts})
        };
        let list = lenient_machines(vec![
            // A sole main host of a newer kind, switched off.
            base(
                "m-off",
                serde_json::json!([{"id": "h-1", "name": "pod", "kind": "container",
                    "distro": null, "enabled": false}]),
            ),
            // A known main host, and a newer secondary that is switched off.
            base(
                "m-on",
                serde_json::json!([
                    {"id": "h-2", "name": "desk", "kind": "host", "distro": null, "enabled": true},
                    {"id": "h-3", "name": "pod", "kind": "container", "distro": null,
                        "enabled": false}
                ]),
            ),
            // A main host of a newer kind whose switch is not a boolean.
            base(
                "m-odd",
                serde_json::json!([{"id": "h-4", "name": "pod", "kind": "container",
                    "enabled": "no"}]),
            ),
            // A main host whose name cannot be read leaves the machine out.
            base(
                "m-bad",
                serde_json::json!([{"id": "h-5", "kind": "container"}]),
            ),
        ]);
        let ids: Vec<_> = list.iter().map(|machine| machine.id.as_str()).collect();
        assert_eq!(ids, ["m-off", "m-on", "m-odd"]);

        let off = &list[0];
        assert_eq!(off.hosts.len(), 1, "the main host is kept, not emptied");
        assert_eq!(off.main_host().map(|host| host.id.as_str()), Some("h-1"));
        assert!(!off.main_host_enabled(), "a switched-off machine stays off");

        let on = &list[1];
        assert_eq!(on.hosts.len(), 1, "the unknown secondary is left out");
        assert!(
            on.main_host_enabled(),
            "a secondary never decides the machine"
        );

        assert!(!list[2].main_host_enabled(), "an unreadable switch is off");
    }

    /// A device of a kind this build does not know is left out of `/v1/me`,
    /// not the whole answer.
    #[test]
    fn an_unknown_device_kind_leaves_the_rest_of_me_readable() {
        let device = |id: &str, kind: &str| {
            serde_json::json!({"id": id, "kind": kind, "name": id, "machine_id": "m-1",
                "proof_public_key": "proof", "noise_static_public_key": null,
                "platform": null, "created_at": "2026-12-20T10:00:00Z", "last_seen": null,
                "revoked_at": null})
        };
        let me = serde_json::json!({
            "user": {"id": "user_1", "email": null, "display_name": null, "avatar_url": null},
            "devices": [device("dev-1", "daemon"), device("dev-2", "watch")]
        });
        assert!(
            serde_json::from_value::<ConnectMeResponse>(me.clone()).is_err(),
            "the strict read rejects the whole answer"
        );
        let me = lenient_me(me).expect("lenient read");
        assert_eq!(me.devices.len(), 1);
        assert_eq!(me.devices[0].id, "dev-1");
        assert!(lenient_me(serde_json::json!({"devices": []})).is_err());
    }

    /// One computer on a newer rein reports a window kind and an account
    /// state this one does not know: the fetch still answers every computer
    /// (it used to fail as "an unreadable reply"). The window shows as
    /// `other`; only the account it cannot read is left out.
    #[tokio::test]
    async fn account_limits_from_a_newer_computer_leave_the_others_readable() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let connect = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/account-limits"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "machines": [
                    {"machine_id": "m-2", "machine_name": "orion",
                     "received_at": "2026-12-02T12:00:00Z",
                     "report": {"sources": [{"id": "local", "accounts": [
                         {"id": "codex", "harness": "codex", "windows": [
                             {"id": "five_hour", "kind": "session", "used_percent": 30.0}
                         ]}
                     ]}]}},
                    {"machine_id": "m-3", "machine_name": "vega",
                     "received_at": "2026-12-02T12:00:00Z",
                     "report": {"sources": [{"id": "local", "accounts": [
                         {"id": "codex", "harness": "codex", "windows": [
                             {"id": "five_hour", "kind": "session", "used_percent": 31.0},
                             {"id": "fortnight", "kind": "fortnight", "used_percent": 2.0}
                         ]},
                         {"id": "claude_code", "harness": "claude_code", "state": "paused"}
                     ]}]}}
                ]
            })))
            .mount(&connect)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = signed_in_client(dir.path(), &connect.uri());
        let machines = RemoteLimits::fetch(&client).await.expect("fetch");
        assert_eq!(machines.len(), 2);
        assert_eq!(machines[0].machine_name, "orion");
        let vega = &machines[1].report.sources[0];
        assert_eq!(
            vega.accounts.len(),
            1,
            "only the unknown account is left out"
        );
        assert!(vega.partial, "a listing that lost an account is partial");
        let windows = &vega.accounts[0].windows;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percent, Some(31.0));
        assert_eq!(windows[1].kind, rein_protocol::LimitWindowKind::Other);
    }

    #[tokio::test]
    async fn a_refresh_that_finishes_after_a_logout_does_not_sign_back_in() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        /// Answers the refresh, but `reind logout` (another process) removes
        /// the session while the answer is on its way.
        struct LogoutMeanwhile(std::path::PathBuf);

        impl Respond for LogoutMeanwhile {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                Credentials::remove(&self.0).expect("logout");
                ResponseTemplate::new(200).set_body_json(ConnectSessionTokens {
                    access_token: ["access", "rotated"].join("-"),
                    refresh_token: ["refresh", "rotated"].join("-"),
                    expires_in: 600,
                    token_type: "Bearer".into(),
                })
            }
        }

        let server = MockServer::start().await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(LogoutMeanwhile(dir.path().to_path_buf()))
            .mount(&server)
            .await;

        let error = client.refresh().await.expect_err("the session changed");
        assert!(
            error.downcast_ref::<SessionChanged>().is_some(),
            "{error:#}"
        );
        assert!(
            Credentials::load(dir.path()).expect("read").is_none(),
            "the logout stands"
        );
        assert!(!client.is_logged_in(), "the client follows the logout");
    }

    #[tokio::test]
    async fn concurrent_refreshes_spend_the_refresh_token_once() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(ConnectSessionTokens {
                    access_token: ["access", "rotated"].join("-"),
                    refresh_token: ["refresh", "rotated"].join("-"),
                    expires_in: 600,
                    token_type: "Bearer".into(),
                }),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());

        // The relay connector and peer sync both find the token near expiry
        // and both read it before either refresh runs: holding the
        // single-flight lock makes that overlap certain, not a timing hope.
        let held = client.refreshing.lock().await;
        let (first, second, ()) = tokio::join!(client.refresh(), client.refresh(), async {
            // Both refreshes have read the session and wait on the lock.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            drop(held);
        });
        let first = first.expect("first refresh");
        let second = second.expect("the second shares the first's tokens");
        assert_eq!(first.refresh_token, second.refresh_token);
        let stored = Credentials::load(dir.path())
            .expect("read")
            .expect("stored");
        assert_eq!(stored.refresh_token, first.refresh_token);
        // A refresh keeps the sign-in, so skill sync keeps its session.
        assert_eq!(stored.sign_in_id, "sign-in-1");
        server.verify().await;
    }

    #[tokio::test]
    async fn settle_refresh_waits_for_a_refresh_in_flight_and_no_longer() {
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), "http://127.0.0.1:9");
        // Nothing in flight: it returns at once.
        let started = std::time::Instant::now();
        client.settle_refresh(Duration::from_secs(5)).await;
        assert!(started.elapsed() < Duration::from_secs(1));

        // A refresh in flight that does not finish: it gives up at the bound.
        let flight = Arc::clone(&client.refreshing).lock_owned().await;
        let started = std::time::Instant::now();
        client.settle_refresh(Duration::from_millis(50)).await;
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(50), "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");

        // Once the refresh ends, it returns at once.
        drop(flight);
        let started = std::time::Instant::now();
        client.settle_refresh(Duration::from_secs(5)).await;
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_daemon_stopping_during_a_refresh_stores_the_new_token_within_the_quit_budget() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        assert!(
            SHUTDOWN_REFRESH_WAIT <= Duration::from_millis(2_500),
            "the desktop shell kills the daemon after 2.5 s of a quit"
        );
        let rotated = ["refresh", "rotated"].join("-");
        let tokens = ConnectSessionTokens {
            access_token: ["access", "rotated"].join("-"),
            refresh_token: rotated.clone(),
            expires_in: 600,
            token_type: "Bearer".into(),
        };

        // rein-connect answers within the wait: the stop waits for the new
        // token to reach the disk.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(&tokens)
                    .set_delay(Duration::from_millis(400)),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = Arc::new(signed_in_client(dir.path(), &server.uri()));
        let refreshing = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.refresh().await })
        };
        while server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        refreshing.abort();
        client.settle_refresh(SHUTDOWN_REFRESH_WAIT).await;
        let stored = Credentials::load(dir.path())
            .expect("read")
            .expect("stored");
        assert_eq!(stored.refresh_token, rotated);

        // rein-connect hangs: the stop gives up at the bound instead of the
        // HTTP client's 20 s timeout.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(&tokens)
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = Arc::new(signed_in_client(dir.path(), &server.uri()));
        let refreshing = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.refresh().await })
        };
        while server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        refreshing.abort();
        let started = std::time::Instant::now();
        client.settle_refresh(SHUTDOWN_REFRESH_WAIT).await;
        let took = started.elapsed();
        assert!(took >= SHUTDOWN_REFRESH_WAIT, "{took:?}");
        assert!(
            took < SHUTDOWN_REFRESH_WAIT + Duration::from_secs(1),
            "{took:?}"
        );
    }

    #[tokio::test]
    async fn a_refresh_answer_teaches_the_relays_clock() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // A computer whose only traffic is the relay link: a stale proof on
        // the WebSocket upgrade makes the link refresh, and that answer is
        // the only `Date` it sees before it dials again.
        const AHEAD: i64 = 600;
        let date = (Utc::now() + chrono::Duration::seconds(AHEAD))
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("date", date.as_str())
                    .set_body_json(ConnectSessionTokens {
                        access_token: ["access", "rotated"].join("-"),
                        refresh_token: ["refresh", "rotated"].join("-"),
                        expires_in: 600,
                        token_type: "Bearer".into(),
                    }),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());

        client.refresh().await.expect("refreshed");
        let url = url::Url::parse(&client.relay_websocket_url().await.expect("url")).unwrap();
        let stamp: i64 = url
            .query_pairs()
            .find(|(name, _)| name == "timestamp")
            .expect("a timestamp")
            .1
            .parse()
            .unwrap();
        assert!(
            (stamp - (Utc::now().timestamp() + AHEAD)).abs() <= 5,
            "the next relay proof is dated with the time the refresh answer gave"
        );
        // Only a caller that reads binary data frames asks for them
        // (ADR-211): the shared URL stays JSON for the JSON-only clients.
        let asks_binary = |url: &url::Url| {
            url.query_pairs()
                .any(|(name, value)| name == "binary" && value == "1")
        };
        assert!(!asks_binary(&url), "{url}");
        let binary =
            url::Url::parse(&client.binary_relay_websocket_url().await.expect("url")).unwrap();
        assert!(asks_binary(&binary), "{binary}");
        assert!(
            binary.query_pairs().any(|(name, _)| name == "proof"),
            "the binary URL is the same authenticated URL"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_refresh_whose_caller_gives_up_still_keeps_the_rotated_token() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // rein-connect rotates the refresh token, but answers slower than
        // the caller waits (sign-in's 8 s session check against a 20 s HTTP
        // timeout): the caller is dropped while the answer is on its way.
        let server = MockServer::start().await;
        let rotated = ["refresh", "rotated"].join("-");
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(ConnectSessionTokens {
                        access_token: ["access", "rotated"].join("-"),
                        refresh_token: rotated.clone(),
                        expires_in: 600,
                        token_type: "Bearer".into(),
                    })
                    .set_delay(Duration::from_millis(600)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());

        let gave_up = tokio::time::timeout(Duration::from_millis(100), client.refresh()).await;
        assert!(gave_up.is_err(), "the caller stopped waiting");

        // The refresh finishes on its own: the spent token is replaced on
        // disk and in memory, so the next refresh sends the new one.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let stored = Credentials::load(dir.path())
                .expect("read")
                .expect("stored");
            if stored.refresh_token == rotated {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the rotated refresh token was lost with the caller"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A second caller waits for the one in flight rather than spending
        // the old token again.
        drop(client.refreshing.lock().await);
        assert_eq!(
            client.credentials().expect("signed in").refresh_token,
            rotated
        );
        server.verify().await;
    }

    #[test]
    fn the_relay_clock_is_kept_only_past_the_slack_and_without_flapping() {
        let clock = RelayClock::default();
        assert!(!clock.learn(4), "a few seconds off is left alone");
        assert_eq!(clock.offset(), 0);
        assert!(clock.learn(-600), "ten minutes behind is kept");
        assert_eq!(clock.offset(), -600);
        assert!(!clock.learn(-599), "the same reading a second later");
        assert!(!clock.learn(-602));
        assert!(clock.learn(-1200), "the clock drifted further");
        assert_eq!(clock.offset(), -1200);
        assert!(clock.learn(1), "the clock was fixed");
        assert_eq!(clock.offset(), 0);
        let now = Utc::now().timestamp();
        assert!((clock.now() - now).abs() <= 1);
    }

    #[tokio::test]
    async fn a_computer_whose_clock_drifted_signs_with_the_relays_time() {
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        /// rein-connect, whose clock is ten minutes ahead of this
        /// computer's (a WSL clock after the Windows host slept): it refuses
        /// a proof more than 60 s from its own time, and dates every answer.
        struct RelayAhead;
        const AHEAD: i64 = 600;

        impl Respond for RelayAhead {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let now = Utc::now() + chrono::Duration::seconds(AHEAD);
                let date = now.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
                let stamped = request
                    .headers
                    .get(rein_protocol::legacy::TIMESTAMP_HEADER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<i64>().ok());
                match stamped {
                    Some(stamp) if (now.timestamp() - stamp).abs() <= 60 => {
                        ResponseTemplate::new(204).insert_header("date", date.as_str())
                    }
                    _ => ResponseTemplate::new(401)
                        .insert_header("date", date.as_str())
                        .set_body_string(
                            r#"{"code":"proof_stale","message":"proof timestamp is outside the allowed window"}"#,
                        ),
                }
            }
        }

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(RelayAhead)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());

        client
            .update_addresses(vec!["relay:x".into()])
            .await
            .expect("signed again with the relay's time, at once");
        let paths = |requests: Vec<Request>| -> Vec<String> {
            requests.iter().map(|r| r.url.path().to_owned()).collect()
        };
        let seen = paths(server.received_requests().await.expect("recorded"));
        assert_eq!(
            seen,
            vec!["/v1/machines/m-1/addresses"; 2],
            "one refused proof, one accepted, and no token refresh spent on it"
        );

        // Later proofs use the relay's time from the start, the relay link's
        // too.
        client
            .update_addresses(vec!["relay:x".into()])
            .await
            .expect("accepted");
        assert_eq!(server.received_requests().await.expect("recorded").len(), 3);
        let url = url::Url::parse(&client.relay_websocket_url().await.expect("url")).unwrap();
        let stamp: i64 = url
            .query_pairs()
            .find(|(name, _)| name == "timestamp")
            .expect("a timestamp")
            .1
            .parse()
            .unwrap();
        assert!(
            (stamp - (Utc::now().timestamp() + AHEAD)).abs() <= 5,
            "the relay proof is dated with the relay's clock"
        );
    }

    #[tokio::test]
    async fn a_refused_session_stops_every_connect_call_until_a_new_sign_in() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());
        let stored = client.credentials().expect("stored");
        client.mark_refused(&stored.identity(), Some(&stored.refresh_token));
        assert!(client.is_refused());
        // Usage, presence and peer sync all go through here; none of them
        // reaches connect with the dead session.
        let error = client
            .update_addresses(vec!["relay:x".into()])
            .await
            .expect_err("refused");
        assert!(
            error.downcast_ref::<SessionRefused>().is_some(),
            "{error:#}"
        );
        assert!(client.refresh().await.is_err());
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );

        // `reind login` stores a new session: calls flow again.
        Mock::given(method("PUT"))
            .and(path_regex("^/v1/machines/.*/addresses$"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let mut fresh = client.credentials().expect("stored");
        fresh.refresh_token = ["refresh", "new", "login"].join("-");
        fresh.save(dir.path()).expect("save");
        client.reload_credentials();
        assert!(!client.is_refused());
        client
            .update_addresses(vec!["relay:x".into()])
            .await
            .expect("flows again");
        server.verify().await;
    }

    #[test]
    fn a_refusal_never_marks_a_session_stored_after_it() {
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), "http://127.0.0.1:9");
        let refused = client.credentials().expect("stored");

        // `reind login` lands between connect's refusal and the mark.
        let mut fresh = refused.clone();
        fresh.refresh_token = ["refresh", "new", "login"].join("-");
        fresh.save(dir.path()).expect("save");
        client.reload_credentials();
        client.mark_refused(&refused.identity(), Some(&refused.refresh_token));
        assert!(!client.is_refused(), "the new session is not blocked");

        // A revocation names a device: another device's session is untouched.
        let mut other = fresh.clone();
        other.device_id = "d-2".into();
        other.save(dir.path()).expect("save");
        client.reload_credentials();
        client.mark_refused(&refused.identity(), None);
        assert!(!client.is_refused());

        // The refused session itself, still stored, is marked.
        client.mark_refused(&other.identity(), Some(&other.refresh_token));
        assert!(client.is_refused());
    }

    #[tokio::test]
    async fn a_refused_refresh_marks_only_the_session_it_sent() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        /// Refuses the refresh while `reind login` stores a new session.
        struct RefuseWhileSigningIn(std::path::PathBuf);

        impl Respond for RefuseWhileSigningIn {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let mut fresh = Credentials::load(&self.0).expect("read").expect("stored");
                fresh.refresh_token = ["refresh", "new", "login"].join("-");
                fresh.save(&self.0).expect("save");
                ResponseTemplate::new(401).set_body_string(
                    r#"{"code":"invalid_grant","message":"refresh token is invalid"}"#,
                )
            }
        }

        let server = MockServer::start().await;
        let dir = tempfile::tempdir().expect("dir");
        let client = signed_in_client(dir.path(), &server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(RefuseWhileSigningIn(dir.path().to_path_buf()))
            .mount(&server)
            .await;
        assert!(client.refresh().await.is_err());
        // The old session is refused...
        assert!(client.is_refused());
        // ...and the one `reind login` stored meanwhile is not.
        client.reload_credentials();
        assert!(!client.is_refused(), "a valid new sign-in is never blocked");
    }

    #[tokio::test]
    async fn a_bare_401_or_proof_error_is_retried_not_a_sign_out() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for response in [
            // A proxy or CDN error page in front of rein-connect.
            ResponseTemplate::new(401).set_body_string("<html>Unauthorized</html>"),
            ResponseTemplate::new(403).set_body_string("forbidden"),
            // A proof the relay could not check yet (clock skew).
            ResponseTemplate::new(401)
                .set_body_string(r#"{"code":"invalid_proof","message":"proof is stale"}"#),
        ] {
            let server = MockServer::start().await;
            let dir = tempfile::tempdir().expect("dir");
            let client = signed_in_client(dir.path(), &server.uri());
            Mock::given(method("POST"))
                .and(path("/v1/auth/refresh"))
                .respond_with(response)
                .mount(&server)
                .await;
            let error = client.refresh().await.expect_err("the refresh failed");
            assert!(
                !refuses_session(&error),
                "a retryable failure read as a sign-out"
            );
            assert!(!client.is_refused(), "a valid session was marked refused");
        }
    }
}
