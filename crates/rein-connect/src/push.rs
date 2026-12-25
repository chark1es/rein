//! Firebase Cloud Messaging HTTP v1 sender for Android alerts (ADR-051).
//!
//! The operator supplies a Firebase service-account JSON. Connect signs a
//! JWT-bearer assertion with its RSA key, exchanges it for an OAuth2 access
//! token, caches that token until shortly before it expires, and posts **data**
//! messages to the FCM v1 endpoint. Nothing is sent when the account is
//! missing: [`FcmClient::configured`] is the truth the API reports.
//!
//! Both endpoint URLs are configuration so tests can point them at a mock
//! server. The service account private key is never logged or serialised.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rsa::RsaPrivateKey;
use rsa::pkcs1v15::Pkcs1v15Sign;
use rsa::pkcs8::DecodePrivateKey;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;

use crate::config::Config;

/// A parsed Firebase service account.
#[derive(Clone, Deserialize)]
struct ServiceAccount {
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(skip)]
    signing_key: OnceLock<RsaPrivateKey>,
}

impl ServiceAccount {
    fn signing_key(&self) -> Result<&RsaPrivateKey, String> {
        if let Some(key) = self.signing_key.get() {
            return Ok(key);
        }
        let parsed = RsaPrivateKey::from_pkcs8_pem(&self.private_key)
            .map_err(|error| format!("service account key is not PKCS#8 PEM: {error}"))?;
        Ok(self.signing_key.get_or_init(|| parsed))
    }
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServiceAccount")
            .field("project_id", &self.project_id)
            .field("client_email", &self.client_email)
            .field("private_key", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug)]
struct CachedToken {
    value: String,
    expires_at: DateTime<Utc>,
}

/// The access token, and how the last exchange for one failed.
#[derive(Debug, Default)]
struct TokenState {
    cached: Option<CachedToken>,
    /// When the last exchange failed, and how. A caller that was already
    /// waiting when it failed gets the same answer rather than trying again
    /// in turn, so an outage costs one timeout, not one per waiting alert.
    failed: Option<(std::time::Instant, SendError)>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: i64,
}

/// What happened to one delivery attempt (ADR-219).
///
/// A sender makes one attempt and says what kind of failure it was; the alert
/// service decides whether and when to try again, from its durable outbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// No service account, so push is off. The caller must not claim delivery.
    Disabled,
    /// The provider says the token is no longer valid; delete it.
    Unregistered,
    /// The provider refused the token for this app. That is a dead token, or
    /// a relay pointed at the wrong APNs host or Firebase project, so it is a
    /// strike against the registration rather than a reason to delete it.
    BadToken(String),
    /// The provider did not take the alert, and trying again later is safe:
    /// a 429 or 5xx answer, or a connection that never opened. `after` is the
    /// provider's `Retry-After`, when it sent one.
    Retry {
        /// Why, for the log. Never carries the token.
        reason: String,
        /// How long the provider asked the relay to wait.
        after: Option<Duration>,
    },
    /// Anything else. A request that timed out is here too: it may have
    /// reached the provider, and neither APNs nor FCM drops a second copy of
    /// an alert, so sending it again could show it twice.
    Failed(String),
}

impl SendError {
    /// A failure worth trying again later.
    pub fn retry(reason: impl Into<String>, after: Option<Duration>) -> Self {
        Self::Retry {
            reason: reason.into(),
            after,
        }
    }
}

/// How long one request to FCM or APNs may take, connection included.
///
/// A phone whose provider route hangs costs its own delivery this much and
/// nobody else's: the account's phones are sent to at the same time.
pub const PUSH_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Classifies a request that got no answer.
///
/// Only a connection that never opened is safe to send again: anything later
/// (a timeout, a reset while waiting for the answer) may have reached the
/// provider already (ADR-219).
pub(crate) fn transport_failure(provider: &str, error: reqwest::Error) -> SendError {
    let connect = error.is_connect();
    let described = format!("{provider} request failed: {}", error.without_url());
    if connect {
        SendError::retry(described, None)
    } else {
        SendError::Failed(described)
    }
}

/// The wait a provider asked for in a `Retry-After` header: whole seconds or
/// an HTTP date. Anything else is no answer.
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = DateTime::parse_from_rfc2822(value).ok()?;
    let wait = at.with_timezone(&Utc) - Utc::now();
    Some(wait.to_std().unwrap_or(Duration::ZERO))
}

/// Which phone platform an alert is for.
///
/// A device row records this, because the two platforms need different
/// transports: FCM data messages for Android, an APNs alert for iOS
/// (ADR-051, ADR-052).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushPlatform {
    /// Android through FCM.
    Android,
    /// iOS through APNs.
    Ios,
}

impl PushPlatform {
    /// Parses a stored registration platform.
    ///
    /// Rows written before iOS existed carry no value and are Android
    /// installs, so an unknown value is Android rather than an error: a relay
    /// must keep alerting an existing phone through a bad label, not go silent.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("ios") => Self::Ios,
            _ => Self::Android,
        }
    }

    /// The value stored on a device row.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::Ios => "ios",
        }
    }
}

/// One alert for one phone.
#[derive(Clone, Debug)]
pub struct PushMessage<'a> {
    /// Push token: an FCM registration token on Android, an APNs device token
    /// on iOS.
    pub token: &'a str,
    /// Which transport carries it.
    pub platform: PushPlatform,
    /// Restrict delivery to this package (Android only).
    pub package_name: Option<&'a str>,
    /// The fixed alert fields. Android renders them itself; iOS gets the
    /// title and body in its alert block and the rest as custom data. Connect
    /// stores no readable copy: an alert kept for another attempt is sealed
    /// (ADR-219).
    pub data: BTreeMap<String, String>,
}

/// The `rein_alert` value of the frame that removes one thread's notification
/// from an Android phone instead of showing one (ADR-269).
pub const CLEAR_ALERT: &str = "clear";

/// Whether `data` is that frame.
pub fn is_clear(data: &BTreeMap<String, String>) -> bool {
    data.get(rein_protocol::legacy::ALERT_FIELD)
        .is_some_and(|marker| marker == CLEAR_ALERT)
}

impl PushMessage<'_> {
    /// The FCM HTTP v1 message body (ADR-051).
    ///
    /// A clear shows nothing, so it goes at normal priority: Android demotes
    /// an app whose high-priority messages show nothing, which would delay its
    /// approvals. A sleeping phone then gets it when it next wakes, so FCM
    /// holds it for an hour. Late is safe: the phone compares it with what the
    /// thread's notification shows. Not longer, because FCM drops everything it
    /// holds for a phone, approvals too, once that is 100 messages (ADR-269).
    fn fcm_body(&self) -> serde_json::Value {
        let (priority, ttl) = if is_clear(&self.data) {
            ("NORMAL", "3600s")
        } else {
            ("HIGH", "300s")
        };
        let mut body = serde_json::json!({
            "message": {
                "token": self.token,
                "data": self.data,
                "android": {
                    "priority": priority,
                    "ttl": ttl,
                }
            }
        });
        if let Some(package) = self.package_name {
            body["message"]["android"]["restricted_package_name"] = package.into();
        }
        body
    }

    /// The APNs payload (ADR-052, ADR-055).
    ///
    /// The alert block carries Connect's English title and body. iOS shows
    /// them when the app has no Notification Service Extension, or when the
    /// extension fails or runs out of time. The custom keys are the documented
    /// record fields only: no prompt, reply, tool output, path or credential
    /// can ride along.
    ///
    /// `mutable-content` wakes the extension, which words the alert in the
    /// phone's language from [`IOS_WORDING_FIELDS`]. Those fields are
    /// optional: when they would push the payload past Apple's 4096-byte
    /// limit, the group's title list goes first and then the rest, so the
    /// English alert is never lost to them (ADR-055).
    pub fn apns_payload(&self) -> serde_json::Value {
        let mut payload = serde_json::json!({
            "aps": {
                "alert": {
                    "title": self.data.get("title").cloned().unwrap_or_default(),
                    "body": self.data.get("body").cloned().unwrap_or_default(),
                },
                "sound": "default",
                "mutable-content": 1,
            }
        });
        for key in IOS_CUSTOM_FIELDS {
            if let Some(value) = self.data.get(*key) {
                payload[*key] = value.clone().into();
            }
        }
        // All of the wording fields, then without the group's title list (the
        // phone falls back to the English list in the body), then none (the
        // phone shows the English alert as sent).
        let stages: [&[&str]; 2] = [IOS_WORDING_FIELDS, &IOS_WORDING_FIELDS[..2]];
        for keys in stages {
            let mut candidate = payload.clone();
            for key in keys {
                if let Some(value) = self.data.get(*key) {
                    candidate[*key] = value.clone().into();
                }
            }
            if candidate.to_string().len() <= APNS_MAX_PAYLOAD_BYTES {
                return candidate;
            }
        }
        payload
    }
}

/// Apple's limit for a remote notification's JSON payload, in bytes.
pub const APNS_MAX_PAYLOAD_BYTES: usize = 4096;

/// The record keys every iOS payload carries (ADR-052).
///
/// `title` and `body` are not repeated: they are the alert itself.
pub const IOS_CUSTOM_FIELDS: &[&str] = &[
    rein_protocol::legacy::ALERT_FIELD,
    // A 1.x phone's extension only recognises the pre-rename marker (ADR-066).
    rein_protocol::legacy::LEGACY_ALERT_FIELD,
    "state",
    "thread_id",
    "count",
    // The computer the thread is on, so the tap opens it there (ADR-221).
    "machine_id",
];

/// The keys the iOS extension words an alert from (ADR-054, ADR-055).
///
/// They are the project name and thread titles ADR-051 already discloses and
/// Android already gets, so they are part of every iOS payload that fits
/// them, beside [`IOS_CUSTOM_FIELDS`]. The order is the order they are dropped in, last first, when the
/// payload would be too large: the group's title list, then the thread title
/// and project, which the extension needs to word anything at all.
pub const IOS_WORDING_FIELDS: &[&str] = &["project", "thread_title", "thread_titles"];

/// The FCM sender and its cached OAuth2 token.
pub struct FcmClient {
    http: reqwest::Client,
    account: Option<ServiceAccount>,
    token_url: String,
    endpoint: String,
    token: Mutex<TokenState>,
    request_timeout: Duration,
}

impl std::fmt::Debug for FcmClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FcmClient")
            .field("configured", &self.configured())
            .finish_non_exhaustive()
    }
}

impl FcmClient {
    /// Builds a sender from deployment configuration.
    ///
    /// `REIN_CONNECT_FCM_SERVICE_ACCOUNT` may hold the JSON itself or a path
    /// to a file. A malformed value logs an error and leaves push off; it must
    /// not stop the relay from starting.
    pub fn new(config: &Config, http: reqwest::Client) -> Self {
        let account =
            config
                .fcm_service_account
                .as_deref()
                .and_then(|raw| match load_account(raw) {
                    Ok(account) => Some(account),
                    Err(error) => {
                        tracing::error!(%error, "FCM service account is invalid; push is off");
                        None
                    }
                });
        Self {
            http,
            account,
            token_url: config.fcm_token_url.clone(),
            endpoint: config.fcm_url.trim_end_matches('/').to_string(),
            token: Mutex::new(TokenState::default()),
            request_timeout: PUSH_REQUEST_TIMEOUT,
        }
    }

    /// The same sender with another per-request deadline, so a test need not
    /// wait out the real one.
    #[doc(hidden)]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// A sender with no account, for tests that must see push off.
    pub fn disabled(http: reqwest::Client) -> Self {
        Self {
            http,
            account: None,
            token_url: String::new(),
            endpoint: String::new(),
            token: Mutex::new(TokenState::default()),
            request_timeout: PUSH_REQUEST_TIMEOUT,
        }
    }

    /// Whether an operator configured a service account.
    pub fn configured(&self) -> bool {
        self.account.is_some()
    }

    /// Sends one data message, refreshing the access token when needed.
    ///
    /// One attempt: a 401 discards the cached token and tries once more with
    /// a fresh one, and everything else is reported for the alert service to
    /// retry from its outbox or not (ADR-219).
    ///
    /// No collapse key is set. FCM keeps at most four collapse keys per
    /// offline phone and drops the rest without saying which, so one key per
    /// thread could lose alerts; the Android app already replaces a thread's
    /// notification by its own id (ADR-219).
    pub async fn send(&self, message: &PushMessage<'_>) -> Result<(), SendError> {
        let Some(account) = &self.account else {
            return Err(SendError::Disabled);
        };
        if message.platform != PushPlatform::Android {
            return Err(SendError::Failed(
                "FCM only carries Android alerts; iOS goes through APNs".to_string(),
            ));
        }
        let body = message.fcm_body();
        let encoded = body.to_string();
        if encoded.len() > 4096 {
            return Err(SendError::Failed(
                "push data is larger than FCM's 4096-byte limit".to_string(),
            ));
        }
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.endpoint,
            urlencoding(&account.project_id)
        );
        let mut reauthorised = false;
        // Set only by a 401, for the retry right after it.
        let mut refused: Option<(std::time::Instant, String)> = None;
        loop {
            // Each token request is timed from when it starts, so a later
            // send never inherits an exchange that failed before it; a 401's
            // retry is timed from the 401.
            let (asked, rejected) = match refused.take() {
                Some((at, token)) => (at, Some(token)),
                None => (std::time::Instant::now(), None),
            };
            let token = self
                .access_token(account, asked, rejected.as_deref())
                .await?;
            let response = self
                .http
                .post(&url)
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .timeout(self.request_timeout)
                .body(encoded.clone())
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => return Err(transport_failure("FCM", error)),
            };
            let status = response.status();
            if status.is_success() {
                // FCM took it; its answer body changes nothing.
                return Ok(());
            }
            let wait = retry_after(response.headers());
            let text = response.text().await.unwrap_or_default();
            if status.as_u16() == 401 && !reauthorised {
                // Dropping the refused token and getting a new one are one
                // step, timed from now: an exchange that was already running
                // when this 401 came back is shared, failure included.
                reauthorised = true;
                refused = Some((std::time::Instant::now(), token));
                continue;
            }
            if is_unregistered(status.as_u16(), &text) {
                return Err(SendError::Unregistered);
            }
            let described = format!(
                "FCM answered {}: {}",
                status.as_u16(),
                text.chars().take(300).collect::<String>()
            );
            if is_sender_mismatch(status.as_u16(), &text) {
                return Err(SendError::BadToken(described));
            }
            if status.as_u16() == 429 || status.is_server_error() {
                return Err(SendError::retry(described, wait));
            }
            return Err(SendError::Failed(described));
        }
    }

    /// Returns a cached token until shortly before it expires.
    ///
    /// Holds the token mutex across the OAuth2 exchange so concurrent alerts
    /// arriving right after expiry share a single token refresh instead of
    /// stampeding the token endpoint. Callers that waited on an exchange that
    /// failed get its error at once instead of each trying again in turn.
    ///
    /// `asked` is when the caller started wanting a token; `rejected` is a
    /// token FCM just refused, dropped from the cache if it is still there.
    async fn access_token(
        &self,
        account: &ServiceAccount,
        asked: std::time::Instant,
        rejected: Option<&str>,
    ) -> Result<String, SendError> {
        let mut state = self.token.lock().await;
        if let Some(rejected) = rejected
            && state
                .cached
                .as_ref()
                .is_some_and(|entry| entry.value == rejected)
        {
            state.cached = None;
        }
        let now = Utc::now();
        if let Some(entry) = state.cached.as_ref()
            && entry.expires_at > now + chrono::Duration::seconds(60)
        {
            return Ok(entry.value.clone());
        }
        if let Some((at, error)) = &state.failed
            && *at >= asked
        {
            return Err(error.clone());
        }
        match self.exchange_token(account, now).await {
            Ok(token) => {
                let value = token.value.clone();
                state.cached = Some(token);
                state.failed = None;
                Ok(value)
            }
            Err(error) => {
                state.failed = Some((std::time::Instant::now(), error.clone()));
                Err(error)
            }
        }
    }

    /// Trades a signed assertion for a new access token.
    ///
    /// No alert has left yet, so any failure to reach Google, and a 429 or
    /// 5xx from it, is safe to try again later; a refused assertion is not.
    async fn exchange_token(
        &self,
        account: &ServiceAccount,
        now: DateTime<Utc>,
    ) -> Result<CachedToken, SendError> {
        let assertion = sign_assertion(account, now).map_err(SendError::Failed)?;
        let response = self
            .http
            .post(&self.token_url)
            .timeout(self.request_timeout)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|error| {
                SendError::retry(
                    format!("token request failed: {}", error.without_url()),
                    None,
                )
            })?;
        let status = response.status();
        let wait = retry_after(response.headers());
        // A body cut short (a timeout or reset while reading it) says nothing
        // about the assertion, and no alert has left: try again later.
        let text = response.text().await.map_err(|error| {
            SendError::retry(
                format!("token response could not be read: {}", error.without_url()),
                None,
            )
        })?;
        if !status.is_success() {
            let described = format!(
                "token endpoint answered {}: {}",
                status.as_u16(),
                text.chars().take(300).collect::<String>()
            );
            return Err(if status.as_u16() == 429 || status.is_server_error() {
                SendError::retry(described, wait)
            } else {
                SendError::Failed(described)
            });
        }
        let body: TokenResponse = serde_json::from_str(&text)
            .map_err(|error| SendError::Failed(format!("token response is not JSON: {error}")))?;
        let expires_in = if body.expires_in > 0 {
            body.expires_in
        } else {
            3600
        };
        Ok(CachedToken {
            value: body.access_token,
            expires_at: now + chrono::Duration::seconds(expires_in),
        })
    }
}

/// Whether FCM refused the token because it belongs to another Firebase
/// project: a dead token for this relay, or the wrong service account. Only a
/// detail entry that says so counts, like [`is_unregistered`].
fn is_sender_mismatch(status: u16, body: &str) -> bool {
    if status != 403 {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    value["error"]["details"].as_array().is_some_and(|details| {
        details
            .iter()
            .any(|detail| matches!(detail["errorCode"].as_str(), Some("SENDER_ID_MISMATCH")))
    })
}

/// Whether FCM's answer names this token as gone.
///
/// Only the body decides, and only a detail entry that says `UNREGISTERED`
/// counts. A bare top-level `NOT_FOUND`, and a 404 alone, are just as likely to
/// mean a wrong endpoint or project id; deleting every token on that would
/// silence a whole account because of an operator typo.
fn is_unregistered(status: u16, body: &str) -> bool {
    if status != 400 && status != 404 {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    value["error"]["details"].as_array().is_some_and(|details| {
        details
            .iter()
            .any(|detail| matches!(detail["errorCode"].as_str(), Some("UNREGISTERED")))
    })
}

fn load_account(raw: &str) -> Result<ServiceAccount, String> {
    let text = if raw.trim_start().starts_with('{') {
        raw.to_string()
    } else {
        std::fs::read_to_string(raw.trim())
            .map_err(|error| format!("could not read the service account file: {error}"))?
    };
    let account: ServiceAccount = serde_json::from_str(&text)
        .map_err(|error| format!("service account is not JSON: {error}"))?;
    if account.project_id.is_empty() || account.client_email.is_empty() {
        return Err("service account has no project_id or client_email".to_string());
    }
    Ok(account)
}

/// Signs the JWT-bearer assertion with RS256.
fn sign_assertion(account: &ServiceAccount, now: DateTime<Utc>) -> Result<String, String> {
    let header = serde_json::json!({"alg": "RS256", "typ": "JWT"});
    let iat = now.timestamp();
    let claims = serde_json::json!({
        "iss": account.client_email,
        "scope": "https://www.googleapis.com/auth/firebase.messaging",
        "aud": "https://oauth2.googleapis.com/token",
        "iat": iat,
        "exp": iat + 3600,
    });
    let encode = |value: &serde_json::Value| -> Result<String, String> {
        let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    };
    let unsigned = format!("{}.{}", encode(&header)?, encode(&claims)?);
    let key = account.signing_key()?;
    let digest = Sha256::digest(unsigned.as_bytes());
    let signature = key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &digest)
        .map_err(|error| format!("could not sign the FCM assertion: {error}"))?;
    Ok(format!("{unsigned}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// Percent-encodes a Firebase project id for a URL path segment.
fn urlencoding(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Shared sender handle used by the alert service.
pub type SharedFcm = Arc<FcmClient>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_account_is_off() {
        let client = FcmClient::disabled(reqwest::Client::new());
        assert!(!client.configured());
    }

    #[test]
    fn a_device_row_without_a_platform_is_android() {
        // Every row written before iOS existed was an Android install.
        assert_eq!(PushPlatform::parse(None), PushPlatform::Android);
        assert_eq!(PushPlatform::parse(Some("")), PushPlatform::Android);
        assert_eq!(PushPlatform::parse(Some("android")), PushPlatform::Android);
        assert_eq!(PushPlatform::parse(Some(" iOS ")), PushPlatform::Ios);
        assert_eq!(PushPlatform::parse(Some("ios")), PushPlatform::Ios);
        // A bad label must not silence an existing phone.
        assert_eq!(PushPlatform::parse(Some("watchos")), PushPlatform::Android);
    }

    fn message(platform: PushPlatform) -> PushMessage<'static> {
        PushMessage {
            token: "device-token",
            platform,
            package_name: Some("dev.spwnd.rein"),
            data: BTreeMap::from([
                ("rein_alert".to_string(), "agent".to_string()),
                ("h4rn_alert".to_string(), "agent".to_string()),
                ("state".to_string(), "approval".to_string()),
                ("thread_id".to_string(), "th_one".to_string()),
                (
                    "machine_id".to_string(),
                    "0192f0aa-0000-7000-8000-000000000001".to_string(),
                ),
                ("title".to_string(), "Fix the thing".to_string()),
                ("body".to_string(), "rein · Needs approval".to_string()),
                ("count".to_string(), "1".to_string()),
                ("project".to_string(), "rein".to_string()),
                ("thread_title".to_string(), "Fix the thing".to_string()),
            ]),
        }
    }

    /// A grouped alert's data, shaped like `PushAlert::data` builds it.
    fn group(titles: &[String], body: String) -> PushMessage<'static> {
        PushMessage {
            token: "device-token",
            platform: PushPlatform::Ios,
            package_name: None,
            data: BTreeMap::from([
                ("rein_alert".to_string(), "agent".to_string()),
                ("h4rn_alert".to_string(), "agent".to_string()),
                ("state".to_string(), "completed".to_string()),
                ("thread_id".to_string(), String::new()),
                (
                    "title".to_string(),
                    format!("{} agents finished", titles.len()),
                ),
                ("body".to_string(), body),
                ("project".to_string(), String::new()),
                ("count".to_string(), titles.len().to_string()),
                ("thread_title".to_string(), String::new()),
                ("thread_titles".to_string(), titles.join("\n")),
            ]),
        }
    }

    fn custom_keys(payload: &serde_json::Value) -> Vec<&str> {
        let mut keys: Vec<&str> = payload
            .as_object()
            .expect("payload object")
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "aps")
            .collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn the_android_shape_is_a_string_only_data_message() {
        let body = message(PushPlatform::Android).fcm_body();
        assert_eq!(body["message"]["token"], "device-token");
        assert_eq!(body["message"]["data"]["title"], "Fix the thing");
        assert_eq!(body["message"]["data"]["thread_id"], "th_one");
        assert_eq!(
            body["message"]["android"]["restricted_package_name"],
            "dev.spwnd.rein"
        );
        assert!(body["message"].get("apns").is_none());
        // The display text is composed by the phone, not the server: a data
        // message has no notification block.
        assert!(body["message"].get("notification").is_none());
        assert_eq!(body["message"]["android"]["priority"], "HIGH");
        assert_eq!(body["message"]["android"]["ttl"], "300s");
    }

    #[test]
    fn a_clear_waits_for_a_sleeping_phone_instead_of_waking_it() {
        let mut clear = message(PushPlatform::Android);
        clear.data = BTreeMap::from([
            ("rein_alert".to_string(), CLEAR_ALERT.to_string()),
            ("thread_id".to_string(), "th_one".to_string()),
            ("at".to_string(), "1".to_string()),
        ]);
        let body = clear.fcm_body();
        assert_eq!(body["message"]["android"]["priority"], "NORMAL");
        assert_eq!(body["message"]["android"]["ttl"], "3600s");
        assert!(body["message"].get("notification").is_none());
    }

    #[test]
    fn the_ios_shape_is_an_apns_alert_with_documented_fields_only() {
        let payload = message(PushPlatform::Ios).apns_payload();
        assert_eq!(payload["aps"]["alert"]["title"], "Fix the thing");
        assert_eq!(payload["aps"]["alert"]["body"], "rein · Needs approval");
        assert_eq!(payload["aps"]["sound"], "default");
        assert_eq!(payload["aps"]["mutable-content"], 1);

        // The custom keys are exactly the documented record, the marker and
        // the fields the extension words the alert from.
        let mut expected = IOS_CUSTOM_FIELDS.to_vec();
        expected.extend(["project", "thread_title"]);
        expected.sort_unstable();
        assert_eq!(
            custom_keys(&payload),
            expected,
            "an undocumented field reached the payload"
        );
        assert_eq!(payload["thread_id"], "th_one");
        assert_eq!(
            payload["machine_id"], "0192f0aa-0000-7000-8000-000000000001",
            "the tap must know which computer the thread is on"
        );
        assert_eq!(payload["count"], "1");
        assert_eq!(payload["state"], "approval");
        assert_eq!(payload["rein_alert"], "agent");
        assert_eq!(payload["h4rn_alert"], "agent");
        assert_eq!(payload["project"], "rein");
        assert_eq!(payload["thread_title"], "Fix the thing");
        // The title and body are not duplicated as custom data.
        assert!(payload.get("title").is_none());
        assert!(payload.get("body").is_none());
    }

    #[test]
    fn an_ios_group_carries_its_raw_titles_for_the_extension() {
        let titles = vec!["one".to_string(), String::new(), "two".to_string()];
        let payload = group(&titles, "one · A thread · two".to_string()).apns_payload();
        // A group names no thread, so no computer either (ADR-221).
        let mut expected: Vec<&str> = [IOS_CUSTOM_FIELDS, IOS_WORDING_FIELDS]
            .concat()
            .into_iter()
            .filter(|key| *key != "machine_id")
            .collect();
        expected.sort_unstable();
        assert_eq!(custom_keys(&payload), expected);
        assert_eq!(payload["thread_titles"], "one\n\ntwo");
        assert_eq!(payload["thread_title"], "");
        // The English alert is still there for an app without the extension.
        assert_eq!(payload["aps"]["alert"]["title"], "3 agents finished");
        assert_eq!(payload["aps"]["alert"]["body"], "one · A thread · two");
        assert_eq!(payload["aps"]["mutable-content"], 1);
    }

    #[test]
    fn an_ios_group_too_large_for_its_titles_keeps_the_english_body() {
        // The 1 KiB cap in `PushAlert::data` counts raw bytes, but JSON writes
        // a control character as six. Four full-length titles of them are
        // under the cap and fit as the English body, but not twice.
        let title = "\u{1}".repeat(120);
        let titles: Vec<String> = (0..4).map(|_| title.clone()).collect();
        assert!(titles.join("\n").len() <= 1024);
        let body = titles.join(" · ");
        let full = group(&titles, body.clone());
        let payload = full.apns_payload();
        assert!(payload.to_string().len() <= APNS_MAX_PAYLOAD_BYTES);
        assert!(
            payload.get("thread_titles").is_none(),
            "the title list should have been dropped to fit"
        );
        // The extension still words the group's title, and shows the English
        // list of titles from the body.
        assert_eq!(payload["thread_title"], "");
        assert_eq!(payload["aps"]["alert"]["body"], body);

        // The same group with printable titles fits whole.
        let plain: Vec<String> = (0..8)
            .map(|index| format!("{index}{}", "x".repeat(119)))
            .collect();
        let payload = group(&plain, plain.join(" · ")).apns_payload();
        assert!(payload.to_string().len() <= APNS_MAX_PAYLOAD_BYTES);
        assert!(payload.get("thread_titles").is_some());
    }

    #[test]
    fn an_ios_alert_that_cannot_fit_its_wording_fields_is_the_english_alert() {
        // A project name is not shortened, and a finished alert's English body
        // already repeats it, so a very long one fits once but not twice. The
        // phone then shows the English alert as sent.
        let mut message = message(PushPlatform::Ios);
        let project = "p".repeat(2_000);
        message
            .data
            .insert("body".to_string(), format!("{project} · Finished"));
        message.data.insert("project".to_string(), project);
        let payload = message.apns_payload();
        assert!(payload.to_string().len() <= APNS_MAX_PAYLOAD_BYTES);
        let mut expected = IOS_CUSTOM_FIELDS.to_vec();
        expected.sort_unstable();
        assert_eq!(custom_keys(&payload), expected);

        // Without the wording fields it is exactly the payload from before
        // the extension, so nothing is lost compared with that shape.
        let mut legacy = message.clone();
        for key in IOS_WORDING_FIELDS {
            legacy.data.remove(*key);
        }
        assert_eq!(payload, legacy.apns_payload());
    }

    #[test]
    fn an_ios_payload_at_exactly_the_limit_keeps_every_field() {
        // Grow the English body until the full payload is exactly 4096 bytes:
        // the limit is inclusive.
        let titles = vec!["one".to_string(), "two".to_string()];
        let base = group(&titles, String::new())
            .apns_payload()
            .to_string()
            .len();
        let body = "b".repeat(APNS_MAX_PAYLOAD_BYTES - base);
        let payload = group(&titles, body.clone()).apns_payload();
        assert_eq!(payload.to_string().len(), APNS_MAX_PAYLOAD_BYTES);
        assert_eq!(payload["thread_titles"], "one\ntwo");

        // One byte more and the title list is the first to go.
        let payload = group(&titles, format!("{body}b")).apns_payload();
        assert!(payload.get("thread_titles").is_none());
        assert_eq!(payload["thread_title"], "");
        assert_eq!(payload["project"], "");
    }

    #[tokio::test]
    async fn fcm_refuses_an_ios_message_without_making_a_request() {
        // A mislabelled device row must fail loudly, not send an APNs token to
        // FCM and have Google reject it as a bad registration token.
        let client = FcmClient {
            http: reqwest::Client::new(),
            account: Some(ServiceAccount {
                project_id: "demo".to_string(),
                client_email: "relay@demo.iam.gserviceaccount.test".to_string(),
                private_key: String::new(),
                signing_key: OnceLock::new(),
            }),
            token_url: "http://127.0.0.1:1/token".to_string(),
            endpoint: "http://127.0.0.1:1".to_string(),
            token: Mutex::new(TokenState::default()),
            request_timeout: PUSH_REQUEST_TIMEOUT,
        };
        let error = client
            .send(&message(PushPlatform::Ios))
            .await
            .expect_err("iOS is not an FCM target");
        assert!(matches!(error, SendError::Failed(ref reason) if reason.contains("APNs")));
    }

    #[test]
    fn an_inline_account_is_parsed_without_logging_the_key() {
        let raw = serde_json::json!({
            "project_id": "demo",
            "client_email": "relay@demo.iam.gserviceaccount.test",
            "private_key": "test-key-material",
        })
        .to_string();
        let account = load_account(&raw).expect("inline JSON");
        assert_eq!(account.project_id, "demo");
        assert!(!format!("{account:?}").contains("test-key-material"));
    }

    #[test]
    fn a_missing_file_is_an_error_not_a_silent_success() {
        let error = load_account("/nonexistent/rein-service-account.json").unwrap_err();
        assert!(error.contains("could not read"));
    }

    #[test]
    fn a_retry_after_is_seconds_or_a_date() {
        let headers = |value: &str| {
            let mut map = reqwest::header::HeaderMap::new();
            map.insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
            map
        };
        assert_eq!(retry_after(&headers("120")), Some(Duration::from_secs(120)));
        let later = (Utc::now() + chrono::Duration::seconds(90)).to_rfc2822();
        let wait = retry_after(&headers(&later)).expect("a date");
        assert!(wait > Duration::from_secs(80) && wait <= Duration::from_secs(90));
        // A date already past is no wait.
        let past = (Utc::now() - chrono::Duration::seconds(90)).to_rfc2822();
        assert_eq!(retry_after(&headers(&past)), Some(Duration::ZERO));
        assert_eq!(retry_after(&headers("soon")), None);
        assert_eq!(retry_after(&reqwest::header::HeaderMap::new()), None);
    }

    #[test]
    fn only_a_sender_mismatch_detail_is_a_strike() {
        assert!(is_sender_mismatch(
            403,
            r#"{"error":{"details":[{"errorCode":"SENDER_ID_MISMATCH"}]}}"#
        ));
        // A 403 for the relay's own credentials is not the phone's fault.
        assert!(!is_sender_mismatch(
            403,
            r#"{"error":{"status":"PERMISSION_DENIED"}}"#
        ));
        assert!(!is_sender_mismatch(
            400,
            r#"{"error":{"details":[{"errorCode":"SENDER_ID_MISMATCH"}]}}"#
        ));
    }

    #[test]
    fn only_a_detail_that_names_the_token_unregistered_is_gone() {
        // A wrong endpoint or project id also answers 404, and FCM's own
        // top-level status can say NOT_FOUND for a token it still has.
        assert!(!is_unregistered(404, ""));
        assert!(!is_unregistered(404, "<html>not found</html>"));
        assert!(!is_unregistered(
            404,
            r#"{"error":{"code":404,"message":"Requested entity was not found.","status":"NOT_FOUND"}}"#
        ));
        assert!(!is_unregistered(
            400,
            r#"{"error":{"status":"UNREGISTERED"}}"#
        ));
        assert!(is_unregistered(
            400,
            r#"{"error":{"status":"NOT_FOUND","details":[{"errorCode":"UNREGISTERED"}]}}"#
        ));
        assert!(is_unregistered(
            404,
            r#"{"error":{"details":[{"errorCode":"UNREGISTERED"}]}}"#
        ));
        // A detail for another reason leaves the token alone.
        assert!(!is_unregistered(
            400,
            r#"{"error":{"details":[{"errorCode":"INVALID_ARGUMENT"}]}}"#
        ));
        assert!(!is_unregistered(429, "quota"));
        assert!(!is_unregistered(500, "boom"));
    }
}
