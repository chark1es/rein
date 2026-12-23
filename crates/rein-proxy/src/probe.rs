//! Capability probes (ADR-015).
//!
//! Nothing here parses a version to decide a feature. The flow is:
//!
//! 1. `HEAD /healthz` for liveness.
//! 2. One `GET /v0/management/debug` with the management key: 404 means the
//!    routes are absent, 401 that the key is wrong, 403 says why. The response
//!    headers identify the build. Only a key that works is followed by the
//!    same request without one, to notice an open management plane; a profile
//!    without a key sends just the keyless request.
//! 3. Authenticated route probes (`/usage-queue`, `/v8/config`,
//!    `/v8/performance`, `/api-key-usage`, `/auth-files`, quota providers),
//!    all at once.
//! 4. Header-selected model-shape probes (`/v1/models` twice, `/v1beta/models`),
//!    once per stored access key, alongside step 3. A model shape counts as
//!    present when any key reads it; a rejected key is reported by its label.
//!
//! Step 2 is one request at a time on purpose. CLIProxyAPI locks an address
//! out of its management API for 30 minutes after five failed requests, and a
//! request without a key counts as failed; a request with the right key clears
//! the count. A wrong key therefore costs one attempt, not one per route.
//!
//! A 404 only means "absent" once step 2 established that management routes
//! are live at all; otherwise "disabled" and "absent" are indistinguishable.

use std::time::{Duration, Instant};

use chrono::Utc;
use futures::StreamExt;
use rein_protocol::{
    ProxyCapabilities, ProxyDiagnostic, ProxyDiagnosticLevel, ProxyManagementAccess,
    ProxyTestReport,
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;

/// Timeout for one probe request.
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);

/// Timeout for the liveness request: `/healthz` does no work, so a proxy that
/// takes longer than this is not one a harness can use.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(8);

/// Access keys probed at the same time.
const KEY_CONCURRENCY: usize = 4;

/// How much of a refusal's body is read to learn why.
const REFUSAL_LIMIT: usize = 2048;

/// The diagnostic for a management key the proxy refused.
pub(crate) const MANAGEMENT_KEY_REJECTED: &str = "management_key_rejected";
/// The diagnostic for an address the proxy no longer listens to.
pub(crate) const MANAGEMENT_LOCKED_OUT: &str = "management_locked_out";

/// One client access key to probe the model routes with.
#[derive(Clone, Default)]
pub struct ProbeKey {
    /// The label diagnostics name it by; `None` for an unnamed key.
    pub label: Option<String>,
    /// The key, when stored. A labelled key without one is reported, not
    /// probed: without a key the proxy would only say it was rejected.
    pub secret: Option<String>,
    /// The secret store could not be read for this key (as opposed to it
    /// holding none).
    pub unreadable: bool,
}

impl std::fmt::Debug for ProbeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeKey")
            .field("label", &self.label)
            .field("has_secret", &self.secret.is_some())
            .field("unreadable", &self.unreadable)
            .finish()
    }
}

/// What to probe.
#[derive(Clone)]
pub struct ProbeTarget {
    /// Root URL without a trailing slash.
    pub base_url: String,
    /// Management key, when stored.
    pub management_key: Option<String>,
    /// Client access keys, in order. With none, the client routes are
    /// probed once without a key.
    pub access_keys: Vec<ProbeKey>,
}

impl std::fmt::Debug for ProbeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeTarget")
            .field("base_url", &self.base_url)
            .field("has_management_key", &self.management_key.is_some())
            .field("access_keys", &self.access_keys)
            .finish()
    }
}

impl ProbeTarget {
    /// Builds a target with at most one unnamed client key.
    pub fn new(
        base_url: impl Into<String>,
        management_key: Option<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            management_key,
            access_keys: api_key
                .map(|secret| {
                    vec![ProbeKey {
                        label: None,
                        secret: Some(secret),
                        unreadable: false,
                    }]
                })
                .unwrap_or_default(),
        }
    }

    /// Replaces the client keys with labelled ones.
    #[must_use]
    pub fn with_access_keys(mut self, keys: Vec<ProbeKey>) -> Self {
        self.access_keys = keys;
        self
    }
}

/// Runs every probe and returns capabilities plus diagnostics.
pub async fn probe(http: &Client, target: &ProbeTarget) -> ProxyTestReport {
    // A profile may be entered with `/v1`; probes target the listener root.
    let mut normalized = target.clone();
    normalized.base_url = crate::overrides::root_base(&normalized.base_url);
    let target = &normalized;
    let mut diagnostics = Vec::new();
    let mut capabilities = ProxyCapabilities::unreachable(Utc::now());
    let started = Instant::now();
    let health = health(http, &target.base_url).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    if let Err(error) = health {
        diagnostics.push(error);
        return ProxyTestReport {
            capabilities,
            latency_ms,
            diagnostics,
        };
    }
    capabilities.reachable = true;

    probe_management(http, target, &mut capabilities, &mut diagnostics).await;
    let management = capabilities.management;
    let (routes, models) = tokio::join!(
        probe_management_routes(http, target, management),
        probe_models(http, target, management),
    );
    routes.fold_into(&mut capabilities, &mut diagnostics);
    models.fold_into(&mut capabilities, &mut diagnostics);

    diagnostics.sort_by_key(|diagnostic| match diagnostic.level {
        ProxyDiagnosticLevel::Error => 0,
        ProxyDiagnosticLevel::Warning => 1,
        ProxyDiagnosticLevel::Info => 2,
    });

    ProxyTestReport {
        capabilities,
        latency_ms,
        diagnostics,
    }
}

async fn health(http: &Client, base_url: &str) -> Result<(), ProxyDiagnostic> {
    let url = format!("{base_url}/healthz");
    let response = match http.head(&url).timeout(HEALTH_TIMEOUT).send().await {
        // Some reverse proxies refuse HEAD; a GET is still cheap.
        Ok(response)
            if matches!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_FOUND
                    | StatusCode::NOT_IMPLEMENTED
            ) =>
        {
            health_get(http, &url).await
        }
        Ok(response) => Ok(response),
        // Nobody answered: a GET would only wait for the same thing again.
        Err(error) if error.is_connect() || error.is_timeout() => Err(error),
        Err(_) => health_get(http, &url).await,
    }
    .map_err(|error| unreachable_diagnostic(&error))?;
    match response.status() {
        status if status.is_success() => Ok(()),
        StatusCode::NOT_FOUND => Err(ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Error,
            "not_a_proxy",
            "something answers at this address, but it has no /healthz",
            Some(
                "Point the base URL at CLIProxyAPI itself (its default port is 8317), not at a \
                 page or another service on that host"
                    .into(),
            ),
        )),
        status => Err(ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Error,
            "unhealthy",
            format!("/healthz returned HTTP {status}"),
            Some("Check the proxy's logs; rein only routes to a healthy listener".into()),
        )),
    }
}

async fn health_get(http: &Client, url: &str) -> reqwest::Result<Response> {
    http.get(url).timeout(HEALTH_TIMEOUT).send().await
}

/// Why nothing answered, as far as the connection says. The address itself is
/// left out: a base URL may carry credentials.
fn unreachable_diagnostic(error: &reqwest::Error) -> ProxyDiagnostic {
    let (code, message, hint) = if error.is_timeout() {
        (
            "timed_out",
            format!(
                "the proxy did not answer within {} seconds",
                HEALTH_TIMEOUT.as_secs()
            ),
            "Check that this host can reach the proxy: a firewall, a VPN or a sleeping machine \
             looks like this",
        )
    } else {
        match connect_failure(error) {
            Some(ConnectFailure::Refused) => (
                "connection_refused",
                "nothing is listening at the base URL".to_owned(),
                "Start CLIProxyAPI, or correct the port in the base URL (the default is 8317)",
            ),
            Some(ConnectFailure::Name) => (
                "name_not_found",
                "the base URL's host name could not be found".to_owned(),
                "Check the spelling of the host, and that this host can resolve it",
            ),
            Some(ConnectFailure::Tls) => (
                "tls_failed",
                "the secure connection to the proxy failed".to_owned(),
                "Use http:// if the proxy has no certificate, or fix the certificate it presents",
            ),
            None => (
                "unreachable",
                "could not reach the proxy's /healthz endpoint".to_owned(),
                "Check the base URL, that CLIProxyAPI is running, and DNS/TLS reachability",
            ),
        }
    };
    ProxyDiagnostic::new(
        ProxyDiagnosticLevel::Error,
        code,
        message,
        Some(hint.into()),
    )
}

enum ConnectFailure {
    Refused,
    Name,
    Tls,
}

/// The cause under a failed request, read from the error chain.
fn connect_failure(error: &reqwest::Error) -> Option<ConnectFailure> {
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>()
            && io.kind() == std::io::ErrorKind::ConnectionRefused
        {
            return Some(ConnectFailure::Refused);
        }
        let text = cause.to_string().to_ascii_lowercase();
        if text.contains("dns error") || text.contains("failed to lookup address") {
            return Some(ConnectFailure::Name);
        }
        if text.contains("certificate") || text.contains("tls") || text.contains("handshake") {
            return Some(ConnectFailure::Tls);
        }
        source = cause.source();
    }
    None
}

/// Why the management API refused a request.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// The key is wrong, or one is needed.
    Key,
    /// The address is locked out after repeated failures; how long is left,
    /// when the proxy says.
    LockedOut(Option<String>),
    /// Only the proxy's own machine may use the management API.
    LocalOnly,
    /// The proxy has no management key set.
    NotConfigured,
}

/// Reads a 401 or 403: CLIProxyAPI answers 403 for several different reasons
/// and says which in `{"error": …}`.
async fn refusal(mut response: Response) -> Refusal {
    let mut body = Vec::new();
    while body.len() < REFUSAL_LIMIT
        && let Ok(Some(chunk)) = response.chunk().await
    {
        body.extend_from_slice(&chunk);
    }
    body.truncate(REFUSAL_LIMIT);
    refusal_reason(&String::from_utf8_lossy(&body))
}

fn refusal_reason(body: &str) -> Refusal {
    let text = body.to_ascii_lowercase();
    if text.contains("banned") || text.contains("too many failed") {
        // A Go duration ("29m10s"); anything else in its place is dropped.
        let left = text.split("try again in ").nth(1).map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, 'h' | 'm' | 's' | '.'))
                .take(16)
                .collect::<String>()
        });
        return Refusal::LockedOut(left.filter(|left| !left.is_empty()));
    }
    if text.contains("remote management disabled") {
        return Refusal::LocalOnly;
    }
    if text.contains("management key not set") {
        return Refusal::NotConfigured;
    }
    Refusal::Key
}

async fn probe_management(
    http: &Client,
    target: &ProbeTarget,
    capabilities: &mut ProxyCapabilities,
    diagnostics: &mut Vec<ProxyDiagnostic>,
) {
    let url = format!("{}/v0/management/debug", target.base_url);
    let key = target.management_key.as_deref();
    let response = match client_get(http, &url, key, None).await {
        Ok(response) => response,
        Err(_) => {
            diagnostics.push(ProxyDiagnostic::new(
                ProxyDiagnosticLevel::Warning,
                "management_probe_failed",
                "could not probe the management API",
                Some("The client API may still work; retry the test".into()),
            ));
            capabilities.management = ProxyManagementAccess::Unknown;
            return;
        }
    };
    read_capability_headers(response.headers(), capabilities);

    let status = response.status();
    let (management, diagnostic) = match status {
        StatusCode::NOT_FOUND => (ProxyManagementAccess::Disabled, Some(management_disabled())),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => match refusal(response).await {
            Refusal::Key if key.is_none() => (
                ProxyManagementAccess::NeedsKey,
                Some(ProxyDiagnostic::new(
                    ProxyDiagnosticLevel::Warning,
                    "management_key_missing",
                    "the management API is available but no management key is stored",
                    Some(
                        "Add the management key to this profile to read aliases, cooldowns and \
                         optional routes"
                            .into(),
                    ),
                )),
            ),
            Refusal::Key => (
                ProxyManagementAccess::NeedsKey,
                Some(ProxyDiagnostic::new(
                    ProxyDiagnosticLevel::Error,
                    MANAGEMENT_KEY_REJECTED,
                    "the management API rejected the stored key",
                    Some(
                        "Replace the management key on this profile with the value of \
                         `remote-management.secret-key`, or the `MANAGEMENT_PASSWORD` environment \
                         value. The proxy locks this host out for 30 minutes after five wrong tries"
                            .into(),
                    ),
                )),
            ),
            Refusal::LockedOut(left) => (
                ProxyManagementAccess::Unknown,
                Some(ProxyDiagnostic::new(
                    ProxyDiagnosticLevel::Error,
                    MANAGEMENT_LOCKED_OUT,
                    match left {
                        Some(left) => format!(
                            "the proxy locked this host out of its management API after too many \
                             failed tries; {left} left"
                        ),
                        None => "the proxy locked this host out of its management API after too \
                                 many failed tries"
                            .into(),
                    },
                    Some(
                        "Check the management key, then probe again once the time is up, or \
                         restart CLIProxyAPI to lift it now"
                            .into(),
                    ),
                )),
            ),
            Refusal::LocalOnly => (
                ProxyManagementAccess::Disabled,
                Some(ProxyDiagnostic::new(
                    ProxyDiagnosticLevel::Warning,
                    "management_local_only",
                    "the proxy allows its management API only from its own machine",
                    Some(
                        "Set `remote-management.allow-remote: true` in CLIProxyAPI's config.yaml; \
                         rein can still use the client API"
                            .into(),
                    ),
                )),
            ),
            Refusal::NotConfigured => {
                (ProxyManagementAccess::Disabled, Some(management_disabled()))
            }
        },
        status if status.is_success() => {
            // The key works, or none is needed. Only now is a request without
            // a key worth its failed attempt: the authenticated requests that
            // follow clear it.
            let open = match key {
                None => true,
                Some(_) => client_get(http, &url, None, None)
                    .await
                    .is_ok_and(|response| response.status().is_success()),
            };
            if open {
                (
                    ProxyManagementAccess::Open,
                    Some(ProxyDiagnostic::new(
                        ProxyDiagnosticLevel::Warning,
                        "management_open",
                        "the management API answered without a key",
                        Some(
                            "Configure `remote-management.secret-key` so the management plane is \
                             not open"
                                .into(),
                        ),
                    )),
                )
            } else {
                (ProxyManagementAccess::Available, None)
            }
        }
        status => (
            ProxyManagementAccess::Unknown,
            Some(ProxyDiagnostic::new(
                ProxyDiagnosticLevel::Warning,
                "management_unexpected_status",
                format!("the management probe returned HTTP {status}"),
                Some("Retry; if this persists, check the proxy's reverse-proxy rules".into()),
            )),
        ),
    };
    capabilities.management = management;
    diagnostics.extend(diagnostic);
}

fn management_disabled() -> ProxyDiagnostic {
    ProxyDiagnostic::new(
        ProxyDiagnosticLevel::Warning,
        "management_disabled",
        "the management API is not enabled on this proxy",
        Some(
            "Set `remote-management.secret-key` in CLIProxyAPI's config.yaml (or \
             MANAGEMENT_PASSWORD) and restart it; rein can still use the client API"
                .into(),
        ),
    )
}

/// What the authenticated management routes answered.
#[derive(Default)]
struct ManagementRoutes {
    probed: bool,
    usage_queue: bool,
    legacy_usage: bool,
    api_key_usage: bool,
    v8_config: bool,
    v8_etag: Option<String>,
    performance: bool,
    credentials_verify: bool,
    cooldowns: bool,
    quota_providers: bool,
}

impl ManagementRoutes {
    fn fold_into(
        self,
        capabilities: &mut ProxyCapabilities,
        diagnostics: &mut Vec<ProxyDiagnostic>,
    ) {
        if self.probed
            && capabilities.management == ProxyManagementAccess::Available
            && !self.v8_config
            && !self.usage_queue
            && !self.api_key_usage
        {
            diagnostics.push(ProxyDiagnostic::new(
                ProxyDiagnosticLevel::Info,
                "management_basic",
                "the management API is reachable but exposes none of the optional v8/usage routes",
                Some("This looks like an older CLIProxyAPI; client routing is unaffected".into()),
            ));
        }
        capabilities.usage_queue = self.usage_queue;
        capabilities.legacy_usage = self.legacy_usage;
        capabilities.api_key_usage = self.api_key_usage;
        capabilities.v8_config = self.v8_config;
        capabilities.v8_etag = self.v8_etag;
        capabilities.performance = self.performance;
        capabilities.credentials_verify = self.credentials_verify;
        capabilities.cooldowns = self.cooldowns;
        capabilities.quota_providers = self.quota_providers;
    }
}

/// Probes the optional management routes, all at once: step 2 already proved
/// the key.
async fn probe_management_routes(
    http: &Client,
    target: &ProbeTarget,
    management: ProxyManagementAccess,
) -> ManagementRoutes {
    let Some(key) = target.management_key.as_deref() else {
        return ManagementRoutes::default();
    };
    if !matches!(
        management,
        ProxyManagementAccess::Open | ProxyManagementAccess::Available
    ) {
        return ManagementRoutes::default();
    }
    let get = |path: &'static str| async move {
        let url = format!("{}{path}", target.base_url);
        client_get(http, &url, Some(key), None).await.ok()
    };
    let read = |path: &'static str| async move {
        get(path)
            .await
            .filter(|response| response.status().is_success())
    };
    let quota_providers = async {
        let value = read("/v0/management/quota/providers")
            .await?
            .json::<Value>()
            .await
            .ok()?;
        let providers = value.get("providers")?.as_array()?;
        Some(!providers.is_empty())
    };
    let (
        usage_queue,
        legacy_usage,
        api_key_usage,
        v8_config,
        performance,
        verify,
        cooldowns,
        quota_providers,
    ) = tokio::join!(
        // Reading the queue removes records from it. A count of zero takes
        // none: the route refuses it, which proves the route is there.
        get("/v0/management/usage-queue?count=0"),
        read("/v0/management/usage"),
        read("/v0/management/api-key-usage"),
        read("/v8/management/config"),
        read("/v8/management/performance?limit=1"),
        post_empty(
            http,
            format!("{}/v8/management/credentials/verify", target.base_url),
            key
        ),
        read("/v0/management/auth-files?page=1&page_size=1"),
        quota_providers,
    );
    ManagementRoutes {
        probed: true,
        usage_queue: usage_queue.is_some_and(|response| {
            response.status().is_success() || response.status() == StatusCode::BAD_REQUEST
        }),
        legacy_usage: legacy_usage.is_some(),
        api_key_usage: api_key_usage.is_some(),
        v8_config: v8_config.is_some(),
        v8_etag: v8_config.and_then(|response| header(response.headers(), "etag")),
        performance: performance.is_some(),
        // 400/422 means the route exists but the empty body is invalid; only
        // 404 proves the upstream-only route is absent.
        credentials_verify: verify.is_some_and(|response| {
            !matches!(
                response.status(),
                StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            )
        }),
        cooldowns: cooldowns.is_some(),
        quota_providers: quota_providers.unwrap_or(false),
    }
}

/// What the client model routes answered, over every access key.
#[derive(Default)]
struct ModelRoutes {
    openai: bool,
    claude: bool,
    gemini: bool,
    enriched: bool,
    diagnostics: Vec<ProxyDiagnostic>,
}

impl ModelRoutes {
    fn merge(&mut self, other: Self) {
        self.openai |= other.openai;
        self.claude |= other.claude;
        self.gemini |= other.gemini;
        self.enriched |= other.enriched;
        self.diagnostics.extend(other.diagnostics);
    }

    fn fold_into(
        self,
        capabilities: &mut ProxyCapabilities,
        diagnostics: &mut Vec<ProxyDiagnostic>,
    ) {
        capabilities.openai_models = self.openai;
        capabilities.claude_models = self.claude;
        capabilities.gemini_models = self.gemini;
        capabilities.fork_model_enrichment = self.enriched;
        diagnostics.extend(self.diagnostics);
    }
}

async fn probe_models(
    http: &Client,
    target: &ProbeTarget,
    management: ProxyManagementAccess,
) -> ModelRoutes {
    let keys = if target.access_keys.is_empty() {
        vec![ProbeKey::default()]
    } else {
        target.access_keys.clone()
    };
    // Read only to tell a key the fork restricts (`client-keys[].models`)
    // from a proxy that simply serves nothing, when a key lists no models.
    let config = match target.management_key.as_deref() {
        Some(key)
            if matches!(
                management,
                ProxyManagementAccess::Available | ProxyManagementAccess::Open
            ) =>
        {
            crate::models::read_management_config(http, key, &target.base_url).await
        }
        _ => None,
    };
    let config = config.as_ref();
    let mut found = ModelRoutes::default();
    // A named key with no secret to send: say so instead of probing keyless
    // and reporting the proxy's rejection.
    let (missing, usable): (Vec<_>, Vec<_>) = keys
        .iter()
        .partition(|key| key.label.is_some() && key.secret.is_none());
    for key in missing {
        let label = key.label.as_deref().unwrap_or_default();
        found.diagnostics.push(if key.unreadable {
            ProxyDiagnostic::new(
                ProxyDiagnosticLevel::Error,
                "client_key_unreadable",
                format!("the secret for key “{label}” could not be read on this host"),
                Some("Unlock the OS keychain on this host, or replace the key".into()),
            )
        } else {
            ProxyDiagnostic::new(
                ProxyDiagnosticLevel::Error,
                "client_key_missing",
                format!("no secret is stored for key “{label}” on this host"),
                Some("Replace the key to store it again".into()),
            )
        });
    }
    // The keys do not depend on each other; `buffered` keeps their order. The
    // requests are listed first: a stream that maps borrowed keys as it goes
    // is not `Send` to the compiler, and the daemon probes on a spawned task.
    let mut requests = Vec::with_capacity(usable.len());
    for key in &usable {
        let restricted = config.is_some_and(|config| {
            key.secret
                .as_deref()
                .is_some_and(|secret| crate::models::key_allowlist(config, secret).is_some())
        });
        requests.push(probe_key_models(http, &target.base_url, key, restricted));
    }
    let answers: Vec<_> = futures::stream::iter(requests)
        .buffered(KEY_CONCURRENCY)
        .collect()
        .await;

    // Statuses of `/v1/models` that were not about the key (404, 5xx), per
    // probed key: reported once for the route when every key saw the same,
    // by key otherwise.
    let probed = usable.len();
    let mut route_failures: Vec<(Option<&str>, StatusCode)> = Vec::new();
    let mut unreachable = false;
    for (key, (outcome, answer)) in usable.iter().zip(answers) {
        found.merge(answer);
        match outcome {
            KeyProbe::Unreachable => unreachable = true,
            KeyProbe::RouteStatus(status) => route_failures.push((key.label.as_deref(), status)),
            KeyProbe::Done => {}
        }
    }
    if unreachable {
        // About the route, not a key: said once however many keys saw it.
        found.diagnostics.push(ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Warning,
            "models_unreachable",
            "the client model list could not be read",
            Some("Check the proxy's /v1 route, then probe again".into()),
        ));
    }
    let shared = route_failures
        .first()
        .map(|(_, status)| *status)
        .filter(|first| {
            route_failures.len() == probed
                && route_failures.iter().all(|(_, status)| status == first)
        });
    match shared {
        Some(status) => {
            found
                .diagnostics
                .push(auth_diagnostic(status, "client model list", None));
        }
        None => {
            for (label, status) in route_failures {
                found
                    .diagnostics
                    .push(auth_diagnostic(status, "client model list", label));
            }
        }
    }
    found
}

/// How one key's model probe ended.
enum KeyProbe {
    /// The model route answered (whatever it said about the key).
    Done,
    /// `/v1/models` failed for a reason that is not the key (404, 5xx).
    RouteStatus(StatusCode),
    /// The model route could not be reached at all.
    Unreachable,
}

/// Probes the three model shapes with one key at once, reporting a rejected
/// key. A route failure that is not about the key is returned for the caller
/// to report once.
async fn probe_key_models(
    http: &Client,
    base_url: &str,
    key: &ProbeKey,
    restricted: bool,
) -> (KeyProbe, ModelRoutes) {
    let secret = key.secret.as_deref();
    let models = format!("{base_url}/v1/models");
    let gemini_models = format!("{base_url}/v1beta/models");
    let (openai, claude, gemini) = tokio::join!(
        // OpenAI shape: no identifying header at all.
        client_get(http, &models, secret, None),
        // Claude shape: Anthropic-Version selects the format, not the path.
        client_get(
            http,
            &models,
            secret,
            Some(("anthropic-version", "2023-06-01"))
        ),
        client_get(http, &gemini_models, secret, None),
    );
    let mut found = ModelRoutes::default();

    let outcome = match openai {
        Err(_) => KeyProbe::Unreachable,
        Ok(response) if response.status().is_success() => {
            let value = response.json::<Value>().await.unwrap_or(Value::Null);
            let data = value.get("data").and_then(Value::as_array);
            let listed = data.is_some_and(|data| !data.is_empty());
            found.openai = listed;
            found.enriched = data.is_some_and(|data| {
                data.iter().any(|entry| {
                    entry.get("max_output_length").is_some()
                        || entry.get("reasoning_parameters").is_some()
                })
            });
            if !listed && let Some(label) = &key.label {
                found
                    .diagnostics
                    .push(no_models_diagnostic(label, restricted));
            }
            KeyProbe::Done
        }
        Ok(response) => match response.status() {
            status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                found.diagnostics.push(auth_diagnostic(
                    status,
                    "client model list",
                    key.label.as_deref(),
                ));
                KeyProbe::Done
            }
            status => KeyProbe::RouteStatus(status),
        },
    };

    if let Ok(response) = claude
        && response.status().is_success()
    {
        let value = response.json::<Value>().await.unwrap_or(Value::Null);
        found.claude = value
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|data| {
                data.iter().any(|entry| {
                    entry.get("type").and_then(Value::as_str) == Some("model")
                        || entry.get("max_input_tokens").is_some()
                })
            });
    }

    if let Ok(response) = gemini
        && response.status().is_success()
    {
        let value = response.json::<Value>().await.unwrap_or(Value::Null);
        found.gemini = value
            .get("models")
            .and_then(Value::as_array)
            .is_some_and(|models| !models.is_empty());
    }
    (outcome, found)
}

/// A key that is accepted but lists nothing. Blames the key only when the
/// fork's config restricts it; otherwise the proxy may simply have nothing
/// configured.
fn no_models_diagnostic(label: &str, restricted: bool) -> ProxyDiagnostic {
    if restricted {
        ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Warning,
            "client_key_no_models",
            format!(
                "the access key “{label}” lists no models: its `client-keys` model list matches \
                 none the proxy serves"
            ),
            Some(
                "Check that the key's `client-keys[].models` names models the proxy serves".into(),
            ),
        )
    } else {
        ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Warning,
            "client_key_no_models",
            format!("the proxy lists no models for the access key “{label}”"),
            Some("Check that the proxy has a provider or credential configured".into()),
        )
    }
}

fn auth_diagnostic(status: StatusCode, what: &str, label: Option<&str>) -> ProxyDiagnostic {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Error,
            "client_key_rejected",
            match label {
                Some(label) => {
                    format!("the proxy rejected the access key “{label}” for the {what}")
                }
                None => format!("the proxy rejected the client API key for the {what}"),
            },
            Some(match label {
                Some(_) => "Replace this access key with one from `access.api-keys` or \
                            `client-keys`, or remove it from the profile"
                    .into(),
                None => {
                    "Replace the API key on this profile with one from `access.api-keys`".into()
                }
            }),
        ),
        StatusCode::NOT_FOUND => ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Warning,
            "client_route_absent",
            match label {
                Some(label) => format!("{what} returned 404 for the access key “{label}”"),
                None => format!("{what} returned 404"),
            },
            Some("Check that the base URL points at the CLIProxyAPI listener root".into()),
        ),
        status => ProxyDiagnostic::new(
            ProxyDiagnosticLevel::Warning,
            "client_route_status",
            match label {
                Some(label) => {
                    format!("{what} returned HTTP {status} for the access key “{label}”")
                }
                None => format!("{what} returned HTTP {status}"),
            },
            Some("Retry; if this persists, check the proxy's logs".into()),
        ),
    }
}

fn read_capability_headers(headers: &HeaderMap, capabilities: &mut ProxyCapabilities) {
    capabilities.version = header(headers, "x-cpa-version");
    capabilities.commit = header(headers, "x-cpa-commit");
    capabilities.build_date = header(headers, "x-cpa-build-date");
    capabilities.plugin_support = header(headers, "x-cpa-support-plugin").as_deref() == Some("1");
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn client_get(
    http: &Client,
    url: &str,
    secret: Option<&str>,
    header: Option<(&'static str, &'static str)>,
) -> reqwest::Result<Response> {
    let mut request = http.get(url).timeout(PROBE_TIMEOUT);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    if let Some(key) = secret {
        request = request.header(AUTHORIZATION, bearer(key));
    }
    request.send().await
}

fn bearer(key: &str) -> HeaderValue {
    let mut value = HeaderValue::from_str(&format!("Bearer {key}")).unwrap_or_else(|_| {
        // A key with characters that cannot be a header value is unusable; the
        // request will be rejected upstream and no key is echoed.
        HeaderValue::from_static("Bearer")
    });
    value.set_sensitive(true);
    value
}

async fn post_empty(http: &Client, url: String, key: &str) -> Option<Response> {
    http.post(url)
        .timeout(PROBE_TIMEOUT)
        .header(AUTHORIZATION, bearer(key))
        .json(&serde_json::json!({}))
        .send()
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon spawns probes; this crate alone would not notice one that
    /// cannot move between threads.
    #[tokio::test]
    async fn a_probe_can_run_on_a_spawned_task() {
        let target = ProbeTarget::new("http://127.0.0.1:9", None, None);
        let task = tokio::spawn(async move { probe(&Client::new(), &target).await });
        assert!(!task.await.expect("probe").capabilities.reachable);
    }

    #[test]
    fn a_refusal_says_which_kind_it_is() {
        let reason = |text: &str| refusal_reason(&format!(r#"{{"error":"{text}"}}"#));
        assert_eq!(reason("invalid management key"), Refusal::Key);
        assert_eq!(reason("missing management key"), Refusal::Key);
        assert_eq!(refusal_reason(""), Refusal::Key);
        assert_eq!(
            reason("IP banned due to too many failed attempts. Try again in 29m10s"),
            Refusal::LockedOut(Some("29m10s".into()))
        );
        // Only a duration is repeated to the person, never other text.
        assert_eq!(
            reason("IP banned due to too many failed attempts. Try again in <b>"),
            Refusal::LockedOut(None)
        );
        assert_eq!(reason("remote management disabled"), Refusal::LocalOnly);
        assert_eq!(
            reason("remote management key not set"),
            Refusal::NotConfigured
        );
    }
}
