//! How much is left on each credential a CLIProxyAPI profile holds (ADR-064).
//!
//! Upstream CLIProxyAPI and the fork expose the same management routes for
//! this, so nothing here reads a version string:
//!
//! 1. `GET /v0/management/auth-files` lists the credentials (with their
//!    cooldowns and the passive `quota.signals` of the last upstream
//!    response); a 404 retries `GET /v8/management/credentials` once.
//! 2. For Codex, Claude and Antigravity credentials, `POST
//!    /v0/management/api-call` asks the provider's own usage endpoint with the
//!    credential's token (the proxy substitutes `$TOKEN$`); a 404 retries
//!    `POST /v8/management/requests/api-call` once and the answer is
//!    remembered for the rest of the read.
//! 3. A credential with `supports_quota` (a quota plugin or a declarative
//!    probe) is read with `POST /v0/management/quota/fetch`, falling back to the
//!    v8 plugin route when the credential names its plugin.
//! 4. When no live read works, the passive header snapshot is shown, marked
//!    `observed` with the time it was taken.
//!
//! Each account carries an identity (ADR-065) so the daemon can list it once
//! when the same account is also signed in locally or read through another
//! machine's profile: the email (plus the ChatGPT workspace for Codex) when
//! the credential lists one. An Antigravity credential is named by its
//! Google account, asked from `userinfo` through `api-call` as a step of its
//! own, beside the quota read and whichever quota path answers, with the
//! email kept as an alias. A profile on a remote endpoint gets a `hub` key
//! so two machines' profiles for one proxy are shown once.
//!
//! Optional calls (Codex reset credits, Antigravity `userinfo`) never sit on
//! the read's critical path: each starts beside the quota call with a small
//! budget of its own that also ends before the profile's deadline, and is
//! attached only if it answered in time.
//!
//! Every request of one profile read, quota or optional, goes through one
//! set of [`CONCURRENCY`] slots, and a quota request waiting takes the next
//! free slot before any optional one, so enrichment never starves a quota
//! read. Each request also ends by the profile's deadline ([`READ_BUDGET`]):
//! a reader that tries several calls (both Cloud Code hosts, a live read
//! then a quota plugin) keeps whatever usable windows arrived before it, and
//! a later call running out of time never discards them.
//!
//! Provider replies can carry tokens: only the fields below are read, and a
//! failure is described by its HTTP status alone. A disabled credential is
//! listed without being probed. Each call has [`CALL_TIMEOUT`].

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use futures::StreamExt;
use rein_protocol::{
    AccountLimit, AccountLimitDetailCode, AccountLimitSource, AccountLimitSourceKind,
    AccountLimitSourceState, AccountLimitState, HarnessKind, LimitWindow, LimitWindowKind,
};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Map, Value, json};

use rein_harness::account_limits::antigravity as cloud_code;
use rein_harness::account_limits::identity;

use crate::profiles::ResolvedProfile;

/// Timeout for one management or provider call.
/// What a person reads when the proxy refused the management key.
const KEY_REJECTED: &str = "the proxy rejected the management key";

const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound on one profile's whole read.
const READ_BUDGET: Duration = Duration::from_secs(25);

/// Budget for Codex's optional reset-credits call, which runs beside the
/// usage call.
const CREDITS_BUDGET: Duration = Duration::from_secs(5);

/// Budget for Antigravity's `userinfo` call, which runs beside the quota
/// read.
const IDENTITY_BUDGET: Duration = Duration::from_secs(5);

/// An optional call ends at least this long before the profile's deadline,
/// so waiting for it never costs the reading it accompanies.
const OPTIONAL_MARGIN: Duration = Duration::from_millis(500);

/// The time limits of one profile read.
#[derive(Clone, Copy, Debug)]
struct Budgets {
    read: Duration,
    credits: Duration,
    identity: Duration,
}

impl Budgets {
    const DEFAULT: Self = Self {
        read: READ_BUDGET,
        credits: CREDITS_BUDGET,
        identity: IDENTITY_BUDGET,
    };
}

/// When an optional call that starts now must have answered: its own
/// budget, and never later than [`OPTIONAL_MARGIN`] before `deadline`.
fn optional_deadline(budget: Duration, deadline: tokio::time::Instant) -> tokio::time::Instant {
    let own = tokio::time::Instant::now() + budget;
    let last = deadline
        .checked_sub(OPTIONAL_MARGIN)
        .unwrap_or_else(tokio::time::Instant::now);
    own.min(last)
}

/// Requests in flight at once per profile (and accounts read at once).
const CONCURRENCY: usize = 4;

/// How long past the deadline an account's read may run before the
/// backstop gives up on it; every request ends by the deadline itself.
const BACKSTOP_GRACE: Duration = Duration::from_secs(1);

/// Accounts read per profile; anything past this is listed unread.
const MAX_ACCOUNTS: usize = 200;

const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// Anthropic's OAuth usage endpoint answers 429 without a Claude Code
/// user agent; the version only needs to look current.
const CLAUDE_USER_AGENT: &str = "claude-code/2.1.333";

const FIVE_HOURS: u32 = 5 * 60;
const ONE_DAY: u32 = 24 * 60;
const ONE_WEEK: u32 = 7 * ONE_DAY;
const ONE_MONTH: u32 = 30 * ONE_DAY;

/// Reads every credential's limits on one profile.
///
/// Never fails: a profile that cannot be read is a source whose `state`
/// says why. `harnesses` is left empty for the caller to fill in.
pub async fn read_account_limits(http: &Client, profile: &ResolvedProfile) -> AccountLimitSource {
    read_with(http, profile, Budgets::DEFAULT).await.0
}

/// The source for a key the proxy already refused, without asking again.
pub(crate) fn rejected_source(profile: &ResolvedProfile) -> AccountLimitSource {
    AccountLimitSource {
        id: profile.id.as_str().to_owned(),
        kind: AccountLimitSourceKind::Proxy,
        label: profile.name.clone(),
        state: AccountLimitSourceState::ManagementKeyRejected,
        detail: Some(KEY_REJECTED.into()),
        checked_at: Utc::now(),
        hub: hub_identity(&profile.base_url),
        ..AccountLimitSource::default()
    }
}

/// The source, and the most requests that were in flight at once.
async fn read_with(
    http: &Client,
    profile: &ResolvedProfile,
    budgets: Budgets,
) -> (AccountLimitSource, usize) {
    let checked_at = Utc::now();
    let mut source = AccountLimitSource {
        id: profile.id.as_str().to_owned(),
        kind: AccountLimitSourceKind::Proxy,
        label: profile.name.clone(),
        harnesses: Vec::new(),
        state: AccountLimitSourceState::Ok,
        detail: None,
        accounts: Vec::new(),
        checked_at,
        hub: hub_identity(&profile.base_url),
        ..AccountLimitSource::default()
    };
    let Some(key) = profile.management_key.as_deref() else {
        source.state = AccountLimitSourceState::ManagementKeyMissing;
        source.detail = Some(if profile.has_management_key {
            "the management key could not be read on this host".into()
        } else {
            "add a management key to this profile to read its accounts".into()
        });
        return (source, 0);
    };
    let deadline = tokio::time::Instant::now() + budgets.read;
    let management = Management {
        http,
        base: crate::overrides::root_base(&profile.base_url),
        key,
        api_call: AtomicU8::new(ROUTE_UNKNOWN),
        deadline,
        slots: Slots::new(CONCURRENCY),
    };
    let files = match management.credentials().await {
        Ok(files) => files,
        Err((state, detail)) => {
            source.state = state;
            source.detail = Some(detail);
            return (source, management.slots.max_in_flight());
        }
    };
    let management = &management;
    // Accounts finish in any order, so a slow one never keeps a finished
    // one's place (and the next account waiting) until it ends; the
    // listing's order is restored afterwards.
    let mut accounts: Vec<(usize, AccountLimit)> =
        futures::stream::iter(files.into_iter().enumerate())
            .map(|(index, file)| async move {
                let base = account_base(&file, checked_at);
                if index >= MAX_ACCOUNTS {
                    let account = AccountLimit {
                        state: AccountLimitState::Error,
                        detail: Some(format!("only the first {MAX_ACCOUNTS} accounts are read")),
                        // Reading again would leave it out again: never retried.
                        detail_code: Some(AccountLimitDetailCode::TooManyAccounts),
                        ..base
                    };
                    return (index, account);
                }
                let read = read_account(management, &file, base.clone(), deadline, budgets);
                // A backstop only: every request ends by the deadline, so the
                // read keeps whatever arrived before it.
                let account = match tokio::time::timeout_at(deadline + BACKSTOP_GRACE, read).await {
                    Ok(account) => account,
                    Err(_) => out_of_time(&file, base, budgets.read),
                };
                (index, account)
            })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
    accounts.sort_unstable_by_key(|(index, _)| *index);
    source.accounts = accounts.into_iter().map(|(_, account)| account).collect();
    (source, management.slots.max_in_flight())
}

/// An account whose live read did not finish within the profile's budget:
/// what the proxy last observed when it has that, else an error.
fn out_of_time(file: &Value, mut account: AccountLimit, budget: Duration) -> AccountLimit {
    let late = format!("the read did not finish within {}s", budget.as_secs());
    let (observed, plan) = observed_windows(&account.provider, file, account.checked_at);
    if observed.is_empty() {
        account.state = AccountLimitState::Error;
        account.detail = Some(late);
    } else {
        account.windows = observed;
        account.plan = account.plan.or(plan);
        account.detail = Some(format!(
            "{late}; showing what the last proxied response reported"
        ));
    }
    account
}

// ---------------------------------------------------------------------------
// Management calls
// ---------------------------------------------------------------------------

const ROUTE_UNKNOWN: u8 = 0;
const ROUTE_V0: u8 = 1;
const ROUTE_V8: u8 = 2;
const ROUTE_ABSENT: u8 = 3;

const API_CALL_V0: &str = "/v0/management/api-call";
const API_CALL_V8: &str = "/v8/management/requests/api-call";

/// One profile's management API, for the length of one read.
struct Management<'a> {
    http: &'a Client,
    base: String,
    key: &'a str,
    /// Which `api-call` route answered first, so later accounts skip a
    /// 404 (`ROUTE_*`).
    api_call: AtomicU8,
    /// Every request ends by this.
    deadline: tokio::time::Instant,
    /// The profile's request slots.
    slots: Slots,
}

/// Whether a request reads quota (or lists credentials) or only enriches a
/// reading (reset credits, `userinfo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Priority {
    Quota,
    Enrichment,
}

/// A profile read's request slots: at most `free` requests in flight, and a
/// waiting quota request is always served before a waiting enrichment one.
struct Slots {
    state: std::sync::Mutex<SlotState>,
    freed: tokio::sync::Notify,
}

#[derive(Default)]
struct SlotState {
    free: usize,
    quota_waiting: usize,
    in_flight: usize,
    max_in_flight: usize,
}

impl Slots {
    fn new(slots: usize) -> Self {
        Self {
            state: std::sync::Mutex::new(SlotState {
                free: slots,
                ..SlotState::default()
            }),
            freed: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The most requests that were in flight at once.
    fn max_in_flight(&self) -> usize {
        self.lock().max_in_flight
    }

    /// Waits for a slot. Dropping the wait gives up its place.
    async fn acquire(&self, priority: Priority) -> Slot<'_> {
        let mut waiting = Waiting {
            slots: self,
            counted: false,
        };
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            {
                let mut state = self.lock();
                if state.free > 0 && (priority == Priority::Quota || state.quota_waiting == 0) {
                    state.free -= 1;
                    if std::mem::take(&mut waiting.counted) {
                        state.quota_waiting -= 1;
                    }
                    state.in_flight += 1;
                    state.max_in_flight = state.max_in_flight.max(state.in_flight);
                    return Slot { slots: self };
                }
                if priority == Priority::Quota && !waiting.counted {
                    state.quota_waiting += 1;
                    waiting.counted = true;
                }
            }
            freed.await;
        }
    }
}

/// A quota request's place in the queue, given up when dropped.
struct Waiting<'a> {
    slots: &'a Slots,
    counted: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.counted {
            self.slots.lock().quota_waiting -= 1;
            // An enrichment request may go now.
            self.slots.freed.notify_waiters();
        }
    }
}

/// One request's slot, freed when dropped.
struct Slot<'a> {
    slots: &'a Slots,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.slots.lock();
            state.free += 1;
            state.in_flight -= 1;
        }
        self.slots.freed.notify_waiters();
    }
}

/// What one management request came back with.
enum Fetch {
    /// A 2xx with a JSON body.
    Json(Value),
    /// A 2xx whose body was not JSON.
    Invalid,
    /// Any other status.
    Status(StatusCode),
    /// No answer within [`CALL_TIMEOUT`].
    Timeout,
    /// The request could not be sent.
    Transport,
}

/// Why one account's live read failed.
#[derive(Debug)]
struct Failure {
    detail: String,
    /// The proxy cannot do this kind of read at all (as opposed to this one
    /// read failing).
    unsupported: bool,
    /// Why, when reading again cannot fix it.
    code: Option<AccountLimitDetailCode>,
}

impl Failure {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            unsupported: false,
            code: None,
        }
    }

    fn unsupported(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            unsupported: true,
            code: None,
        }
    }

    fn rejected(detail: impl Into<String>) -> Self {
        Self {
            code: Some(AccountLimitDetailCode::KeyRejected),
            ..Self::new(detail)
        }
    }
}

impl Management<'_> {
    /// One management request: in a slot (quota first), within
    /// [`CALL_TIMEOUT`], and never past the profile's deadline.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        priority: Priority,
    ) -> Fetch {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .timeout(CALL_TIMEOUT)
            .header(AUTHORIZATION, bearer(self.key));
        if let Some(body) = body {
            request = request.json(body);
        }
        let call = async {
            let _slot = self.slots.acquire(priority).await;
            match request.send().await {
                Ok(response) if response.status().is_success() => {
                    match response.json::<Value>().await {
                        Ok(value) => Fetch::Json(value),
                        Err(_) => Fetch::Invalid,
                    }
                }
                Ok(response) => Fetch::Status(response.status()),
                Err(error) if error.is_timeout() => Fetch::Timeout,
                Err(_) => Fetch::Transport,
            }
        };
        tokio::time::timeout_at(self.deadline, call)
            .await
            .unwrap_or(Fetch::Timeout)
    }

    /// Every credential the proxy holds, from `auth-files` or its v8 name.
    async fn credentials(&self) -> Result<Vec<Value>, (AccountLimitSourceState, String)> {
        let mut fetch = self
            .send(
                Method::GET,
                "/v0/management/auth-files",
                None,
                Priority::Quota,
            )
            .await;
        if matches!(fetch, Fetch::Status(StatusCode::NOT_FOUND)) {
            let v8 = self
                .send(
                    Method::GET,
                    "/v8/management/credentials",
                    None,
                    Priority::Quota,
                )
                .await;
            if !matches!(v8, Fetch::Status(StatusCode::NOT_FOUND)) {
                fetch = v8;
            }
        }
        match fetch {
            // Only a `files` array is a listing: a 200 without one (a
            // gateway page, a changed shape) must not read as an empty pool,
            // which would make every credential look removed.
            Fetch::Json(value) => value
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| {
                    (
                        AccountLimitSourceState::Unsupported,
                        "the credential list has no `files` array".into(),
                    )
                }),
            Fetch::Invalid => Err((
                AccountLimitSourceState::Unsupported,
                "the credential list was not valid JSON".into(),
            )),
            Fetch::Status(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Err((
                AccountLimitSourceState::ManagementKeyRejected,
                KEY_REJECTED.into(),
            )),
            Fetch::Status(StatusCode::NOT_FOUND) => Err((
                AccountLimitSourceState::Unsupported,
                "the proxy does not list credentials (HTTP 404): its management API is off \
                 or predates credential listing"
                    .into(),
            )),
            Fetch::Status(status) if status.is_server_error() => Err((
                AccountLimitSourceState::Unreachable,
                format!("the proxy answered HTTP {}", status.as_u16()),
            )),
            Fetch::Status(status) => Err((
                AccountLimitSourceState::Unsupported,
                format!("the credential list answered HTTP {}", status.as_u16()),
            )),
            Fetch::Timeout => Err((
                AccountLimitSourceState::Unreachable,
                "the proxy did not list its credentials in time".into(),
            )),
            Fetch::Transport => Err((
                AccountLimitSourceState::Unreachable,
                "could not reach the proxy".into(),
            )),
        }
    }

    /// Asks a provider URL through the credential and returns the reply
    /// body. Only a 2xx provider answer is returned.
    async fn api_call(
        &self,
        priority: Priority,
        auth_index: &str,
        method: &str,
        url: &str,
        header: Map<String, Value>,
        data: Option<Value>,
    ) -> Result<String, Failure> {
        let mut body = json!({
            "auth_index": auth_index,
            "method": method,
            "url": url,
            "header": header,
        });
        if let Some(data) = data {
            // The proxy takes the request body as a string.
            body["data"] = Value::String(data.to_string());
        }
        let routes: &[(u8, &str)] = match self.api_call.load(Ordering::Relaxed) {
            ROUTE_V0 => &[(ROUTE_V0, API_CALL_V0)],
            ROUTE_V8 => &[(ROUTE_V8, API_CALL_V8)],
            ROUTE_ABSENT => &[],
            _ => &[(ROUTE_V0, API_CALL_V0), (ROUTE_V8, API_CALL_V8)],
        };
        for (route, path) in routes {
            match self.send(Method::POST, path, Some(&body), priority).await {
                Fetch::Status(StatusCode::NOT_FOUND) => continue,
                Fetch::Json(reply) => {
                    self.api_call.store(*route, Ordering::Relaxed);
                    let status = reply
                        .get("status_code")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if !(200..300).contains(&status) {
                        return Err(Failure::new(format!("the provider answered HTTP {status}")));
                    }
                    return Ok(reply
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned());
                }
                other => return Err(management_failure(other, "api-call")),
            }
        }
        self.api_call.store(ROUTE_ABSENT, Ordering::Relaxed);
        Err(Failure::unsupported(
            "this proxy has no api-call route for live reads",
        ))
    }

    /// Runs the credential's quota plugin or declarative probe.
    async fn quota_fetch(&self, auth_index: &str, plugin: Option<&str>) -> Result<Value, Failure> {
        let body = json!({ "auth_index": auth_index });
        let mut fetch = self
            .send(
                Method::POST,
                "/v0/management/quota/fetch",
                Some(&body),
                Priority::Quota,
            )
            .await;
        if matches!(fetch, Fetch::Status(StatusCode::NOT_FOUND))
            && let Some(plugin) = plugin.filter(|plugin| is_path_safe(plugin))
        {
            fetch = self
                .send(
                    Method::POST,
                    &format!("/v8/management/plugins/{plugin}/quota"),
                    Some(&body),
                    Priority::Quota,
                )
                .await;
        }
        match fetch {
            Fetch::Json(value) => Ok(value),
            Fetch::Status(StatusCode::NOT_IMPLEMENTED) => Err(Failure::unsupported(
                "no quota plugin is registered for this credential",
            )),
            Fetch::Status(StatusCode::NOT_FOUND) => Err(Failure::unsupported(
                "this proxy has no quota route for this credential (HTTP 404)",
            )),
            other => Err(management_failure(other, "quota")),
        }
    }
}

fn management_failure(fetch: Fetch, what: &str) -> Failure {
    match fetch {
        Fetch::Status(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
            Failure::rejected(KEY_REJECTED)
        }
        Fetch::Status(status) => Failure::new(format!(
            "the proxy's {what} request answered HTTP {}",
            status.as_u16()
        )),
        Fetch::Invalid => Failure::new(format!("the proxy's {what} reply was not valid JSON")),
        Fetch::Timeout => {
            Failure::new(format!("the proxy's {what} request did not answer in time"))
        }
        Fetch::Transport | Fetch::Json(_) => {
            Failure::new(format!("the proxy's {what} request failed"))
        }
    }
}

fn is_path_safe(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn bearer(key: &str) -> HeaderValue {
    let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
        .unwrap_or_else(|_| HeaderValue::from_static("Bearer"));
    value.set_sensitive(true);
    value
}

// ---------------------------------------------------------------------------
// One account
// ---------------------------------------------------------------------------

/// What a live read found.
#[derive(Debug, Default)]
struct Reading {
    windows: Vec<LimitWindow>,
    plan: Option<String>,
    reset_credits: Option<u32>,
}

/// The account as listed, before any read: identity, plan hint, cooldown.
fn account_base(file: &Value, checked_at: DateTime<Utc>) -> AccountLimit {
    let provider = text(file, "provider")
        .or_else(|| text(file, "type"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let label = text(file, "email")
        .or_else(|| text(file, "label"))
        .or_else(|| {
            text(file, "name").map(|name| {
                name.strip_suffix(".json")
                    .map(str::to_owned)
                    .unwrap_or(name)
            })
        });
    let plan = file
        .get("id_token")
        .and_then(|claims| text(claims, "plan_type").or_else(|| text(claims, "chatgpt_plan_type")));
    let identity = account_identity(&provider, file);
    AccountLimit {
        id: text(file, "auth_index")
            .or_else(|| text(file, "id"))
            .unwrap_or_default(),
        harness: provider_harness(&provider),
        provider,
        label,
        plan: plan.map(|plan| plan_label(&plan)),
        state: AccountLimitState::Ok,
        detail: None,
        windows: Vec::new(),
        cooling_until: cooling_until(file, checked_at),
        reset_credits: None,
        checked_at,
        identity,
        ..AccountLimit::default()
    }
}

/// The identity of a listed credential: its email, with the ChatGPT
/// workspace for Codex. `None` without an email.
fn account_identity(provider: &str, file: &Value) -> Option<String> {
    let email = text(file, "email")?;
    if provider == "codex" {
        let workspace = file
            .get("id_token")
            .and_then(|claims| text(claims, "chatgpt_account_id"));
        return identity::codex_identity(&email, workspace.as_deref());
    }
    identity::email_identity(provider, &email)
}

/// The hub key of a profile's endpoint: a hash of its origin and path, or
/// `None` for a loopback or wildcard address, which names a different proxy
/// on every machine.
pub fn hub_identity(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(crate::overrides::root_base(base_url).trim()).ok()?;
    let host = url.host()?;
    let local = match &host {
        url::Host::Domain(domain) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain == "localhost" || domain.ends_with(".localhost")
        }
        url::Host::Ipv4(address) => address.is_loopback() || address.is_unspecified(),
        url::Host::Ipv6(address) => {
            address.is_loopback()
                || address.is_unspecified()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback() || mapped.is_unspecified())
        }
    };
    if local {
        return None;
    }
    let host = host.to_string().to_ascii_lowercase();
    let port = url
        .port_or_known_default()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let canonical = format!(
        "{}://{host}{port}{}",
        url.scheme(),
        url.path().trim_end_matches('/')
    );
    Some(identity::sha256_hex(
        format!("cliproxyapi-hub\0{canonical}").as_bytes(),
    ))
}

async fn read_account(
    management: &Management<'_>,
    file: &Value,
    base: AccountLimit,
    deadline: tokio::time::Instant,
    budgets: Budgets,
) -> AccountLimit {
    let mut account = base;
    if file.get("disabled").and_then(Value::as_bool) == Some(true) {
        account.state = AccountLimitState::Disabled;
        return account;
    }
    let auth_index = account.id.clone();
    // Who the account is, as a step of its own: whichever quota path answers
    // (a direct read, a plugin, the passive signals or none), the account is
    // named the same way.
    let identity = async {
        if account.provider != "antigravity" {
            return None;
        }
        let until = optional_deadline(budgets.identity, deadline);
        tokio::time::timeout_at(until, google_account(management, &auth_index))
            .await
            .ok()
            .flatten()
    };
    let quota = read_quota(management, file, &account, deadline, budgets);
    let ((reading, failure), google) = futures::join!(quota, identity);
    if let Some(google) = google {
        name_antigravity(&mut account, file, google);
    }
    settle(account, file, reading, failure)
}

/// The live read of an account's quota: the provider's own endpoint, else
/// the credential's quota plugin. Answers the reading, or why there is none.
async fn read_quota(
    management: &Management<'_>,
    file: &Value,
    account: &AccountLimit,
    deadline: tokio::time::Instant,
    budgets: Budgets,
) -> (Option<Reading>, Option<Failure>) {
    let auth_index = account.id.as_str();
    let live = match account.provider.as_str() {
        "codex" => Some(read_codex(management, auth_index, file, deadline, budgets).await),
        "claude" => Some(read_claude(management, auth_index).await),
        "antigravity" => Some(read_antigravity(management, auth_index, file).await),
        _ => None,
    };
    let mut failure = None;
    let mut reading = match live {
        Some(Ok(reading)) => Some(reading),
        Some(Err(error)) => {
            failure = Some(error);
            None
        }
        None => None,
    };
    if reading.is_none() && file.get("supports_quota").and_then(Value::as_bool) == Some(true) {
        let plugin = text(file, "quota_plugin_id");
        match management.quota_fetch(auth_index, plugin.as_deref()).await {
            Ok(value) => {
                reading = Some(plugin_reading(&value));
                failure = None;
            }
            // A provider-specific failure says more than "no plugin".
            Err(error) if failure.is_none() || !error.unsupported => failure = Some(error),
            Err(_) => {}
        }
    }
    (reading, failure)
}

/// The account with what its reading (or failure) says.
fn settle(
    mut account: AccountLimit,
    file: &Value,
    reading: Option<Reading>,
    failure: Option<Failure>,
) -> AccountLimit {
    if let Some(reading) = reading {
        account.windows = reading.windows;
        account.plan = reading.plan.or(account.plan);
        account.reset_credits = reading.reset_credits;
        return account;
    }
    let (observed, plan) = observed_windows(&account.provider, file, account.checked_at);
    if !observed.is_empty() {
        account.windows = observed;
        account.plan = account.plan.or(plan);
        account.detail = failure.map(|failure| {
            format!(
                "{}; showing what the last proxied response reported",
                failure.detail
            )
        });
        return account;
    }
    match failure {
        Some(failure) => {
            account.state = if failure.unsupported {
                AccountLimitState::Unsupported
            } else {
                AccountLimitState::Error
            };
            account.detail = Some(failure.detail);
            account.detail_code = failure.code;
        }
        None => {
            account.state = AccountLimitState::Unsupported;
            account.detail = Some("this provider has no limit read through the proxy".into());
        }
    }
    account
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

async fn read_codex(
    management: &Management<'_>,
    auth_index: &str,
    file: &Value,
    deadline: tokio::time::Instant,
    budgets: Budgets,
) -> Result<Reading, Failure> {
    let mut header = Map::new();
    header.insert("Authorization".into(), "Bearer $TOKEN$".into());
    header.insert("Content-Type".into(), "application/json".into());
    header.insert("OpenAI-Beta".into(), "codex-1".into());
    header.insert("Originator".into(), "Codex Desktop".into());
    if let Some(account) = file
        .get("id_token")
        .and_then(|claims| text(claims, "chatgpt_account_id"))
    {
        header.insert("Chatgpt-Account-Id".into(), account.into());
    }
    // Reset credits are a nicety asked beside the usage: a failure, or an
    // answer past their own budget, leaves them unreported, and waiting for
    // them never takes the usage past the profile's deadline.
    let until = optional_deadline(budgets.credits, deadline);
    let credits = async {
        let call = management.api_call(
            Priority::Enrichment,
            auth_index,
            "GET",
            CODEX_CREDITS_URL,
            header.clone(),
            None,
        );
        match tokio::time::timeout_at(until, call).await {
            Ok(Ok(body)) => serde_json::from_str::<Value>(&body).ok(),
            _ => None,
        }
    };
    let usage = management.api_call(
        Priority::Quota,
        auth_index,
        "GET",
        CODEX_USAGE_URL,
        header.clone(),
        None,
    );
    let (usage, credits) = futures::join!(usage, credits);
    let mut reading = codex_usage(&parse_body(&usage?)?);
    if let Some(credits) = credits {
        reading.reset_credits = Some(codex_reset_credits(&credits, Utc::now()));
    }
    Ok(reading)
}

/// Windows and plan from ChatGPT's `wham/usage` reply.
fn codex_usage(usage: &Value) -> Reading {
    let limits = usage.get("rate_limit");
    let plan = text(usage, "plan_type");
    let monthly = matches!(plan.as_deref(), Some("free" | "go"));
    let mut windows = Vec::new();
    for (position, fallback) in [
        ("primary", if monthly { ONE_MONTH } else { FIVE_HOURS }),
        ("secondary", ONE_WEEK),
    ] {
        let Some(window) = limits.and_then(|limits| limits.get(format!("{position}_window")))
        else {
            continue;
        };
        let Some(used) = number(window, "used_percent") else {
            continue;
        };
        let minutes = number(window, "limit_window_seconds")
            .map(|seconds| (seconds / 60.0).round() as u32)
            .filter(|minutes| *minutes > 0)
            .unwrap_or(fallback);
        windows.push(duration_window(
            position,
            minutes,
            Some(used),
            window.get("reset_at").and_then(epoch_or_rfc3339),
        ));
    }
    Reading {
        windows,
        plan: plan.map(|plan| plan_label(&plan)),
        reset_credits: None,
    }
}

/// Unexpired Codex rate-limit reset credits available to redeem.
fn codex_reset_credits(credits: &Value, now: DateTime<Utc>) -> u32 {
    credits
        .get("credits")
        .and_then(Value::as_array)
        .map(|credits| {
            credits
                .iter()
                .filter(|credit| {
                    text(credit, "status").as_deref() == Some("available")
                        && text(credit, "reset_type").as_deref() == Some("codex_rate_limits")
                        && credit
                            .get("expires_at")
                            .and_then(epoch_or_rfc3339)
                            .is_none_or(|expires| expires > now)
                })
                .count() as u32
        })
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

async fn read_claude(management: &Management<'_>, auth_index: &str) -> Result<Reading, Failure> {
    let mut header = Map::new();
    header.insert("Authorization".into(), "Bearer $TOKEN$".into());
    header.insert("anthropic-beta".into(), "oauth-2025-04-20".into());
    header.insert("User-Agent".into(), CLAUDE_USER_AGENT.into());
    let body = management
        .api_call(
            Priority::Quota,
            auth_index,
            "GET",
            CLAUDE_USAGE_URL,
            header,
            None,
        )
        .await?;
    Ok(Reading {
        windows: claude_usage(&parse_body(&body)?),
        ..Reading::default()
    })
}

/// Windows from Anthropic's `oauth/usage` reply. Utilization is 0-100.
fn claude_usage(usage: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    for (id, kind, minutes) in [
        ("five_hour", LimitWindowKind::Session, FIVE_HOURS),
        ("seven_day", LimitWindowKind::Weekly, ONE_WEEK),
    ] {
        if let Some(window) = usage.get(id)
            && let Some(used) = number(window, "utilization")
        {
            windows.push(LimitWindow {
                id: id.into(),
                kind,
                used_percent: Some(clamp_percent(used)),
                window_minutes: Some(minutes),
                resets_at: window.get("resets_at").and_then(epoch_or_rfc3339),
                ..LimitWindow::default()
            });
        }
    }
    // Model-scoped weekly allowances, newest shape first.
    for limit in usage
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if text(limit, "kind").as_deref() != Some("weekly_scoped") {
            continue;
        }
        let Some(name) = limit
            .get("scope")
            .and_then(|scope| scope.get("model"))
            .and_then(|model| text(model, "display_name"))
        else {
            continue;
        };
        let Some(used) = number(limit, "percent") else {
            continue;
        };
        push_unique(
            &mut windows,
            scoped_weekly(
                &name,
                used,
                limit.get("resets_at").and_then(epoch_or_rfc3339),
            ),
        );
    }
    // Older replies name per-model weeks as top-level `seven_day_<model>`.
    if let Some(object) = usage.as_object() {
        for (key, window) in object {
            let Some(model) = key.strip_prefix("seven_day_") else {
                continue;
            };
            if model == "oauth_apps" {
                continue;
            }
            let Some(used) = number(window, "utilization") else {
                continue;
            };
            push_unique(
                &mut windows,
                scoped_weekly(
                    &title_case(model),
                    used,
                    window.get("resets_at").and_then(epoch_or_rfc3339),
                ),
            );
        }
    }
    if let Some(extra) = usage.get("extra_usage")
        && let Some(window) = claude_extra_usage(extra)
    {
        windows.push(window);
    }
    windows
}

/// A Claude model-scoped weekly window (`seven_day:<model>`).
fn scoped_weekly(name: &str, used: f64, resets_at: Option<DateTime<Utc>>) -> LimitWindow {
    LimitWindow {
        id: format!("seven_day:{}", slug(name)),
        kind: LimitWindowKind::Weekly,
        label: Some(name.to_owned()),
        used_percent: Some(clamp_percent(used)),
        window_minutes: Some(ONE_WEEK),
        resets_at,
        ..LimitWindow::default()
    }
}

/// Claude's monthly extra-usage spend, when it is switched on.
///
/// Only the percentage is reported: the amounts' unit is not documented.
fn claude_extra_usage(extra: &Value) -> Option<LimitWindow> {
    if extra.get("is_enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let computed = match (
        number(extra, "used_credits"),
        number(extra, "monthly_limit"),
    ) {
        (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
        _ => None,
    };
    let used = computed.or_else(|| number(extra, "utilization"))?;
    Some(LimitWindow {
        id: "extra_usage".into(),
        kind: LimitWindowKind::Monthly,
        used_percent: Some(clamp_percent(used)),
        ..LimitWindow::default()
    })
}

fn push_unique(windows: &mut Vec<LimitWindow>, window: LimitWindow) {
    if !windows.iter().any(|existing| existing.id == window.id) {
        windows.push(window);
    }
}

// ---------------------------------------------------------------------------
// Antigravity and quota plugins
// ---------------------------------------------------------------------------

async fn read_antigravity(
    management: &Management<'_>,
    auth_index: &str,
    file: &Value,
) -> Result<Reading, Failure> {
    let mut header = Map::new();
    header.insert("Authorization".into(), "Bearer $TOKEN$".into());
    header.insert("Content-Type".into(), "application/json".into());
    header.insert("User-Agent".into(), cloud_code::user_agent().into());
    let body = match text(file, "project_id") {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    // Both Cloud Code hosts report quota groups the other may not; the daily
    // host (where the CLIProxyAPI credentials are metered) wins a bucket both
    // report. Both are asked at once, each ending by the profile's deadline,
    // so one host's quota is kept however long the other takes. Older
    // accounts only answer per-model quotas.
    let hosts = [cloud_code::DAILY_ENDPOINT, cloud_code::PROD_ENDPOINT];
    let mut windows: Vec<LimitWindow> = Vec::new();
    let mut failure = None;
    for (operation, summary) in [
        ("retrieveUserQuotaSummary", true),
        ("fetchAvailableModels", false),
    ] {
        let calls = hosts.map(|host| {
            let header = header.clone();
            let body = body.clone();
            async move {
                let requested_at = Utc::now();
                let reply = management
                    .api_call(
                        Priority::Quota,
                        auth_index,
                        "POST",
                        &format!("{host}/v1internal:{operation}"),
                        header,
                        Some(body),
                    )
                    .await
                    .and_then(|reply| parse_body(&reply));
                (reply, requested_at)
            }
        });
        for (reply, requested_at) in futures::future::join_all(calls).await {
            match reply {
                Ok(reply) => {
                    let found = if summary {
                        cloud_code::summary_windows(&reply, requested_at)
                    } else {
                        cloud_code::model_windows(&reply)
                    };
                    for window in found {
                        if !windows.iter().any(|seen| seen.id == window.id) {
                            windows.push(window);
                        }
                    }
                }
                // No api-call route at all: nothing else will work either.
                Err(error) if error.unsupported => return Err(error),
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        if !windows.is_empty() {
            break;
        }
    }
    if windows.is_empty() {
        return Err(failure.unwrap_or_else(|| Failure::new("Antigravity reported no quota")));
    }
    Ok(Reading {
        windows,
        ..Reading::default()
    })
}

/// What Google's `userinfo` says about the credential's account.
#[derive(Debug, Default)]
struct GoogleAccount {
    id: Option<String>,
    email: Option<String>,
}

/// Asks `userinfo` through the credential; `None` when it cannot be read.
async fn google_account(management: &Management<'_>, auth_index: &str) -> Option<GoogleAccount> {
    let mut header = Map::new();
    header.insert("Authorization".into(), "Bearer $TOKEN$".into());
    let reply = management
        .api_call(
            Priority::Enrichment,
            auth_index,
            "GET",
            cloud_code::USERINFO_URL,
            header,
            None,
        )
        .await
        .ok()?;
    let info = serde_json::from_str::<Value>(&reply).ok()?;
    Some(GoogleAccount {
        id: text(&info, "id"),
        email: text(&info, "email"),
    })
}

/// Names an Antigravity credential by its Google account, the fingerprint a
/// local Antigravity read takes too, with its email as an alias; by its
/// email when Google gave no account id.
fn name_antigravity(account: &mut AccountLimit, file: &Value, google: GoogleAccount) {
    let email = text(file, "email").or(google.email);
    let email_key = email
        .as_deref()
        .and_then(|email| identity::email_identity("antigravity", email));
    match google.id {
        Some(id) => {
            account.identity = Some(identity::google_account_identity(&id));
            account.aliases = email_key.into_iter().collect();
        }
        None => {
            if account.identity.is_none() {
                account.identity = email_key;
            }
        }
    }
}

/// Windows from a quota plugin's `QuotaFetchResponse`.
///
/// The buckets are the allowance; the summary metrics usually repeat them,
/// so they are only used when there are no buckets.
fn plugin_reading(value: &Value) -> Reading {
    let mut windows = bucket_windows(value);
    if windows.is_empty() {
        windows = metric_windows(value);
    }
    let plan = value.get("subscription").and_then(|subscription| {
        text(subscription, "plan")
            .or_else(|| text(subscription, "tierName"))
            .or_else(|| text(subscription, "tier_name"))
    });
    Reading {
        windows,
        plan,
        reset_credits: None,
    }
}

/// Windows from `groups[].buckets[]` (or top-level `buckets`), the shape both
/// quota plugins and Cloud Code's quota summary use.
fn bucket_windows(value: &Value) -> Vec<LimitWindow> {
    let groups: Vec<(Option<String>, &Vec<Value>)> = value
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| {
            let buckets = group.get("buckets").and_then(Value::as_array)?;
            Some((
                text(group, "displayName").or_else(|| text(group, "display_name")),
                buckets,
            ))
        })
        .filter(|(_, buckets)| !buckets.is_empty())
        .collect();
    let groups = if groups.is_empty() {
        value
            .get("buckets")
            .and_then(Value::as_array)
            .map(|buckets| vec![(None, buckets)])
            .unwrap_or_default()
    } else {
        groups
    };
    let mut windows = Vec::new();
    for (group, buckets) in groups {
        for bucket in buckets {
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(remaining) = number(bucket, "remainingFraction")
                .or_else(|| number(bucket, "remaining_fraction"))
            else {
                continue;
            };
            let span = text(bucket, "window").unwrap_or_default();
            let (kind, minutes) = span_kind(&span);
            let name = group
                .clone()
                .or_else(|| text(bucket, "displayName"))
                .or_else(|| text(bucket, "display_name"));
            let key = text(bucket, "bucketId").unwrap_or_else(|| span.clone());
            let id = match &name {
                Some(name) => format!("{}:{}", slug(name), slug(&key)),
                None => slug(&key),
            };
            push_unique(
                &mut windows,
                LimitWindow {
                    id,
                    kind,
                    label: name,
                    used_percent: Some(clamp_percent((1.0 - remaining.clamp(0.0, 1.0)) * 100.0)),
                    window_minutes: minutes,
                    resets_at: text(bucket, "resetTime")
                        .or_else(|| text(bucket, "reset_time"))
                        .and_then(|time| epoch_or_rfc3339(&Value::String(time))),
                    ..LimitWindow::default()
                },
            );
        }
    }
    windows
}

/// Windows from plugin summary metrics: a `<name>_used`/`<name>_limit` pair
/// becomes one credit window, a `%` metric a percentage.
fn metric_windows(value: &Value) -> Vec<LimitWindow> {
    let metrics: Vec<&Value> = value
        .get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|metric| number(metric, "value").is_some() && text(metric, "key").is_some())
        .collect();
    let find = |key: &str| {
        metrics
            .iter()
            .find(|metric| text(metric, "key").as_deref() == Some(key))
            .copied()
    };
    let mut windows = Vec::new();
    for metric in &metrics {
        let key = text(metric, "key").unwrap_or_default();
        let value = number(metric, "value").unwrap_or_default();
        let unit = text(metric, "currency").or_else(|| text(metric, "unit"));
        if let Some(prefix) = key.strip_suffix("_used")
            && let Some(limit) = find(&format!("{prefix}_limit"))
        {
            let limit = number(limit, "value").unwrap_or_default();
            windows.push(LimitWindow {
                id: format!("credits:{}", slug(prefix)),
                kind: LimitWindowKind::Credits,
                label: text(metric, "label"),
                used_percent: (limit > 0.0).then(|| clamp_percent(value / limit * 100.0)),
                used: Some(value),
                limit: Some(limit),
                unit,
                ..LimitWindow::default()
            });
        } else if unit.as_deref() == Some("%") {
            let used = if key.contains("remaining") || key.contains("left") {
                100.0 - value
            } else if key.contains("used") {
                value
            } else {
                continue;
            };
            windows.push(LimitWindow {
                id: format!("credits:{}", slug(&key)),
                kind: LimitWindowKind::Credits,
                label: text(metric, "label"),
                used_percent: Some(clamp_percent(used)),
                ..LimitWindow::default()
            });
        }
    }
    windows
}

/// The kind and length of a bucket's `window` name.
fn span_kind(span: &str) -> (LimitWindowKind, Option<u32>) {
    match span.to_ascii_lowercase().as_str() {
        "5h" | "session" => (LimitWindowKind::Session, Some(FIVE_HOURS)),
        "hourly" | "1h" => (LimitWindowKind::Session, Some(60)),
        "daily" | "1d" | "24h" => (LimitWindowKind::Daily, Some(ONE_DAY)),
        "weekly" | "7d" => (LimitWindowKind::Weekly, Some(ONE_WEEK)),
        "monthly" | "30d" => (LimitWindowKind::Monthly, Some(ONE_MONTH)),
        _ => (LimitWindowKind::Other, None),
    }
}

// ---------------------------------------------------------------------------
// Passive signals
// ---------------------------------------------------------------------------

/// Windows (and a plan) from the headers of the last upstream response,
/// which the proxy keeps per credential as `quota.signals`.
fn observed_windows(
    provider: &str,
    file: &Value,
    now: DateTime<Utc>,
) -> (Vec<LimitWindow>, Option<String>) {
    let Some(quota) = file.get("quota") else {
        return (Vec::new(), None);
    };
    let Some(signals) = quota.get("signals").and_then(Value::as_object) else {
        return (Vec::new(), None);
    };
    let observed_at = quota.get("observed_at").and_then(epoch_or_rfc3339);
    let signal = |name: &str| {
        signals
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let float =
        |name: &str| signal(name).and_then(|value| value.trim_end_matches('%').parse::<f64>().ok());
    let mut windows = Vec::new();
    let mut plan = None;
    match provider {
        "codex" => {
            plan = signal("x-codex-plan-type").map(plan_label);
            for (position, fallback) in [("primary", FIVE_HOURS), ("secondary", ONE_WEEK)] {
                let Some(used) = float(&format!("x-codex-{position}-used-percent")) else {
                    continue;
                };
                let minutes = float(&format!("x-codex-{position}-window-minutes"))
                    .map(|minutes| minutes.round() as u32)
                    .filter(|minutes| *minutes > 0)
                    .unwrap_or(fallback);
                let resets_at = signal(&format!("x-codex-{position}-reset-at"))
                    .and_then(|value| epoch_or_rfc3339(&Value::String(value.to_owned())))
                    .or_else(|| {
                        let after = float(&format!("x-codex-{position}-reset-after-seconds"))?;
                        let from = observed_at.unwrap_or(now);
                        Some(from + chrono::Duration::seconds(after as i64))
                    });
                windows.push(duration_window(position, minutes, Some(used), resets_at));
            }
        }
        "claude" => {
            for (id, span, kind, minutes) in [
                ("five_hour", "5h", LimitWindowKind::Session, FIVE_HOURS),
                ("seven_day", "7d", LimitWindowKind::Weekly, ONE_WEEK),
            ] {
                // Anthropic's unified headers carry a 0-1 fraction.
                let Some(fraction) =
                    float(&format!("anthropic-ratelimit-unified-{span}-utilization"))
                else {
                    continue;
                };
                windows.push(LimitWindow {
                    id: id.into(),
                    kind,
                    used_percent: Some(clamp_percent(fraction * 100.0)),
                    window_minutes: Some(minutes),
                    resets_at: signal(&format!("anthropic-ratelimit-unified-{span}-reset"))
                        .and_then(|value| epoch_or_rfc3339(&Value::String(value.to_owned()))),
                    ..LimitWindow::default()
                });
            }
        }
        _ => {}
    }
    for window in &mut windows {
        window.observed = true;
        window.observed_at = observed_at;
    }
    (windows, plan)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A window named by its length when it is a familiar one (`five_hour`,
/// `seven_day`), else by its position.
fn duration_window(
    position: &str,
    minutes: u32,
    used: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
) -> LimitWindow {
    let id = match minutes {
        FIVE_HOURS => "five_hour",
        ONE_WEEK => "seven_day",
        _ => position,
    };
    LimitWindow {
        id: id.into(),
        kind: kind_for_minutes(minutes),
        used_percent: used.map(clamp_percent),
        window_minutes: Some(minutes),
        resets_at,
        ..LimitWindow::default()
    }
}

fn kind_for_minutes(minutes: u32) -> LimitWindowKind {
    if minutes >= 28 * ONE_DAY {
        LimitWindowKind::Monthly
    } else if minutes >= ONE_WEEK {
        LimitWindowKind::Weekly
    } else if minutes >= ONE_DAY {
        LimitWindowKind::Daily
    } else {
        LimitWindowKind::Session
    }
}

/// The latest cooldown on the credential that has not yet expired.
fn cooling_until(file: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    file.get("cooldowns")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|cooldown| cooldown.get("retry_at").and_then(epoch_or_rfc3339))
        .filter(|retry| *retry > now)
        .max()
}

fn provider_harness(provider: &str) -> Option<HarnessKind> {
    match provider {
        "codex" => Some(HarnessKind::Codex),
        "claude" => Some(HarnessKind::ClaudeCode),
        "antigravity" => Some(HarnessKind::Antigravity),
        _ => None,
    }
}

fn parse_body(body: &str) -> Result<Value, Failure> {
    serde_json::from_str(body).map_err(|_| Failure::new("the provider's reply was not valid JSON"))
}

/// A plan as people read it: `plus` becomes `Plus`.
fn plan_label(plan: &str) -> String {
    title_case(plan.trim())
}

fn title_case(text: &str) -> String {
    text.split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A stable lowercase id fragment.
fn slug(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    for character in text.trim().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    slug.trim_matches('_').to_owned()
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    let field = value.get(key)?;
    field
        .as_f64()
        .or_else(|| field.as_str().and_then(|text| text.trim().parse().ok()))
        .filter(|number: &f64| number.is_finite())
}

/// A timestamp as epoch seconds (or milliseconds), a numeric string, or
/// RFC 3339.
fn epoch_or_rfc3339(value: &Value) -> Option<DateTime<Utc>> {
    let epoch = |seconds: f64| {
        if seconds <= 0.0 {
            None
        } else if seconds > 100_000_000_000.0 {
            Utc.timestamp_millis_opt(seconds as i64).single()
        } else {
            Utc.timestamp_opt(seconds as i64, 0).single()
        }
    };
    match value {
        Value::Number(number) => number.as_f64().and_then(epoch),
        Value::String(text) => {
            let text = text.trim();
            if let Ok(seconds) = text.parse::<f64>() {
                return epoch(seconds);
            }
            DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|time| time.with_timezone(&Utc))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(seconds, 0).single().expect("time")
    }

    #[test]
    fn an_account_out_of_time_falls_back_to_what_the_proxy_observed() {
        let seen = json!({"auth_index": "1", "provider": "codex",
        "quota": {"observed_at": "2026-12-01T10:00:00Z", "signals": {
            "X-Codex-Primary-Used-Percent": "90",
            "X-Codex-Primary-Window-Minutes": "300"
        }}});
        let account = out_of_time(&seen, account_base(&seen, at(1_796_000_000)), READ_BUDGET);
        assert_eq!(account.state, AccountLimitState::Ok);
        assert_eq!(account.windows.len(), 1);
        assert!(account.windows[0].observed);
        assert!(
            account
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("last proxied response"))
        );

        let unseen = json!({"auth_index": "2", "provider": "codex"});
        let account = out_of_time(
            &unseen,
            account_base(&unseen, at(1_796_000_000)),
            READ_BUDGET,
        );
        assert_eq!(account.state, AccountLimitState::Error);
        assert!(account.windows.is_empty());
    }

    /// A management API whose Codex usage answers just inside a short
    /// profile budget, while both optional calls answer far too late.
    async fn slow_optional_calls() -> wiremock::MockServer {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let reply = |status: u16, body: Value, delay: Duration| {
            ResponseTemplate::new(200)
                .set_delay(delay)
                .set_body_json(json!({"status_code": status, "body": body.to_string()}))
        };
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(1000))
                    .set_body_json(json!({"files": [
                        {"auth_index": "1", "provider": "codex"},
                        {"auth_index": "2", "provider": "antigravity",
                         "email": format!("ag@{}", "example.test")}
                    ]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": CODEX_USAGE_URL})))
            .respond_with(reply(
                200,
                json!({"rate_limit": {"primary_window": {"used_percent": 10, "limit_window_seconds": 18_000}}}),
                Duration::from_millis(1700),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": CODEX_CREDITS_URL})))
            .respond_with(reply(200, json!({"credits": []}), Duration::from_secs(6)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": cloud_code::USERINFO_URL})))
            .respond_with(reply(
                200,
                json!({"id": "1234567890"}),
                Duration::from_secs(6),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({
                "url": format!("{}/v1internal:retrieveUserQuotaSummary", cloud_code::DAILY_ENDPOINT),
            })))
            .respond_with(reply(
                200,
                json!({"groups": [{"displayName": "Gemini", "buckets": [
                    {"bucketId": "daily", "window": "daily", "remainingFraction": 0.5}
                ]}]}),
                Duration::ZERO,
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({
                "url": format!("{}/v1internal:retrieveUserQuotaSummary", cloud_code::PROD_ENDPOINT),
            })))
            .respond_with(reply(503, json!({}), Duration::ZERO))
            .mount(&server)
            .await;
        server
    }

    fn fixture_profile(server: &wiremock::MockServer) -> ResolvedProfile {
        ResolvedProfile {
            id: rein_protocol::ProxyProfileId::new("home"),
            name: "home".into(),
            base_url: format!("{}/v1", server.uri()),
            default: true,
            management_key: Some(["mgmt", "fixture"].join("-")),
            has_management_key: true,
            access_keys: Vec::new(),
            harnesses: Vec::new(),
        }
    }

    /// An `api-call` reply carrying `body` from the provider.
    fn provider_reply(body: Value, delay: Duration) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200)
            .set_delay(delay)
            .set_body_json(json!({"status_code": 200, "body": body.to_string()}))
    }

    #[tokio::test]
    async fn the_daily_hosts_quota_is_kept_when_prod_runs_past_the_deadline() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(500))
                    .set_body_json(json!({"files": [
                        {"auth_index": "1", "provider": "antigravity"}
                    ]})),
            )
            .mount(&server)
            .await;
        let summary = |host: &str| {
            body_partial_json(json!({
                "url": format!("{host}/v1internal:retrieveUserQuotaSummary"),
            }))
        };
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(summary(cloud_code::DAILY_ENDPOINT))
            .respond_with(provider_reply(
                json!({"groups": [{"displayName": "Gemini", "buckets": [
                    {"bucketId": "daily", "window": "daily", "remainingFraction": 0.5}
                ]}]}),
                Duration::from_millis(300),
            ))
            .mount(&server)
            .await;
        // Prod holds its answer far past what is left of the profile's time.
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(summary(cloud_code::PROD_ENDPOINT))
            .respond_with(provider_reply(json!({}), Duration::from_secs(10)))
            .mount(&server)
            .await;
        let budgets = Budgets {
            read: Duration::from_secs(2),
            credits: Duration::from_millis(500),
            identity: Duration::from_millis(500),
        };
        let started = std::time::Instant::now();
        let (source, _) = read_with(&Client::new(), &fixture_profile(&server), budgets).await;
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        let account = &source.accounts[0];
        assert_eq!(account.state, AccountLimitState::Ok, "{:?}", account.detail);
        assert!(!account.windows.is_empty(), "the daily quota is kept");
        assert!(account.windows.iter().all(|window| !window.observed));
    }

    #[tokio::test]
    async fn every_request_of_a_profile_shares_four_slots_and_quota_goes_first() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let files: Vec<Value> =
            (0..6)
                .map(|index| json!({"auth_index": index.to_string(), "provider": "codex"}))
                .chain((6..8).map(
                    |index| json!({"auth_index": index.to_string(), "provider": "antigravity"}),
                ))
                .collect();
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": files})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": CODEX_USAGE_URL})))
            .respond_with(provider_reply(
                json!({"rate_limit": {"primary_window": {"used_percent": 10, "limit_window_seconds": 18_000}}}),
                Duration::from_millis(200),
            ))
            .mount(&server)
            .await;
        // Enrichment is slow: it must never hold quota reads back for long.
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": CODEX_CREDITS_URL})))
            .respond_with(provider_reply(
                json!({"credits": []}),
                Duration::from_secs(5),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": cloud_code::USERINFO_URL})))
            .respond_with(provider_reply(json!({"id": "1"}), Duration::from_secs(5)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({
                "url": format!("{}/v1internal:retrieveUserQuotaSummary", cloud_code::DAILY_ENDPOINT),
            })))
            .respond_with(provider_reply(
                json!({"groups": [{"displayName": "Gemini", "buckets": [
                    {"bucketId": "daily", "window": "daily", "remainingFraction": 0.5}
                ]}]}),
                Duration::from_millis(200),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status_code": 503, "body": ""})),
            )
            .mount(&server)
            .await;
        let budgets = Budgets {
            read: Duration::from_secs(4),
            credits: Duration::from_millis(600),
            identity: Duration::from_millis(600),
        };
        let (source, most) = read_with(&Client::new(), &fixture_profile(&server), budgets).await;
        assert!(most <= CONCURRENCY, "{most} requests at once");
        assert_eq!(source.accounts.len(), 8);
        for account in &source.accounts {
            assert_eq!(account.state, AccountLimitState::Ok, "{account:?}");
            assert!(!account.windows.is_empty(), "{account:?}");
        }
    }

    #[tokio::test]
    async fn a_slow_credential_does_not_hold_back_the_credentials_listed_after_it() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let files: Vec<Value> = (0..5)
            .map(|index| json!({"auth_index": index.to_string(), "provider": "codex"}))
            .collect();
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": files})))
            .mount(&server)
            .await;
        let usage = json!({"rate_limit": {"primary_window": {"used_percent": 10, "limit_window_seconds": 18_000}}});
        // The first credential stalls past the profile's deadline.
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(
                json!({"url": CODEX_USAGE_URL, "auth_index": "0"}),
            ))
            .respond_with(provider_reply(usage.clone(), Duration::from_secs(10)))
            .with_priority(1)
            .mount(&server)
            .await;
        // Each of the others needs 1.2 s: in listing order behind the
        // stalled one, the fifth would only start once the first ended.
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .and(body_partial_json(json!({"url": CODEX_USAGE_URL})))
            .respond_with(provider_reply(usage, Duration::from_millis(1200)))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v0/management/api-call"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status_code": 503, "body": ""})),
            )
            .with_priority(3)
            .mount(&server)
            .await;
        let budgets = Budgets {
            read: Duration::from_secs(3),
            credits: Duration::from_millis(300),
            identity: Duration::from_millis(300),
        };
        let (source, most) = read_with(&Client::new(), &fixture_profile(&server), budgets).await;
        assert!(most <= CONCURRENCY, "{most} requests at once");
        let ids: Vec<&str> = source.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["0", "1", "2", "3", "4"], "listing order is kept");
        assert_eq!(source.accounts[0].state, AccountLimitState::Error);
        for account in &source.accounts[1..] {
            assert_eq!(account.state, AccountLimitState::Ok, "{:?}", account.detail);
            assert!(!account.windows.is_empty(), "{account:?}");
        }
    }

    #[tokio::test]
    async fn a_waiting_quota_request_takes_the_next_slot_before_enrichment() {
        let slots = Slots::new(1);
        let held = slots.acquire(Priority::Quota).await;
        let order = std::sync::Mutex::new(Vec::new());
        let enrichment = async {
            let _slot = slots.acquire(Priority::Enrichment).await;
            order.lock().expect("order").push("enrichment");
        };
        let quota = async {
            // Queued after the enrichment request.
            tokio::task::yield_now().await;
            let _slot = slots.acquire(Priority::Quota).await;
            order.lock().expect("order").push("quota");
        };
        let release = async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            drop(held);
        };
        futures::join!(enrichment, quota, release);
        assert_eq!(*order.lock().expect("order"), ["quota", "enrichment"]);
        assert_eq!(slots.max_in_flight(), 1);
    }

    #[tokio::test]
    async fn optional_calls_never_cost_the_reading_they_accompany_at_the_deadline() {
        let server = slow_optional_calls().await;
        let profile = ResolvedProfile {
            id: rein_protocol::ProxyProfileId::new("home"),
            name: "home".into(),
            base_url: format!("{}/v1", server.uri()),
            default: true,
            management_key: Some(["mgmt", "fixture"].join("-")),
            has_management_key: true,
            access_keys: Vec::new(),
            harnesses: Vec::new(),
        };
        // Listing takes 1 s and Codex usage 1.7 s more, inside a 3 s
        // profile; credits and userinfo would each take 6 s.
        let budgets = Budgets {
            read: Duration::from_secs(3),
            credits: Duration::from_secs(1),
            identity: Duration::from_secs(1),
        };
        let started = std::time::Instant::now();
        let (source, _) = read_with(&Client::new(), &profile, budgets).await;
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let codex = &source.accounts[0];
        assert_eq!(codex.state, AccountLimitState::Ok, "{:?}", codex.detail);
        assert_eq!(codex.windows.len(), 1);
        assert!(!codex.windows[0].observed, "the live usage, not a fallback");
        assert_eq!(codex.reset_credits, None);
        let antigravity = &source.accounts[1];
        assert_eq!(
            antigravity.state,
            AccountLimitState::Ok,
            "{:?}",
            antigravity.detail
        );
        assert_eq!(antigravity.windows.len(), 1);
        // Without userinfo in time, the listed email names it.
        assert_eq!(
            antigravity.identity,
            identity::email_identity("antigravity", &format!("ag@{}", "example.test"))
        );
    }

    #[test]
    fn codex_usage_names_windows_by_length() {
        let usage = json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": {"used_percent": 42, "reset_at": 1_796_212_981, "limit_window_seconds": 18_000},
                "secondary_window": {"used_percent": 7.5, "reset_at": 1_796_799_781, "limit_window_seconds": 604_800}
            }
        });
        let reading = codex_usage(&usage);
        assert_eq!(reading.plan.as_deref(), Some("Plus"));
        let ids: Vec<_> = reading.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "seven_day"]);
        assert_eq!(reading.windows[0].kind, LimitWindowKind::Session);
        assert_eq!(reading.windows[0].used_percent, Some(42.0));
        assert_eq!(reading.windows[0].resets_at, Some(at(1_796_212_981)));
        assert_eq!(reading.windows[1].kind, LimitWindowKind::Weekly);
        assert_eq!(reading.windows[1].window_minutes, Some(ONE_WEEK));
    }

    #[test]
    fn a_free_codex_plan_without_lengths_is_monthly() {
        let usage = json!({
            "plan_type": "free",
            "rate_limit": {"primary_window": {"used_percent": 100}}
        });
        let reading = codex_usage(&usage);
        assert_eq!(reading.windows[0].kind, LimitWindowKind::Monthly);
        assert_eq!(reading.windows[0].id, "primary");
    }

    #[test]
    fn codex_reset_credits_count_only_live_rate_limit_credits() {
        let now = at(1_800_000_000);
        let credits = json!({"credits": [
            {"id": "a", "status": "available", "reset_type": "codex_rate_limits", "expires_at": "2027-12-01T00:00:00Z"},
            {"id": "b", "status": "available", "reset_type": "codex_rate_limits", "expires_at": "2020-01-01T00:00:00Z"},
            {"id": "c", "status": "redeemed", "reset_type": "codex_rate_limits", "expires_at": "2027-12-01T00:00:00Z"},
            {"id": "d", "status": "available", "reset_type": "other", "expires_at": "2027-12-01T00:00:00Z"}
        ]});
        assert_eq!(codex_reset_credits(&credits, now), 1);
    }

    #[test]
    fn claude_usage_reads_session_weekly_scoped_and_spend() {
        let usage = json!({
            "five_hour": {"utilization": 12.0, "resets_at": "2026-12-01T18:00:00Z"},
            "seven_day": {"utilization": 55.5, "resets_at": "2026-12-05T00:00:00Z"},
            "seven_day_opus": {"utilization": 80.0, "resets_at": null},
            "limits": [
                {"kind": "weekly_scoped", "percent": 30, "resets_at": "2026-12-05T00:00:00Z",
                 "scope": {"model": {"display_name": "Opus"}}},
                {"kind": "other", "percent": 99}
            ],
            "extra_usage": {"is_enabled": true, "monthly_limit": 2000, "used_credits": 500, "utilization": null}
        });
        let windows = claude_usage(&usage);
        let ids: Vec<_> = windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            ["five_hour", "seven_day", "seven_day:opus", "extra_usage"]
        );
        // The `limits[]` entry wins over the older top-level key.
        assert_eq!(windows[2].used_percent, Some(30.0));
        assert_eq!(windows[2].label.as_deref(), Some("Opus"));
        assert_eq!(windows[3].used_percent, Some(25.0));
        assert_eq!(windows[3].used, None);
    }

    #[test]
    fn a_null_claude_window_is_left_out() {
        let usage =
            json!({"five_hour": {"utilization": null, "resets_at": null}, "seven_day": null});
        assert!(claude_usage(&usage).is_empty());
    }

    #[test]
    fn plugin_buckets_become_windows_and_metrics_fill_in_without_them() {
        let reply = json!({
            "subscription": {"plan": "Synthetic"},
            "groups": [{"displayName": "Weekly credits", "buckets": [
                {"window": "weekly", "remainingFraction": 0.75, "resetTime": "2026-12-08T00:00:00Z"}
            ]}],
            "summary": [{"key": "weekly_remaining", "label": "Weekly credits remaining", "value": 75, "unit": "%"}]
        });
        let reading = plugin_reading(&reply);
        assert_eq!(reading.plan.as_deref(), Some("Synthetic"));
        assert_eq!(reading.windows.len(), 1);
        let window = &reading.windows[0];
        assert_eq!(window.id, "weekly_credits:weekly");
        assert_eq!(window.kind, LimitWindowKind::Weekly);
        assert_eq!(window.used_percent, Some(25.0));

        let metrics = json!({"summary": [
            {"key": "subscription_used", "label": "Subscription usage", "value": 30, "unit": "usage"},
            {"key": "subscription_limit", "label": "Subscription allowance", "value": 120, "unit": "usage"}
        ]});
        let reading = plugin_reading(&metrics);
        assert_eq!(reading.windows.len(), 1);
        let window = &reading.windows[0];
        assert_eq!(window.id, "credits:subscription");
        assert_eq!(window.kind, LimitWindowKind::Credits);
        assert_eq!((window.used, window.limit), (Some(30.0), Some(120.0)));
        assert_eq!(window.used_percent, Some(25.0));
        assert_eq!(window.unit.as_deref(), Some("usage"));
    }

    #[test]
    fn antigravity_summary_buckets_are_read_with_snake_case_too() {
        let reply = json!({"buckets": [
            {"bucketId": "gemini-pro", "window": "5h", "remaining_fraction": 0.4, "reset_time": "2026-12-01T20:00:00Z"},
            {"bucketId": "off", "window": "weekly", "remainingFraction": 1.0, "disabled": true}
        ]});
        let windows = bucket_windows(&reply);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "gemini_pro");
        assert_eq!(windows[0].kind, LimitWindowKind::Session);
        assert!((windows[0].used_percent.unwrap_or_default() - 60.0).abs() < 1e-9);
    }

    #[test]
    fn passive_signals_are_marked_observed() {
        let observed = "2026-12-01T10:00:00Z";
        let codex = json!({"quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Used-Percent": "64",
            "X-Codex-Primary-Window-Minutes": "300",
            "X-Codex-Primary-Reset-After-Seconds": "600",
            "X-Codex-Secondary-Used-Percent": "10",
            "X-Codex-Secondary-Reset-At": "1796799781",
            "X-Codex-Plan-Type": "pro"
        }}});
        let (windows, plan) = observed_windows("codex", &codex, Utc::now());
        assert_eq!(plan.as_deref(), Some("Pro"));
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|window| window.observed));
        let observed_at = DateTime::parse_from_rfc3339(observed)
            .expect("time")
            .with_timezone(&Utc);
        assert_eq!(windows[0].observed_at, Some(observed_at));
        assert_eq!(
            windows[0].resets_at,
            Some(observed_at + chrono::Duration::seconds(600))
        );
        assert_eq!(windows[1].id, "seven_day");
        assert_eq!(windows[1].resets_at, Some(at(1_796_799_781)));

        let claude = json!({"quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-5h-Utilization": "0.25",
            "Anthropic-Ratelimit-Unified-5h-Reset": "1796212981",
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.5"
        }}});
        let (windows, _) = observed_windows("claude", &claude, Utc::now());
        assert_eq!(windows[0].used_percent, Some(25.0));
        assert_eq!(windows[1].used_percent, Some(50.0));
        assert_eq!(windows[0].resets_at, Some(at(1_796_212_981)));

        let (windows, _) = observed_windows("xai", &claude, Utc::now());
        assert!(windows.is_empty());
    }

    #[test]
    fn only_a_remote_endpoint_is_a_shared_hub() {
        for local in [
            "http://127.0.0.1:8317/v1",
            "http://localhost:8317",
            "http://proxy.localhost/v1",
            "http://0.0.0.0:8317",
            "http://[::1]:8317/v1",
            "http://[::ffff:127.0.0.1]:8317",
            "not a url",
        ] {
            assert_eq!(hub_identity(local), None, "{local}");
        }
        let a = hub_identity("https://Proxy.example.test/v1/").expect("hub");
        assert_eq!(
            hub_identity("https://proxy.example.test:443/v1"),
            Some(a.clone())
        );
        assert_ne!(
            hub_identity("https://proxy.example.test:8443/v1"),
            Some(a.clone())
        );
        assert_ne!(
            hub_identity("https://other.example.test/v1"),
            Some(a.clone())
        );
        assert!(!a.contains("example"));
    }

    #[test]
    fn only_a_future_cooldown_counts() {
        let now = at(1_800_000_000);
        let file = json!({"cooldowns": [
            {"scope": "credential", "retry_at": "2020-01-01T00:00:00Z"},
            {"scope": "model", "retry_at": "2027-06-01T00:00:00Z"},
            {"scope": "credential", "retry_at": "2027-05-01T00:00:00Z"}
        ]});
        let expected = DateTime::parse_from_rfc3339("2027-06-01T00:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        assert_eq!(cooling_until(&file, now), Some(expected));
        assert_eq!(cooling_until(&json!({"cooldowns": []}), now), None);
    }

    #[test]
    fn the_account_label_prefers_the_email_and_drops_a_file_extension() {
        let email = format!("{}@{}", "someone", "example.test");
        let file =
            json!({"auth_index": "7", "provider": "Codex", "email": email, "name": "codex-a.json"});
        let account = account_base(&file, Utc::now());
        assert_eq!(account.label.as_deref(), Some(email.as_str()));
        assert_eq!(account.provider, "codex");
        assert_eq!(account.harness, Some(HarnessKind::Codex));

        let file = json!({"auth_index": "8", "provider": "synthetic", "name": "synthetic-a.json"});
        let account = account_base(&file, Utc::now());
        assert_eq!(account.label.as_deref(), Some("synthetic-a"));
        assert_eq!(account.harness, None);
    }
}
