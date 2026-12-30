//! Shared HTTP plumbing: auth headers, conditional GETs and rate limiting.
//!
//! Every forge client owns one [`ForgeHttp`] for one account. That is the
//! natural scope for a token, an ETag cache and a request budget; sharing them
//! across accounts would let one account's remaining quota throttle another.
//!
//! Behaviour:
//! - GitHub (and anything else that sends an `ETag`) gets conditional GETs and
//!   a small in-memory response cache. A `304 Not Modified` returns the cached
//!   body without spending a second API request.
//! - `Retry-After` and `X-RateLimit-*` are read on every response. A request
//!   that would exceed the documented remaining quota is refused with
//!   [`ForgeError::RateLimited`] rather than retried in a tight loop.
//! - A local token bucket caps requests per minute per account so a buggy
//!   caller cannot drain a user's quota.
//! - Pagination follows `Link: <...>; rel="next"` and also understands
//!   page-number cursors for forges that do not send `Link`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeZone, Utc};
use rein_protocol::ForgeKind;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::error::{ForgeError, Result};

mod download;

/// Default local request budget per account, requests per minute.
pub const DEFAULT_REQUESTS_PER_MINUTE: u32 = 120;

/// Default time one request may take, including a rate-limit wait.
///
/// Scaled down under `cfg(test)` so a timing test can make a reset outlast
/// the transfer without sleeping for the production timeout. Integration
/// tests and every release build get the real 30 seconds.
#[cfg(not(test))]
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// [`DEFAULT_REQUEST_TIMEOUT`], scaled down for unit tests.
#[cfg(test)]
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

/// Longest rate-limit wait an ordinary request sleeps through before giving
/// up with the seconds to retry.
#[cfg(not(test))]
const ORDINARY_WAIT_CAP: Duration = Duration::from_secs(60);

/// [`ORDINARY_WAIT_CAP`], scaled down for unit tests so a reset that outlasts
/// one transfer still keeps the test short.
#[cfg(test)]
const ORDINARY_WAIT_CAP: Duration = Duration::from_secs(5);

/// The largest response body any forge request reads.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// How long a cached ETag response is trusted before an unconditional GET.
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum cached responses per account.
const CACHE_ENTRIES: usize = 256;

/// Largest body kept in the ETag cache; a bigger one is read fresh.
const CACHE_BODY_MAX: usize = 1024 * 1024;

/// How long a background read reuses a body the forge confirmed, without
/// asking again. One PR watch poll reads the PR and its reviews from three
/// places within a second or two; nobody is waiting on a background read,
/// and a write through this client ends the reuse at once.
const BACKGROUND_REUSE: Duration = Duration::from_secs(10);

/// Headers every request carries.
pub struct ForgeHttp {
    client: reqwest::Client,
    forge: ForgeKind,
    base_url: String,
    auth: Option<(HeaderName, HeaderValue)>,
    /// The configured credential in every form it can be echoed back in: the
    /// raw token, its percent-encoded spellings, the Base64 basic credential
    /// and the decoded `user:token` pair. An error body that quotes one of
    /// them is redacted before the message leaves this client.
    secrets: Vec<String>,
    accept: String,
    /// Origins (scheme, host, port) this account's credential may be sent
    /// to: the web base and the forge's API base. A request anywhere else
    /// goes out without the credential's header, or not at all.
    origins: Vec<Origin>,
    /// GitHub's API path (`""` on api.github.com, `/api/v3` on GHES) and
    /// GraphQL path, which name the rate-limit window a request spends.
    api_path: String,
    graphql_path: String,
    cache: Mutex<HashMap<String, CachedResponse>>,
    /// When this client last sent a write; a body confirmed before it is not
    /// reused without asking.
    last_write: Mutex<Option<Instant>>,
    limiter: RateLimiter,
}

/// A URL's origin: lowercased scheme and host, and the effective port.
type Origin = (String, String, Option<u16>);

fn origin_of(url: &url::Url) -> Option<Origin> {
    Some((
        url.scheme().to_ascii_lowercase(),
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default(),
    ))
}

/// Shows only a URL's origin, so an error never repeats a path or a query.
fn origin_label(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(url) => {
            let host = url.host_str().unwrap_or("?");
            match url.port() {
                Some(port) => format!("{}://{host}:{port}", url.scheme()),
                None => format!("{}://{host}", url.scheme()),
            }
        }
        Err(_) => "an unparseable URL".into(),
    }
}

/// Most redirects one request follows, all on its own origin.
const MAX_REDIRECTS: usize = 10;

/// The redirect policy every forge client uses.
///
/// reqwest strips only `Authorization`, `Cookie` and their proxy kin on a
/// cross-host redirect, so GitLab's `PRIVATE-TOKEN` would follow a 301 from a
/// moved or misconfigured instance to wherever it points. A redirect is
/// followed only while it stays on the origin it came from; any other one
/// stops, and the 3xx reaches the caller as an error.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let stays = attempt
            .previous()
            .last()
            .and_then(origin_of)
            .is_some_and(|previous| origin_of(attempt.url()) == Some(previous));
        if stays {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

#[derive(Clone)]
struct CachedResponse {
    body: String,
    content_type: Option<String>,
    /// The headers the body came with. A `304` carries no `Link`, so a
    /// cached list page keeps its own: without it, a revalidated page one
    /// would read as the last page.
    headers: HeaderMap,
    etag: String,
    /// When the forge last confirmed this body (a `200` or a `304`).
    stored_at: Instant,
}

/// One raw response.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    /// HTTP status after resolving a conditional hit.
    pub status: StatusCode,
    /// Response headers.
    pub headers: HeaderMap,
    /// Response body as text.
    pub body: String,
    /// Content type, when reported.
    pub content_type: Option<String>,
    /// Whether the body came from the ETag cache.
    pub from_cache: bool,
    /// Whether it answers a write, so an answer that says nothing leaves open
    /// whether the write went through.
    pub to_write: bool,
}

/// `error` for a request that was sent: a write without a usable answer may
/// have gone through.
pub(crate) fn after_sending(to_write: bool, error: ForgeError) -> ForgeError {
    match error {
        ForgeError::Network(message)
        | ForgeError::Parse(message)
        | ForgeError::TooLarge(message)
            if to_write =>
        {
            ForgeError::Unanswered(message)
        }
        other => other,
    }
}

tokio::task_local! {
    static REQUEST_CHECK: Box<dyn Fn() -> Result<()> + Send + Sync>;
}

/// Run a client operation with a fresh authorization check before each
/// request, including after pagination, rate limits and mergeability waits.
pub async fn with_request_check<T>(
    check: impl Fn() -> Result<()> + Send + Sync + 'static,
    work: impl std::future::Future<Output = T>,
) -> T {
    REQUEST_CHECK.scope(Box::new(check), work).await
}

impl ForgeHttp {
    /// Creates a client for one account.
    pub fn new(
        forge: ForgeKind,
        base_url: &str,
        auth: Option<(HeaderName, String)>,
        accept: &str,
        requests_per_minute: u32,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("rein-forge/", env!("CARGO_PKG_VERSION")))
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .redirect(redirect_policy())
            .build()
            .map_err(|error| ForgeError::Network(error.to_string()))?;
        let base_url = base_url.trim_end_matches('/');
        let mut origins = Vec::new();
        for url in [
            base_url.to_owned(),
            crate::remote::api_base_url(forge, base_url),
        ] {
            if let Some(origin) = url::Url::parse(&url).ok().as_ref().and_then(origin_of)
                && !origins.contains(&origin)
            {
                origins.push(origin);
            }
        }
        let api_path = url::Url::parse(&crate::remote::api_base_url(forge, base_url))
            .map(|api| api.path().trim_end_matches('/').to_owned())
            .unwrap_or_default();
        // github.com serves GraphQL at api.github.com/graphql, GHES at
        // <base>/api/graphql next to /api/v3.
        let graphql_path = match api_path.strip_suffix("/v3") {
            Some(api) if api_path.ends_with("/api/v3") => format!("{api}/graphql"),
            _ => format!("{api_path}/graphql"),
        };
        let auth = match auth {
            Some((name, value)) => {
                let value = HeaderValue::from_str(&value).map_err(|_| {
                    ForgeError::InvalidRequest("token is not a valid header".into())
                })?;
                Some((name, value))
            }
            None => None,
        };
        let secrets = auth
            .as_ref()
            .and_then(|(_, value)| value.to_str().ok())
            .map(secret_forms)
            .unwrap_or_default();
        Ok(Self {
            client,
            forge,
            base_url: base_url.to_owned(),
            auth,
            secrets,
            accept: accept.to_owned(),
            origins,
            api_path,
            graphql_path,
            cache: Mutex::new(HashMap::new()),
            last_write: Mutex::new(None),
            limiter: RateLimiter::new(forge, requests_per_minute.max(1)),
        })
    }

    /// Forge this client talks to.
    pub fn forge(&self) -> ForgeKind {
        self.forge
    }

    /// Web base URL this client was built for.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Performs a request, applying conditional GET and rate limiting.
    ///
    /// This is the path every ordinary call takes (a viewer, a repository
    /// lookup, a list). A documented rate limit is waited out first, as it
    /// always was, and the transfer's own timeout starts only once the wait is
    /// over: a reset longer than one transfer does not make an ordinary
    /// request fail. Only the pull-request call has a shared deadline to keep
    /// (see [`Self::request_within`]).
    pub async fn request(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        conditional: bool,
    ) -> Result<HttpResponse> {
        self.request_with_content_type(method, url, body, conditional, None)
            .await
    }

    /// Performs a request with an explicit JSON content type.
    ///
    /// Azure Boards only accepts JSON Patch as
    /// `application/json-patch+json`; every other client keeps the default.
    pub async fn request_with_content_type(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        conditional: bool,
        content_type: Option<&str>,
    ) -> Result<HttpResponse> {
        if conditional
            && method == Method::GET
            && current_priority() == Priority::Background
            && let Some(response) = self.recently_confirmed(url)
        {
            return Ok(response);
        }
        self.limiter.acquire(self.resource_for(url)).await?;
        self.send(method, url, body, conditional, content_type, None)
            .await
    }

    /// Performs a request that must finish inside `budget`.
    ///
    /// The budget covers the rate-limit wait as well as the transfer, so a
    /// caller with a shared deadline (opening a pull request) cannot have a
    /// wait sleep past it. A wait the budget cannot cover fails at once with
    /// [`ForgeError::RateLimited`] naming when the forge resets, rather than
    /// sleeping into the transport timeout.
    pub async fn request_within(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        conditional: bool,
        budget: Duration,
    ) -> Result<HttpResponse> {
        let started = Instant::now();
        self.limiter
            .acquire_within(self.resource_for(url), budget)
            .await?;
        let left = budget.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(ForgeError::Network(
                "the forge request had no time left in its budget".into(),
            ));
        }
        let timeout = left.min(DEFAULT_REQUEST_TIMEOUT);
        self.send(method, url, body, conditional, None, Some(timeout))
            .await
    }

    /// Whether this account's credential may go to `url`: its origin is the
    /// forge's web or API origin, and it carries no userinfo of its own.
    pub fn may_send_credentials(&self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        parsed.username().is_empty()
            && parsed.password().is_none()
            && origin_of(&parsed).is_some_and(|origin| self.origins.contains(&origin))
    }

    /// The next page a `Link` header names, refusing one on another origin
    /// than the page it came from.
    ///
    /// A forge behind a proxy with a wrong external URL, or a hostile one,
    /// could point the next page anywhere; following it would send the
    /// account's credential there. Stopping silently would make a truncated
    /// list look complete, so it is an error.
    pub fn next_page(&self, headers: &HeaderMap, current: &str) -> Result<Option<String>> {
        match next_link(headers) {
            Some(next) if !same_origin(&next, current) => Err(ForgeError::Parse(format!(
                "{} pointed the next page at another host ({}); rein stopped reading the list",
                self.forge.display_name(),
                origin_label(&next)
            ))),
            next => Ok(next),
        }
    }

    /// Sends one prepared request, applying conditional GET and caching.
    async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        conditional: bool,
        content_type: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<HttpResponse> {
        let mut request = self.client.request(method.clone(), url).header(
            reqwest::header::ACCEPT,
            if self.accept.is_empty() {
                "*/*"
            } else {
                &self.accept
            },
        );
        if let Some((name, value)) = &self.auth {
            // Defence in depth behind every caller's own same-origin checks:
            // the token only ever goes to the host it was configured for.
            if !self.may_send_credentials(url) {
                return Err(ForgeError::InvalidRequest(format!(
                    "rein refused to send this {} account's token to {}",
                    self.forge.display_name(),
                    origin_label(url)
                )));
            }
            request = request.header(name, value);
        }

        let cache_key = url.to_owned();
        // What this read can vouch for is the forge's state when it was
        // sent, not when the answer arrived: a write that ran meanwhile may
        // or may not be in it.
        let sent_at = Instant::now();
        // The cached body whose ETag goes out: a `304` confirms that body,
        // even if an overlapping read replaced the entry meanwhile.
        let revalidating = if conditional && method == Method::GET {
            self.cached(&cache_key)
        } else {
            None
        };
        if let Some(cached) = &revalidating {
            request = request.header(reqwest::header::IF_NONE_MATCH, cached.etag.as_str());
        }

        // A write ends the background reuse when it starts, and again when
        // it ends (whatever the outcome): a read sent while it ran may hold
        // the old state.
        let to_write = is_write(&method, self.resource_for(url), body);
        let _write = to_write.then(|| WriteMark::start(&self.last_write));

        if let Some(body) = body {
            if let Some(content_type) = content_type {
                request = request
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .body(serde_json::to_vec(body).map_err(|error| {
                        ForgeError::InvalidRequest(format!("could not encode the request: {error}"))
                    })?);
            } else {
                request = request.json(body);
            }
        }

        REQUEST_CHECK.try_with(|check| check()).unwrap_or(Ok(()))?;
        let response = match timeout {
            Some(timeout) => request.timeout(timeout),
            None => request,
        }
        .send()
        .await
        .map_err(|error| {
            // Without a connection, or a request to put on it, nothing left.
            let sent = !error.is_connect() && !error.is_builder();
            let error = ForgeError::Network(self.sanitize(&error.to_string()));
            after_sending(to_write && sent, error)
        })?;

        let status = response.status();
        let headers = response.headers().clone();
        let resource = self.resource_for(url);

        if status == StatusCode::NOT_MODIFIED {
            self.limiter.observe(resource, &headers, true);
        }
        if status == StatusCode::NOT_MODIFIED
            && let Some(cached) = revalidating
        {
            self.confirm(&cache_key, &cached.etag, sent_at);
            // The cached page's own headers (its `Link`, its totals), with
            // anything the `304` sent on top (rate-limit counters).
            let mut merged = cached.headers;
            for (name, value) in &headers {
                merged.insert(name.clone(), value.clone());
            }
            return Ok(HttpResponse {
                status: StatusCode::OK,
                headers: merged,
                body: cached.body,
                content_type: cached.content_type,
                from_cache: true,
                to_write,
            });
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            self.limiter.observe(resource, &headers, true);
            return Err(self.rate_limited(&headers, "the forge returned 429"));
        }

        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        let body = match self.read_body(response, MAX_BODY_BYTES).await {
            Ok(body) => body,
            Err(error) => {
                self.limiter
                    .observe(resource, &headers, status != StatusCode::FORBIDDEN);
                return Err(after_sending(to_write, error));
            }
        };

        if status == StatusCode::FORBIDDEN {
            let error = self.forbidden_rate_limit_in(&headers, &body);
            self.limiter.observe(resource, &headers, error.is_some());
            if let Some(error) = error {
                return Err(error);
            }
        } else {
            self.limiter.observe(resource, &headers, true);
        }

        if method == Method::GET
            && status.is_success()
            && body.len() <= CACHE_BODY_MAX
            && let Some(etag) = headers
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
        {
            self.store(
                cache_key,
                CachedResponse {
                    body: body.clone(),
                    content_type: content_type.clone(),
                    headers: headers.clone(),
                    etag: etag.to_owned(),
                    stored_at: sent_at,
                },
            );
        }

        Ok(HttpResponse {
            status,
            headers,
            body,
            content_type,
            from_cache: false,
            to_write,
        })
    }

    /// GETs JSON and maps non-success statuses to forge errors.
    pub async fn get_json(&self, url: &str) -> Result<Value> {
        let response = self.request(Method::GET, url, None, true).await?;
        self.json(response)
    }

    /// GETs JSON without a conditional request (list endpoints whose ETag is
    /// not worth caching).
    pub async fn get_json_fresh(&self, url: &str) -> Result<Value> {
        let response = self.request(Method::GET, url, None, false).await?;
        self.json(response)
    }

    /// GETs a text body, returning its content type.
    pub async fn get_text(&self, url: &str) -> Result<(String, Option<String>)> {
        let response = self.request(Method::GET, url, None, false).await?;
        if !response.status.is_success() {
            return Err(self.status_error(&response));
        }
        Ok((response.body, response.content_type))
    }

    /// POSTs JSON and maps the response.
    pub async fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
        let response = self.request(Method::POST, url, Some(body), false).await?;
        self.json(response)
    }

    /// POSTs JSON inside `budget`, for a caller with a shared deadline.
    pub async fn post_json_within(
        &self,
        url: &str,
        body: &Value,
        budget: Duration,
    ) -> Result<Value> {
        let response = self
            .request_within(Method::POST, url, Some(body), false, budget)
            .await?;
        self.json(response)
    }

    /// PATCHes JSON and maps the response.
    pub async fn patch_json(&self, url: &str, body: &Value) -> Result<Value> {
        let response = self.request(Method::PATCH, url, Some(body), false).await?;
        self.json(response)
    }

    /// PUTs JSON and maps the response.
    pub async fn put_json(&self, url: &str, body: &Value) -> Result<Value> {
        let response = self.request(Method::PUT, url, Some(body), false).await?;
        self.json(response)
    }

    /// PATCHes a JSON Patch document and maps the response.
    pub async fn patch_json_patch(&self, url: &str, body: &Value) -> Result<Value> {
        let response = self
            .request_with_content_type(
                Method::PATCH,
                url,
                Some(body),
                false,
                Some("application/json-patch+json"),
            )
            .await?;
        self.json(response)
    }

    /// POSTs a JSON Patch document and maps the response. Azure Boards files
    /// a work item this way.
    pub async fn post_json_patch(&self, url: &str, body: &Value) -> Result<Value> {
        let response = self
            .request_with_content_type(
                Method::POST,
                url,
                Some(body),
                false,
                Some("application/json-patch+json"),
            )
            .await?;
        self.json(response)
    }

    /// Maps a raw response to JSON, turning status failures into the right
    /// error class.
    pub fn json(&self, response: HttpResponse) -> Result<Value> {
        if !response.status.is_success() {
            return Err(self.status_error(&response));
        }
        if response.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&response.body).map_err(|error| {
            let error = ForgeError::Parse(format!(
                "{} returned a non-JSON body: {error}",
                self.forge.display_name()
            ));
            after_sending(response.to_write, error)
        })
    }

    /// Classifies a failed response.
    pub fn status_error(&self, response: &HttpResponse) -> ForgeError {
        let message = self.response_message(&response.body);
        match response.status {
            StatusCode::UNAUTHORIZED => ForgeError::Unauthorized {
                forge: self.forge,
                message,
            },
            StatusCode::FORBIDDEN => ForgeError::Forbidden {
                forge: self.forge,
                message,
            },
            StatusCode::NOT_FOUND => ForgeError::NotFound(message),
            StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
                ForgeError::Conflict(message)
            }
            StatusCode::BAD_REQUEST => ForgeError::InvalidRequest(message),
            // Only a redirect to another origin reaches here: one on the same
            // origin is followed (see [`redirect_policy`]).
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => ForgeError::Http {
                status: response.status.as_u16(),
                message: format!(
                    "{} redirected to another host ({}); rein does not send the account's \
                     token there. If the forge moved, update the account's URL",
                    self.forge.display_name(),
                    response
                        .headers
                        .get(reqwest::header::LOCATION)
                        .and_then(|value| value.to_str().ok())
                        .map(origin_label)
                        .unwrap_or_else(|| "an unnamed location".into())
                ),
            },
            // Often a gateway's word, while the forge itself goes on.
            status if status.is_server_error() => after_sending(
                response.to_write,
                ForgeError::Network(format!(
                    "{} returned HTTP {}: {message}",
                    self.forge.display_name(),
                    status.as_u16()
                )),
            ),
            status => ForgeError::Http {
                status: status.as_u16(),
                message,
            },
        }
    }

    /// Maps a `403` to a rate-limit error when its headers or body say so.
    ///
    /// The window must be spent (`x-ratelimit-remaining: 0`), or the body
    /// must name a limit (GitHub's secondary and abuse limits answer `403`
    /// with a `Retry-After`). A `Retry-After` alone is not enough: an
    /// enterprise proxy can send one with an ordinary refusal, which is a
    /// missing permission, not a wait.
    pub fn forbidden_rate_limit_in(&self, headers: &HeaderMap, body: &str) -> Option<ForgeError> {
        let spent = header_u64(headers, "x-ratelimit-remaining") == Some(0);
        let body = body.to_ascii_lowercase();
        let named = ["rate limit", "abuse detection", "secondary rate"]
            .iter()
            .any(|phrase| body.contains(phrase));
        (spent || named).then(|| self.rate_limited(headers, "the forge refused the request"))
    }

    /// Reads a response body, refusing one larger than `max_bytes`.
    ///
    /// Read in chunks so an oversized body is dropped as soon as it passes
    /// the cap, instead of being held whole before anything can look at it.
    async fn read_body(&self, mut response: reqwest::Response, max_bytes: usize) -> Result<String> {
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(self.too_large(max_bytes));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| ForgeError::Network(self.sanitize(&error.to_string())))?
        {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(self.too_large(max_bytes));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
    }

    fn too_large(&self, max_bytes: usize) -> ForgeError {
        ForgeError::TooLarge(format!(
            "the {} response is larger than the {} MiB rein reads",
            self.forge.display_name(),
            max_bytes / (1024 * 1024)
        ))
    }

    fn rate_limited(&self, headers: &HeaderMap, message: &str) -> ForgeError {
        let retry_after_secs = retry_after(headers);
        // With requests left, GitHub's primary reset does not describe
        // the secondary throttle. Keep Retry-After if one was provided.
        let retry_at = if self.forge == ForgeKind::GitHub
            && header_u64(headers, "x-ratelimit-remaining").is_some_and(|n| n > 0)
        {
            None
        } else {
            retry_at(headers)
        };
        ForgeError::RateLimited {
            forge: self.forge,
            retry_after_secs,
            retry_at,
            message: message.to_owned(),
        }
    }

    /// Removes the configured credential, then anything that looks like a
    /// token, from a message before it reaches a client or a log.
    ///
    /// The account's own secret is matched first: an Azure DevOps PAT pasted
    /// in a JSON error body, a Basic header echoed back, or a percent-encoded
    /// copy inside a URL all contain it. Percent escapes match whichever case
    /// the server echoed (`%2f` is `%2F`), because a JSON body, a URL and the
    /// value this client generated need not agree on hex case. The
    /// pattern-based [`redact`] pass stays as a second layer for credentials
    /// that do not belong to this account (a proxy or a shared error page).
    pub(crate) fn sanitize(&self, value: &str) -> String {
        let mut output = value.to_owned();
        for secret in &self.secrets {
            output = redact_secret(&output, secret);
        }
        redact(&output)
    }

    /// The message a failed body carries, already redacted.
    ///
    /// A JSON body is walked as decoded strings and keys, and every one is
    /// sanitized before any nested value is serialized back into the message:
    /// a credential containing a quote would otherwise reach the message as a
    /// JSON-escaped `\"` value that the configured-secret match cannot see, and
    /// a credential used as a key would never be looked at at all. When no
    /// known message key exists, the redacted decoded value is serialized, so
    /// the raw body (with its `\/` and `\u00xx` spellings) is never sanitized
    /// a second time and never echoed. Non-JSON bodies are sanitized as text.
    fn response_message(&self, body: &str) -> String {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return "no message".into();
        }
        if let Ok(mut value) = serde_json::from_str::<Value>(trimmed) {
            redact_json_strings(&mut value, &|text| self.sanitize(text));
            for key in ["message", "error", "detail", "errors"] {
                if let Some(message) = value.get(key) {
                    if let Some(text) = message.as_str() {
                        return text.to_owned();
                    }
                    return message.to_string();
                }
            }
            return value.to_string();
        }
        self.sanitize(trimmed)
    }

    pub(crate) fn write_generation(&self) -> Option<Instant> {
        *self.last_write.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cached(&self, key: &str) -> Option<CachedResponse> {
        let cache = self.cache.lock().ok()?;
        let cached = cache.get(key)?;
        if cached.stored_at.elapsed() > CACHE_TTL {
            return None;
        }
        Some(cached.clone())
    }

    /// Records that the forge confirmed the body with `etag` as of
    /// `sent_at`. Another body stored meanwhile is left alone, and an older
    /// confirmation never moves a newer one back.
    fn confirm(&self, key: &str, etag: &str, sent_at: Instant) {
        if let Ok(mut cache) = self.cache.lock()
            && let Some(cached) = cache.get_mut(key)
            && cached.etag == etag
        {
            cached.stored_at = cached.stored_at.max(sent_at);
        }
    }

    /// A body the forge confirmed within [`BACKGROUND_REUSE`] and after this
    /// client's last write, as a response.
    fn recently_confirmed(&self, key: &str) -> Option<HttpResponse> {
        let cached = self.cached(key)?;
        let last_write = self.last_write.lock().ok().and_then(|value| *value);
        if cached.stored_at.elapsed() > BACKGROUND_REUSE
            || last_write.is_some_and(|written| written >= cached.stored_at)
        {
            return None;
        }
        Some(HttpResponse {
            status: StatusCode::OK,
            headers: cached.headers,
            body: cached.body,
            content_type: cached.content_type,
            from_cache: true,
            to_write: false,
        })
    }

    fn store(&self, key: String, response: CachedResponse) {
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        // A read sent before the one already stored answered for an older
        // state; it does not replace the newer body.
        if cache
            .get(&key)
            .is_some_and(|stored| stored.stored_at > response.stored_at)
        {
            return;
        }
        if cache.len() >= CACHE_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, value)| value.stored_at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, response);
    }
}

/// Marks a write on its client when it starts and again when it ends, on
/// every path out (an error, a dropped future), so a body read while the
/// write ran is never reused as fresh.
struct WriteMark<'a>(&'a Mutex<Option<Instant>>);

impl<'a> WriteMark<'a> {
    fn start(last_write: &'a Mutex<Option<Instant>>) -> Self {
        let mark = Self(last_write);
        mark.touch();
        mark
    }

    fn touch(&self) {
        if let Ok(mut last_write) = self.0.lock() {
            *last_write = Some(Instant::now());
        }
    }
}

impl Drop for WriteMark<'_> {
    fn drop(&mut self) {
        self.touch();
    }
}

/// The next page URL from a `Link` header.
pub fn next_link(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(reqwest::header::LINK)?.to_str().ok()?;
    for part in value.split(',') {
        let part = part.trim();
        if !part.contains("rel=\"next\"") {
            continue;
        }
        let start = part.find('<')? + 1;
        let end = part[start..].find('>')? + start;
        return Some(part[start..end].to_owned());
    }
    None
}

/// Percent-encodes one URL path segment.
///
/// `form_urlencoded` encodes a space as `+`, which is a literal plus in a
/// path; this keeps the RFC 3986 unreserved characters and percent-encodes
/// everything else, including `/`.
pub fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Extracts a `page` query parameter from a URL.
pub fn page_of(url: &str) -> Option<u32> {
    let url = url::Url::parse(url).ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "page")
        .and_then(|(_, value)| value.parse().ok())
}

/// Whether `candidate` is on the same origin (scheme, host and port) as
/// `base`, and carries no credentials of its own.
///
/// Pagination links are followed only when this is true, so a forge (or a
/// compromised proxy) cannot point the next request at another host and
/// receive the account's Authorization header.
pub fn same_origin(candidate: &str, base: &str) -> bool {
    let (Ok(candidate), Ok(base)) = (url::Url::parse(candidate), url::Url::parse(base)) else {
        return false;
    };
    if !candidate.username().is_empty() || candidate.password().is_some() {
        return false;
    }
    candidate.scheme() == base.scheme()
        && candidate.host_str() == base.host_str()
        && candidate.port_or_known_default() == base.port_or_known_default()
}

fn retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn retry_at(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    headers
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<i64>().ok())
        .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single())
}

pub(crate) fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// Sanitizes every string and object key inside a decoded JSON value in place.
///
/// Keys are decoded JSON too: a credential can be an object key, and its raw
/// spelling (`\/`, `\u00xx`) is already gone by the time the value is read.
/// A key that sanitizes to the same text as another key collapses into it,
/// which is harmless for an error message.
fn redact_json_strings(value: &mut Value, sanitize: &dyn Fn(&str) -> String) {
    match value {
        Value::String(text) => *text = sanitize(text),
        Value::Array(items) => {
            for item in items {
                redact_json_strings(item, sanitize);
            }
        }
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                redact_json_strings(&mut item, sanitize);
                map.insert(sanitize(&key), item);
            }
        }
        _ => {}
    }
}

/// Token prefixes that identify a tracker credential. Azure DevOps personal
/// access tokens have no prefix of their own, so they cannot be recognised by
/// shape; the Atlassian, GitHub/GitLab and Linear forms can.
const TOKEN_PREFIXES: [&str; 7] = [
    "ghp_",
    "gho_",
    "glpat-",
    "github_pat_",
    "ATBB",
    "ATATT",
    "lin_api_",
];

/// Every credential prefix this crate recognises by shape.
///
/// Callers that cut text after redaction (a thread title, a truncated message)
/// use this to recognise a prefix fragment a cut left behind.
pub fn token_prefixes() -> &'static [&'static str] {
    &TOKEN_PREFIXES
}

/// Removes anything that looks like a token from a forge message.
///
/// The prefix is found anywhere in the text, not just at the start of a
/// whitespace-delimited word: an error body often quotes it
/// (`{"message":"bad token ghp_..."}`, `token=glpat-...`). The run of token
/// characters after the prefix is replaced too, and the rest of the text
/// (spacing included) is left exactly as it was.
pub fn redact(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((index, prefix)) = find_token_prefix(rest) {
        output.push_str(&rest[..index]);
        output.push_str("[redacted]");
        let after_prefix = &rest[index + prefix.len()..];
        rest = &after_prefix[token_run_len(after_prefix)..];
    }
    output.push_str(rest);
    output
}

/// The earliest known token prefix and its position.
fn find_token_prefix(value: &str) -> Option<(usize, &'static str)> {
    TOKEN_PREFIXES
        .iter()
        .filter_map(|prefix| value.find(prefix).map(|index| (index, *prefix)))
        .min_by_key(|(index, _)| *index)
}

/// Length of the token characters at the start of `value`.
///
/// Quotes, colons, commas, brackets, braces and whitespace all end a token,
/// which is what makes a JSON body redactable.
fn token_run_len(value: &str) -> usize {
    value
        .char_indices()
        .find(|(_, ch)| {
            !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '~' | '+' | '/' | '='))
        })
        .map(|(index, _)| index)
        .unwrap_or(value.len())
}

/// Redacts a configured credential in every spelling an upstream body can
/// echo: raw, percent-encoded (either hex case), Base64 or JSON-escaped.
///
/// The pattern pass stays as a second layer for a token this account does not
/// own.
pub(crate) fn redact_configured(value: &str, secret: &str) -> String {
    let mut output = value.to_owned();
    for form in secret_forms(secret) {
        output = redact_secret(&output, &form);
    }
    redact(&output)
}

/// Replaces every copy of one configured secret, matching percent escapes
/// regardless of hex case.
///
/// Both sides are normalised with every `%xx` escape uppercased, then every
/// matching span in the text is replaced. Normalising once up front means a
/// body that carries the plain value and an uppercase- and a lowercase-escaped
/// copy has all three removed; uppercasing changes no byte lengths or offsets,
/// so a match index in the normalised copy is the index to replace in the
/// original. Scanning the normalised haystack once for every match offset
/// (instead of re-normalising the remaining text per replacement) keeps a body
/// that echoes the secret thousands of times linear rather than quadratic.
fn redact_secret(value: &str, secret: &str) -> String {
    let needle = normalize_escapes(secret);
    if needle.is_empty() {
        return value.to_owned();
    }
    let haystack = normalize_escapes(value);
    let mut output = String::with_capacity(value.len());
    let mut copied = 0;
    for (index, matched) in haystack.match_indices(&needle) {
        output.push_str(&value[copied..index]);
        output.push_str("[redacted]");
        copied = index + matched.len();
    }
    output.push_str(&value[copied..]);
    output
}

/// Uppercases the hex digits of every `%xx` escape in `value`.
fn normalize_escapes(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            output.push('%');
            output.push(bytes[index + 1].to_ascii_uppercase() as char);
            output.push(bytes[index + 2].to_ascii_uppercase() as char);
            index += 3;
        } else {
            let ch = value[index..].chars().next().unwrap_or('\u{fffd}');
            output.push(ch);
            index += ch.len_utf8();
        }
    }
    output
}

/// Every spelling of a configured credential that an error body or a URL can
/// echo back.
///
/// The auth header carries the token in one of three shapes: `Basic <b64>`
/// (Bitbucket API tokens and Azure DevOps PATs), `Bearer <token>` (GitHub,
/// Bitbucket access tokens) and `token <token>` (Gitea/Forgejo), or the bare
/// token in a custom header (GitLab). Each is reduced to the secret it holds,
/// then the percent-encoded forms are added: an error body can quote a token
/// copied out of a URL, where `/`, `+` and `:` arrive escaped.
fn secret_forms(header: &str) -> Vec<String> {
    use base64::Engine as _;

    let header = header.trim();
    let mut secrets = vec![header.to_owned()];
    if let Some(encoded) = header.strip_prefix("Basic ") {
        secrets.push(encoded.to_owned());
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded)
            && let Ok(decoded) = String::from_utf8(decoded)
        {
            if let Some((_, token)) = decoded.split_once(':') {
                secrets.push(token.to_owned());
            }
            secrets.push(decoded);
        }
    } else if let Some(token) = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("token "))
        .or_else(|| header.strip_prefix("Token "))
    {
        secrets.push(token.to_owned());
    }

    for secret in secrets.clone() {
        let form = url::form_urlencoded::byte_serialize(secret.as_bytes()).collect::<String>();
        if form != secret {
            secrets.push(form);
        }
        let path = encode_path_segment(&secret);
        if path != secret {
            secrets.push(path);
        }
    }

    // A nested JSON value is serialized with `\"` for a quote and `\\` for a
    // backslash. A body that quotes an already-serialized detail keeps that
    // spelling, so the escaped form is matched as a second layer.
    for secret in secrets.clone() {
        let escaped = json_escaped(&secret);
        if escaped != secret {
            secrets.push(escaped);
        }
    }

    // A Base64 credential decodes to `user:token`; an empty username leaves
    // the whole token. Short values are not credentials and would mangle
    // ordinary words.
    secrets.retain(|secret| secret.chars().count() >= 4);
    // Longest first so a Base64 credential is replaced whole, not in pieces.
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    secrets.dedup();
    secrets
}

/// The spelling `secret` takes inside a serialized JSON string: quotes and
/// backslashes escaped, control characters written as `\uXXXX` or `\n`.
fn json_escaped(secret: &str) -> String {
    let quoted = Value::String(secret.to_owned()).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

/// Who is waiting on a request.
///
/// A person's click and a background poll share one account's quota. A
/// background read (a PR watch, the checks poller, the settle sweep) stops
/// while a little of each window is left, and never sleeps waiting for a
/// reset, so the person's own requests are never queued behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Priority {
    /// Someone is waiting for the answer. Spends a window down to zero.
    #[default]
    Interactive,
    /// Nobody is waiting. Fails fast instead of spending the reserve.
    Background,
}

tokio::task_local! {
    static PRIORITY: Priority;
}

/// Runs `future` with every forge request inside it marked
/// [`Priority::Background`].
pub async fn background<F: std::future::Future>(future: F) -> F::Output {
    PRIORITY.scope(Priority::Background, future).await
}

/// The priority of the request being made on this task.
pub fn current_priority() -> Priority {
    PRIORITY.try_with(|priority| *priority).unwrap_or_default()
}

/// Share of a window (and of the local token bucket) background reads leave
/// for interactive ones.
const BACKGROUND_RESERVE: f64 = 0.10;

/// The longest reset rein stores. A GitHub primary window lasts an hour; a
/// longer one is a clock that is off, not a forge.
const MAX_RESET_WAIT: Duration = Duration::from_secs(60 * 60);

/// Whether a request can change what a later read returns. A GraphQL query
/// is a `POST` but reads; only a mutation writes.
fn is_write(method: &Method, resource: &str, body: Option<&Value>) -> bool {
    if *method == Method::GET || *method == Method::HEAD {
        return false;
    }
    if resource == "graphql"
        && let Some(query) = body.and_then(|body| body["query"].as_str())
    {
        return query.trim_start().starts_with("mutation");
    }
    true
}

impl ForgeHttp {
    /// The rate-limit window a request spends before it is sent.
    ///
    /// GitHub keeps separate windows per `x-ratelimit-resource`: `core` for
    /// REST, `graphql` for the GraphQL endpoint (in points), and `search` (30
    /// a minute). Mixing them lets a spent search window block every REST
    /// call, or a GraphQL reply with points left reopen an exhausted REST
    /// window. The endpoint is matched relative to the API root, so a
    /// repository named `search` or `graphql` stays in `core`. Other forges
    /// have one window, which is `core`.
    fn resource_for(&self, url: &str) -> &'static str {
        if self.forge != ForgeKind::GitHub {
            return "core";
        }
        let Ok(url) = url::Url::parse(url) else {
            return "core";
        };
        let path = url.path().trim_end_matches('/');
        if path == self.graphql_path {
            return "graphql";
        }
        match path.strip_prefix(self.api_path.as_str()) {
            Some(relative) if relative == "/search" || relative.starts_with("/search/") => "search",
            _ => "core",
        }
    }

    /// [`Self::status_error`], with the reasons a `422` lists.
    ///
    /// GitHub's `message` for a refused review is only "Unprocessable
    /// Entity"; which line or rule was wrong is in `errors`.
    pub(crate) fn validation_error(&self, response: &HttpResponse) -> ForgeError {
        let error = self.status_error(response);
        let ForgeError::Conflict(message) = error else {
            return error;
        };
        let reasons: Vec<String> = serde_json::from_str::<Value>(&response.body)
            .ok()
            .and_then(|body| body["errors"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|error| error.as_str().or_else(|| error["message"].as_str()))
            .map(|reason| self.sanitize(reason))
            .collect();
        ForgeError::Conflict(if reasons.is_empty() {
            message
        } else {
            format!("{message}: {}", reasons.join("; "))
        })
    }

    /// Reads the end of a file the forge redirected to, such as a CI log in
    /// its log storage, and whether earlier text was left out.
    ///
    /// `location` is a signed link on another host. It is fetched without the
    /// account's credential, and never appears in an error: whoever has it
    /// can read the file.
    pub(crate) async fn download_tail(
        &self,
        location: &str,
        max_bytes: usize,
    ) -> Result<(String, bool)> {
        let url = url::Url::parse(location)
            .map_err(|_| ForgeError::Parse("the forge named an invalid download address".into()))?;
        // Plain HTTP only for a forge that is itself configured with it.
        let secure = url.scheme() == "https"
            || (url.scheme() == "http" && self.base_url.starts_with("http://"));
        if !secure || !url.username().is_empty() || url.password().is_some() {
            return Err(ForgeError::InvalidRequest(
                "rein refused the forge's download address: it is not a plain HTTPS link".into(),
            ));
        }
        let network = |error: reqwest::Error| {
            ForgeError::Network(self.sanitize(&error.without_url().to_string()))
        };
        let mut response = self.client.get(url).send().await.map_err(network)?;
        if !response.status().is_success() {
            return Err(ForgeError::Http {
                status: response.status().as_u16(),
                message: "the forge's file storage refused the download".into(),
            });
        }
        let mut read = 0;
        let mut dropped = false;
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            read += chunk.len();
            if read > MAX_DOWNLOAD_BYTES {
                return Err(self.too_large(MAX_DOWNLOAD_BYTES));
            }
            bytes.extend_from_slice(&chunk);
            if bytes.len() > max_bytes.saturating_mul(2) {
                bytes.drain(..bytes.len() - max_bytes);
                dropped = true;
            }
        }
        Ok(text_tail(bytes, max_bytes, dropped))
    }
}

/// The largest file [`ForgeHttp::download_tail`] reads through.
const MAX_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;

/// The last `max_bytes` of `bytes` as text, starting at a whole line, and
/// whether anything before it was left out (`dropped`: some already was).
pub(crate) fn text_tail(mut bytes: Vec<u8>, max_bytes: usize, dropped: bool) -> (String, bool) {
    let cut = bytes.len().saturating_sub(max_bytes);
    let truncated = dropped || cut > 0;
    if truncated {
        let line = bytes[cut..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(cut, |at| cut + at + 1);
        bytes.drain(..line);
    }
    (String::from_utf8_lossy(&bytes).into_owned(), truncated)
}

/// A local token bucket plus each of the forge's documented windows.
struct RateLimiter {
    forge: ForgeKind,
    budget: Mutex<Budget>,
    capacity: f64,
    refill_per_second: f64,
}

struct Budget {
    tokens: f64,
    last_refill: Instant,
    windows: HashMap<String, Window>,
}

/// One documented rate-limit window.
#[derive(Default)]
struct Window {
    /// Requests (or points) left, as last reported.
    remaining: Option<u64>,
    /// The window's size, when reported.
    limit: Option<u64>,
    /// The raw reset the window was reported with; it names the window, so
    /// a late reply from the same window cannot raise `remaining`.
    reset_epoch: Option<u64>,
    /// When the window resets.
    reset_at: Option<Instant>,
    /// The same reset as a wall-clock time, for the error.
    reset_wall: Option<DateTime<Utc>>,
    /// Background reads stay out until the reset once the window dropped
    /// below the reserve, even if a later reply reports more.
    reserve_closed: bool,
    /// A `Retry-After` the forge asked for.
    blocked_until: Option<Instant>,
}

impl Window {
    /// Forgets a window whose reset has passed.
    fn expire(&mut self, now: Instant) {
        if self.reset_at.is_some_and(|reset| reset <= now) {
            *self = Self {
                blocked_until: self.blocked_until,
                ..Self::default()
            };
        }
        if self.blocked_until.is_some_and(|until| until <= now) {
            self.blocked_until = None;
        }
    }

    /// How long until the window opens for an interactive request.
    fn interactive_wait(&self, now: Instant) -> Option<Duration> {
        let mut wait = self
            .blocked_until
            .map(|until| until.saturating_duration_since(now));
        if self.remaining == Some(0)
            && let Some(reset) = self.reset_at
        {
            let until_reset = reset.saturating_duration_since(now);
            wait = Some(wait.map_or(until_reset, |wait| wait.max(until_reset)));
        }
        wait
    }

    /// Whether a background read must stay out of this window.
    fn below_reserve(&self) -> bool {
        if self.reserve_closed {
            return true;
        }
        match (self.remaining, self.limit) {
            (Some(remaining), Some(limit)) => {
                (remaining as f64) < (limit as f64) * BACKGROUND_RESERVE
            }
            (Some(remaining), None) => remaining == 0,
            _ => false,
        }
    }
}

impl RateLimiter {
    fn new(forge: ForgeKind, requests_per_minute: u32) -> Self {
        let capacity = f64::from(requests_per_minute);
        Self {
            forge,
            budget: Mutex::new(Budget {
                tokens: capacity,
                last_refill: Instant::now(),
                windows: HashMap::new(),
            }),
            capacity,
            refill_per_second: capacity / 60.0,
        }
    }

    /// Takes one request's token, waiting out any documented rate limit first.
    ///
    /// The ordinary path: a reset up to a minute away is slept through, and a
    /// further one is refused with [`ForgeError::RateLimited`]. The transfer's
    /// own timeout starts once the wait is over, so a slow reset never eats
    /// the time a request has to run. A [`Priority::Background`] request
    /// never waits for a reset and leaves the reserve alone.
    async fn acquire(&self, resource: &str) -> Result<()> {
        self.acquire_bounded(resource, None).await
    }

    /// Takes one request's token, waiting no longer than `budget` in total.
    ///
    /// A documented reset further away than the budget is not slept through:
    /// the request fails at once with [`ForgeError::RateLimited`] and the
    /// seconds until the reset, so the caller's deadline is kept and the person
    /// is told when to try again.
    async fn acquire_within(&self, resource: &str, budget: Duration) -> Result<()> {
        self.acquire_bounded(resource, Some(budget)).await
    }

    /// [`Self::acquire`] and [`Self::acquire_within`] in one loop; `None`
    /// keeps the ordinary wait-then-send timing.
    async fn acquire_bounded(&self, resource: &str, budget: Option<Duration>) -> Result<()> {
        let started = Instant::now();
        let background = current_priority() == Priority::Background;
        loop {
            let left = budget.map(|budget| budget.saturating_sub(started.elapsed()));
            let (wait, retry_at) = {
                let Ok(mut budget) = self.budget.lock() else {
                    return Err(ForgeError::Network("rate limiter poisoned".into()));
                };
                let now = Instant::now();
                let elapsed = budget.last_refill.elapsed().as_secs_f64();
                budget.last_refill = now;
                budget.tokens =
                    (budget.tokens + elapsed * self.refill_per_second).min(self.capacity);

                let window = budget.windows.entry(resource.to_owned()).or_default();
                window.expire(now);
                let retry_wait = window.interactive_wait(now);
                let retry_at = window.reset_wall;

                if background && (retry_wait.is_some() || window.below_reserve()) {
                    let wait = retry_wait
                        .or_else(|| window.reset_at.map(|at| at.saturating_duration_since(now)));
                    return Err(ForgeError::RateLimited {
                        forge: self.forge,
                        retry_after_secs: wait.map(|wait| wait.as_secs().max(1)),
                        retry_at,
                        message: "background reads paused to keep the rest of the quota for you"
                            .into(),
                    });
                }

                let reserve = if background {
                    self.capacity * BACKGROUND_RESERVE
                } else {
                    0.0
                };
                if let Some(wait) = retry_wait {
                    (Some(wait), retry_at)
                } else if budget.tokens >= 1.0 + reserve {
                    budget.tokens -= 1.0;
                    return Ok(());
                } else {
                    let wait = Duration::from_secs_f64(
                        (1.0 + reserve - budget.tokens) / self.refill_per_second,
                    );
                    if background {
                        return Err(ForgeError::RateLimited {
                            forge: self.forge,
                            retry_after_secs: Some(wait.as_secs().max(1)),
                            retry_at: None,
                            message: "background reads paused to leave requests for you".into(),
                        });
                    }
                    (Some(wait), None)
                }
            };

            match (wait, left) {
                (Some(wait), Some(left)) if wait >= left => {
                    return Err(ForgeError::RateLimited {
                        forge: self.forge,
                        retry_after_secs: Some(wait.as_secs().max(1)),
                        retry_at,
                        message: "the request budget cannot cover the rate-limit wait".into(),
                    });
                }
                // An ordinary request waits out a documented reset for up to
                // `ORDINARY_WAIT_CAP`, then gives up with the seconds to
                // retry, as it always did; a longer wait is a forge that is
                // not coming back soon.
                (Some(wait), None) if wait > ORDINARY_WAIT_CAP => {
                    return Err(ForgeError::RateLimited {
                        forge: self.forge,
                        retry_after_secs: Some(wait.as_secs()),
                        retry_at,
                        message: "the request budget is exhausted".into(),
                    });
                }
                (Some(wait), _) if !wait.is_zero() => tokio::time::sleep(wait).await,
                _ => tokio::task::yield_now().await,
            }
        }
    }

    /// Records what a reply said about its window.
    ///
    /// The window is the one the reply names (`x-ratelimit-resource`), else
    /// the one the request was sent against. `retry_after_counts` is false
    /// for a `403` that is not a rate limit: a proxy's `Retry-After` on an
    /// ordinary refusal pauses nothing.
    fn observe(&self, resource: &str, headers: &HeaderMap, retry_after_counts: bool) {
        let Ok(mut budget) = self.budget.lock() else {
            return;
        };
        let name = headers
            .get("x-ratelimit-resource")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(resource)
            .to_ascii_lowercase();
        let window = budget.windows.entry(name).or_default();
        let now = Instant::now();
        window.expire(now);

        let remaining = header_u64(headers, "x-ratelimit-remaining");
        let reset = header_u64(headers, "x-ratelimit-reset");
        if let Some(limit) = header_u64(headers, "x-ratelimit-limit") {
            window.limit = Some(limit);
        }
        match (remaining, reset) {
            (Some(remaining), Some(epoch)) => {
                if window.reset_epoch == Some(epoch) {
                    // The same window: replies can arrive out of order, so a
                    // late one never raises what is left.
                    window.remaining =
                        Some(window.remaining.map_or(remaining, |old| old.min(remaining)));
                } else {
                    *window = Window {
                        limit: window.limit,
                        blocked_until: window.blocked_until,
                        remaining: Some(remaining),
                        reset_epoch: Some(epoch),
                        ..Window::default()
                    };
                }
                let wall = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|value| value.as_secs())
                    .unwrap_or(0);
                let wait = Duration::from_secs(epoch.saturating_sub(wall)).min(MAX_RESET_WAIT);
                window.reset_at = Some(now + wait);
                window.reset_wall = i64::try_from(epoch)
                    .ok()
                    .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single());
            }
            (Some(remaining), None) => window.remaining = Some(remaining),
            (None, _) => {}
        }
        if window.reset_at.is_some()
            && let (Some(remaining), Some(limit)) = (window.remaining, window.limit)
            && (remaining as f64) < (limit as f64) * BACKGROUND_RESERVE
        {
            window.reserve_closed = true;
        }
        if retry_after_counts && headers.get(RETRY_AFTER).is_some() {
            let seconds = retry_after(headers).unwrap_or(60);
            let until = now + Duration::from_secs(seconds).min(MAX_RESET_WAIT);
            window.blocked_until = Some(
                window
                    .blocked_until
                    .map_or(until, |current| current.max(until)),
            );
            // The window the next request is checked against is the one this
            // request was sent on; a reply naming another (`code_search`, a
            // per-endpoint Bitbucket name) must still hold it back.
            let own = budget
                .windows
                .entry(resource.to_ascii_lowercase())
                .or_default();
            own.blocked_until = Some(
                own.blocked_until
                    .map_or(until, |current| current.max(until)),
            );
        }
    }
}

/// A header name/value pair for the forge clients.
pub fn auth_header(name: &'static str, value: &str) -> Option<(HeaderName, String)> {
    let name = HeaderName::from_static(name);
    Some((name, value.to_owned()))
}

/// An HTTP Basic credential header, base64-encoded as the RFC requires.
///
/// Bitbucket Cloud API tokens use `email:api-token`; Azure DevOps personal
/// access tokens use an empty username (`:pat`).
pub fn basic_auth_header(username: &str, secret: &str) -> Option<(HeaderName, String)> {
    use base64::Engine as _;
    let credentials = format!("{username}:{secret}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(credentials.as_bytes());
    auth_header("authorization", &format!("Basic {encoded}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_link_parsing_handles_multiple_relations() {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::LINK,
            HeaderValue::from_static(
                "<https://api.github.com/repos/a/b/pulls?page=1>; rel=\"prev\", \
                 <https://api.github.com/repos/a/b/pulls?page=3>; rel=\"next\", \
                 <https://api.github.com/repos/a/b/pulls?page=9>; rel=\"last\"",
            ),
        );
        assert_eq!(
            next_link(&headers).as_deref(),
            Some("https://api.github.com/repos/a/b/pulls?page=3")
        );
        assert_eq!(page_of("https://example.test/x?page=3&per_page=2"), Some(3));
    }

    #[test]
    fn no_next_link_is_none() {
        let headers = HeaderMap::new();
        assert!(next_link(&headers).is_none());
    }

    #[test]
    fn path_segments_encode_spaces_and_separators() {
        assert_eq!(encode_path_segment("My Project"), "My%20Project");
        assert_eq!(encode_path_segment("a/b"), "a%2Fb");
        assert_eq!(encode_path_segment("widget-1.2_~"), "widget-1.2_~");
    }

    #[test]
    fn same_origin_ignores_the_path_but_not_the_host() {
        assert!(same_origin(
            "https://api.bitbucket.org/2.0/repositories/a/b/pullrequests?page=2",
            "https://api.bitbucket.org/2.0"
        ));
        assert!(!same_origin(
            "https://evil.example/2.0/repositories?page=2",
            "https://api.bitbucket.org/2.0"
        ));
        assert!(!same_origin(
            "http://api.bitbucket.org/2.0/repositories?page=2",
            "https://api.bitbucket.org/2.0"
        ));
        assert!(!same_origin(
            "https://api.bitbucket.org:8443/2.0/repositories?page=2",
            "https://api.bitbucket.org/2.0"
        ));
        assert!(!same_origin(
            "https://token@api.bitbucket.org/2.0/repositories?page=2",
            "https://api.bitbucket.org/2.0"
        ));
    }

    #[test]
    fn the_token_only_goes_to_the_forges_web_and_api_origins() {
        let github = ForgeHttp::new(
            ForgeKind::GitHub,
            "https://github.com",
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap();
        assert!(github.may_send_credentials("https://api.github.com/repos/a/b"));
        assert!(github.may_send_credentials("https://github.com/a/b.diff"));
        assert!(github.may_send_credentials("HTTPS://API.GITHUB.COM:443/user"));
        assert!(!github.may_send_credentials("https://evil.example/repos/a/b"));
        assert!(!github.may_send_credentials("http://api.github.com/user"));
        assert!(!github.may_send_credentials("https://api.github.com:8443/user"));
        assert!(!github.may_send_credentials("https://user@api.github.com/user"));

        let bitbucket = ForgeHttp::new(
            ForgeKind::Bitbucket,
            "https://bitbucket.org",
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap();
        assert!(bitbucket.may_send_credentials("https://api.bitbucket.org/2.0/user"));
        assert!(!bitbucket.may_send_credentials("https://api.github.com/user"));
    }

    #[tokio::test]
    async fn a_revoked_write_stops_after_the_read_and_before_the_post() {
        let server = wiremock::MockServer::start().await;
        let client = ForgeHttp::new(
            ForgeKind::GitHub,
            &server.uri(),
            None,
            "application/json",
            120,
        )
        .unwrap();
        let url = server.uri();
        let allowed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let access = allowed.clone();
        let result = with_request_check(
            move || {
                access
                    .load(std::sync::atomic::Ordering::Acquire)
                    .then_some(())
                    .ok_or_else(|| ForgeError::Conflict("removed".into()))
            },
            async {
                let _ = client.request(Method::GET, &url, None, false).await;
                allowed.store(false, std::sync::atomic::Ordering::Release);
                client.post_json(&url, &serde_json::json!({})).await
            },
        )
        .await;
        assert!(matches!(result, Err(ForgeError::Conflict(_))));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_request_to_another_host_never_carries_the_token() {
        let client = ForgeHttp::new(
            ForgeKind::GitLab,
            "https://gitlab.example",
            auth_header("private-token", "test-token-value"),
            "application/json",
            120,
        )
        .unwrap();
        // Refused before anything is sent: nothing listens on this port.
        let error = client
            .get_json("http://127.0.0.1:9/api/v4/user")
            .await
            .expect_err("refused");
        assert!(matches!(error, ForgeError::InvalidRequest(_)), "{error:?}");
        assert!(error.to_string().contains("http://127.0.0.1:9"), "{error}");
    }

    #[test]
    fn messages_redact_tokens() {
        assert_eq!(
            redact("bad token ghp_abc123 here"),
            "bad token [redacted] here"
        );
        assert_eq!(redact("glpat-xyz"), "[redacted]");
        assert_eq!(redact("ATBBtoken"), "[redacted]");
        assert_eq!(redact("ATATT3xFfGF0abc"), "[redacted]");
        // Linear personal API keys are recognisable by their prefix too.
        let linear = format!("{}_abc123", "lin_api");
        assert_eq!(redact(&format!("bad key {linear}")), "bad key [redacted]");
    }

    #[test]
    fn a_configured_secret_is_redacted_even_without_a_known_prefix() {
        // The exact-secret pass is what protects a key Linear accepts in any
        // shape, including the percent-encoded spelling an upstream body can
        // quote.
        let secret = ["fixture", "/linear", "+key"].concat();
        let escaped = encode_path_segment(&secret);
        let body = format!("the upstream said {secret} and also {escaped}");
        let message = redact_configured(&body, &secret);
        assert!(!message.contains(&secret), "{message}");
        assert!(!message.contains(&escaped), "{message}");
        assert_eq!(message.matches("[redacted]").count(), 2, "{message}");
    }

    #[test]
    fn redaction_finds_tokens_next_to_punctuation() {
        // A quoted token inside a JSON error body, with the surrounding text
        // and spacing left intact.
        let body = r#"{"error":"bad token","detail":"ATATT3xFfGF0abc","retry":false}"#;
        assert_eq!(
            redact(body),
            r#"{"error":"bad token","detail":"[redacted]","retry":false}"#
        );
        assert_eq!(
            redact("token=glpat-abc123, host:bitbucket.org"),
            "token=[redacted], host:bitbucket.org"
        );
        assert_eq!(
            redact("Authorization: Bearer ATBBxyz\nnext line"),
            "Authorization: Bearer [redacted]\nnext line",
            "a newline stays a newline"
        );
        assert_eq!(
            redact(r#"["ghp_quoted", "plain"]"#),
            r#"["[redacted]", "plain"]"#
        );
    }

    #[test]
    fn basic_auth_encodes_both_parts() {
        use base64::Engine as _;
        let (_, value) = basic_auth_header("alice", "s3cret").unwrap();
        let encoded = value.trim_start_matches("Basic ");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            b"alice:s3cret"
        );
        let (_, azure) = basic_auth_header("", "pat").unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(azure.trim_start_matches("Basic "))
                .unwrap(),
            b":pat"
        );
    }

    fn error_for(client: &ForgeHttp, body: String) -> String {
        let response = HttpResponse {
            status: StatusCode::BAD_REQUEST,
            headers: HeaderMap::new(),
            body,
            content_type: None,
            from_cache: false,
            to_write: false,
        };
        client.status_error(&response).to_string()
    }

    /// A PAT-shaped value assembled from parts, so no credential literal lands
    /// in the source: secret scanners flag realistic fakes as if they were
    /// real.
    fn fake_pat(suffix: &str) -> String {
        let mut value = ["azp", "/7Kq+", "2f9Xr3Lm0"].concat();
        value.push_str(suffix);
        value
    }

    /// A PAT-shaped value whose secret contains a quote. A nested JSON error
    /// body serializes that quote as `\"`.
    fn quoted_pat() -> String {
        ["azp\"7Kq", "+2f9Xr3Lm0"].concat()
    }

    fn client_with_pat(pat: &str) -> ForgeHttp {
        ForgeHttp::new(
            ForgeKind::AzureDevOps,
            "https://dev.azure.test/acme",
            basic_auth_header("", pat),
            "application/json",
            120,
        )
        .unwrap()
    }

    #[test]
    fn configured_azure_pat_is_redacted_quoted_and_as_a_basic_header() {
        use base64::Engine as _;
        let pat = fake_pat("");
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!(":{pat}"));
        let escaped = encode_path_segment(&pat);
        let client = client_with_pat(&pat);
        // A quoted PAT, the Base64 Basic credential echoed in the same JSON
        // message, and the percent-encoded spelling a URL would carry.
        let body = format!(
            r#"{{"message":"bad PAT \"{pat}\" in Authorization: Basic {encoded}; saw {escaped}"}}"#
        );
        let message = error_for(&client, body);
        assert!(!message.contains(&pat), "{message}");
        assert!(!message.contains(&encoded), "{message}");
        assert!(!message.contains(&escaped), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[test]
    fn every_escaped_copy_of_the_secret_is_redacted() {
        // The same credential, spelled plain, with uppercase escapes and with
        // lowercase escapes, in one body. Each copy must go, not just the
        // first spelling the matcher happens to see.
        let pat = fake_pat("");
        let upper = encode_path_segment(&pat);
        let lower = upper.replace("%2F", "%2f").replace("%2B", "%2b");
        assert_ne!(upper, lower, "the two spellings differ in hex case");
        let client = client_with_pat(&pat);
        let body =
            format!(r#"{{"message":"saw {pat} then {upper} then {lower} in the same body"}}"#);
        let message = error_for(&client, body);
        assert!(!message.contains(&pat), "{message}");
        assert!(!message.contains(&upper), "{message}");
        assert!(
            !message.contains(&lower),
            "the lowercase-escaped copy survived: {message}"
        );
        assert!(!message.contains("%2f"), "{message}");
        assert!(!message.contains("%2b"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[test]
    fn configured_secret_matches_lowercase_percent_escapes() {
        use base64::Engine as _;
        // A PAT containing `/`, `+` and `=` so its percent-encoded spelling
        // exercises `%2f`, `%2b` and `%3d`; the Basic header adds another
        // `%3d` for the Base64 padding. Servers do not agree on hex case.
        let pat = fake_pat("=");
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!(":{pat}"));
        let client = client_with_pat(&pat);
        let lowered = |value: &str| {
            value
                .replace("%2F", "%2f")
                .replace("%2B", "%2b")
                .replace("%3D", "%3d")
        };
        let pat_escaped = lowered(&encode_path_segment(&pat));
        let basic_escaped = lowered(&encode_path_segment(&format!("Basic {encoded}")));
        assert!(
            pat_escaped.contains("%2f")
                && pat_escaped.contains("%2b")
                && pat_escaped.contains("%3d"),
            "{pat_escaped}"
        );
        assert!(basic_escaped.contains("%3d"), "{basic_escaped}");

        let body = format!(
            r#"{{"message":"bad PAT \"{pat}\"; Authorization: Basic {encoded}; saw {pat_escaped} and {basic_escaped}"}}"#
        );
        let message = error_for(&client, body);
        assert!(!message.contains(&pat), "{message}");
        assert!(!message.contains(&encoded), "{message}");
        assert!(!message.contains(&pat_escaped), "{message}");
        assert!(!message.contains(&basic_escaped), "{message}");
        assert!(!message.contains("%2f"), "{message}");
        assert!(!message.contains("%2b"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[test]
    fn nested_error_body_redacts_a_quoted_secret_before_serializing() {
        // `error` is an object, so its nested detail is serialized into the
        // message. The configured secret contains a quote, which that
        // serialization escapes; matching the decoded strings first is what
        // keeps it out of the message at all.
        let pat = quoted_pat();
        let marker = ["7Kq", "+2f9X", "r3Lm0"].concat();
        let client = client_with_pat(&pat);
        let body = serde_json::json!({
            "error": {
                "code": "Unauthorized",
                "detail": format!("the token \"{pat}\" was rejected"),
            }
        })
        .to_string();
        let message = error_for(&client, body);
        assert!(message.contains("[redacted]"), "{message}");
        assert!(message.contains("Unauthorized"), "{message}");
        assert!(
            !message.contains(&marker),
            "the nested detail kept the credential: {message}"
        );
        assert!(!message.contains(&pat), "{message}");
    }

    #[test]
    fn the_json_escaped_form_of_the_secret_is_redacted_too() {
        // A non-JSON body that quotes a credential after it was serialized
        // carries the escaped spelling; the escaped form is matched as a
        // second layer.
        let pat = quoted_pat();
        let escaped = json_escaped(&pat);
        assert_ne!(escaped, pat);
        let client = client_with_pat(&pat);
        let message = error_for(&client, format!("the proxy echoed {escaped} verbatim"));
        assert!(!message.contains(&escaped), "{message}");
        assert!(!message.contains("7Kq"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[test]
    fn configured_secret_is_redacted_before_pattern_redaction() {
        // The pattern pass treats the token half as a token and would leave
        // the rest of this credential in the message. The configured-secret
        // pass must run first so the whole value goes.
        let head = ["azp", "_secret"].concat();
        let token = ["ghp", "_tail"].concat();
        let pat = format!("{head},{token}");
        let client = client_with_pat(&pat);
        let message = error_for(
            &client,
            format!(r#"{{"message":"bad PAT \"{pat}\" was rejected"}}"#),
        );
        assert!(!message.contains(&head), "{message}");
        assert!(!message.contains(&token), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[test]
    fn a_credential_used_as_an_object_key_is_redacted_too() {
        // Keys are decoded JSON strings as much as values are. A proxy that
        // names the rejected token in a nested key used to leak it through the
        // serialized `error` object.
        let pat = fake_pat("");
        let client = client_with_pat(&pat);
        let mut nested = serde_json::Map::new();
        nested.insert("code".into(), Value::String("Unauthorized".into()));
        nested.insert(pat.clone(), Value::String("echoed back as a key".into()));
        let body = serde_json::json!({ "error": Value::Object(nested) }).to_string();
        let message = error_for(&client, body);
        assert!(
            !message.contains(&pat),
            "the credential survived as an object key: {message}"
        );
        assert!(message.contains("[redacted]"), "{message}");
        assert!(message.contains("Unauthorized"), "{message}");
    }

    #[test]
    fn a_body_without_a_known_key_is_serialized_from_the_redacted_value() {
        // A body with no `message`/`error`/`detail`/`errors` key is the whole
        // message. Its raw spelling is never echoed: the decoded value is
        // redacted, then serialized. The secret contains `/`, and the body
        // spells it `\/`, which a raw-text match would miss.
        let pat = fake_pat("/");
        let client = client_with_pat(&pat);
        let escaped = pat.replace('/', r"\/");
        let body = format!(r#"{{"cause":"rejected {escaped}","retry":false}}"#);
        let message = error_for(&client, body);
        assert!(
            !message.contains("7Kq"),
            "the slash-escaped credential survived: {message}"
        );
        assert!(
            !message.contains(r"\/"),
            "the raw JSON spelling was echoed back: {message}"
        );
        assert!(message.contains("[redacted]"), "{message}");
        assert!(message.contains("cause"), "{message}");
        assert!(message.contains(r#""retry":false"#), "{message}");
    }

    #[test]
    fn a_body_that_echoes_the_secret_many_times_is_redacted_in_one_pass() {
        // A proxy that repeats the rejected credential in every line. The
        // earlier implementation re-normalised the whole remaining body for
        // each copy, so this body was quadratic; normalising once and reading
        // every match offset is linear.
        let pat = fake_pat("");
        let client = client_with_pat(&pat);
        let body = serde_json::json!({
            "message": format!("{pat}\n").repeat(20_000),
        })
        .to_string();
        let started = Instant::now();
        let message = error_for(&client, body);
        let elapsed = started.elapsed();
        assert!(!message.contains(&pat), "echoed copies survived");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(
            elapsed < Duration::from_secs(5),
            "redacting 20k echoes took {elapsed:?}"
        );
    }

    #[test]
    fn pattern_redaction_stays_as_a_second_layer() {
        let configured = ["azp", "_configured"].concat();
        let client = client_with_pat(&configured);
        let outsider = ["ghp", "_outsider"].concat();
        let message = error_for(
            &client,
            format!(r#"{{"message":"proxy said token {outsider} leaked"}}"#),
        );
        assert!(
            message.contains("[redacted]"),
            "a credential that is not this account's is still hidden: {message}"
        );
        assert!(!message.contains(&outsider), "{message}");
    }

    /// A rate-limit reset further away than the caller's budget is refused at
    /// once, naming the wait, instead of sleeping past the deadline or into the
    /// transport timeout.
    #[tokio::test]
    async fn a_rate_limit_wait_longer_than_the_budget_fails_at_once() {
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(429).append_header("retry-after", "10"))
            .mount(&server)
            .await;
        let client = ForgeHttp::new(
            ForgeKind::GitHub,
            &server.uri(),
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap();
        let url = format!("{}/repos/acme/widget/pulls", server.uri());

        // The first answer is the 429 itself and records the reset in the
        // limiter, so the next call knows the wait before it starts.
        let error = client.post_json(&url, &Value::Null).await.expect_err("429");
        assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");

        let started = Instant::now();
        let error = client
            .post_json_within(&url, &Value::Null, Duration::from_secs(1))
            .await
            .expect_err("the wait does not fit the budget");
        assert!(
            matches!(
                error,
                ForgeError::RateLimited {
                    retry_after_secs: Some(seconds),
                    ..
                } if seconds >= 9
            ),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("rate limited"), "{message}");
        assert!(message.contains("try again in"), "{message}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the request slept instead of failing fast: {:?}",
            started.elapsed()
        );
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1, "the second call never reached the forge");
    }

    /// Ordinary requests keep the old wait-then-send timing: a documented
    /// reset is slept through even when it is longer than one transfer's
    /// timeout. Only the pull-request call's shared budget refuses it.
    #[tokio::test]
    async fn an_ordinary_request_waits_out_a_rate_limit_beyond_its_timeout() {
        let limiter = RateLimiter::new(ForgeKind::GitHub, 120);
        {
            let mut budget = limiter.budget.lock().expect("limiter");
            let window = budget.windows.entry("core".into()).or_default();
            window.remaining = Some(0);
            window.reset_at = Some(Instant::now() + Duration::from_millis(250));
        }
        let error = limiter
            .acquire_within("core", Duration::from_millis(50))
            .await
            .expect_err("the budget cannot cover the wait");
        assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");

        let started = Instant::now();
        limiter
            .acquire("core")
            .await
            .expect("an ordinary request waits instead of failing fast");
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "the ordinary path did not wait: {:?}",
            started.elapsed()
        );
    }

    /// A viewer request that follows a `429` waits out `Retry-After` and then
    /// succeeds, without the wait eating the transfer's own timeout.
    #[tokio::test]
    async fn a_viewer_request_after_a_rate_limit_waits_and_succeeds() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        #[derive(Clone)]
        struct OnceRateLimited(Arc<AtomicBool>);

        impl Respond for OnceRateLimited {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                if self.0.swap(true, Ordering::SeqCst) {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"login": "octocat"}))
                } else {
                    ResponseTemplate::new(429).append_header("retry-after", "1")
                }
            }
        }

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/user"))
            .respond_with(OnceRateLimited(Arc::new(AtomicBool::new(false))))
            .mount(&server)
            .await;
        let client = ForgeHttp::new(
            ForgeKind::GitHub,
            &server.uri(),
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap();

        let url = format!("{}/user", server.uri());
        let error = client.get_json(&url).await.expect_err("first 429");
        assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");

        let started = Instant::now();
        let viewer = client
            .get_json(&url)
            .await
            .expect("the viewer request waits and then succeeds");
        assert_eq!(viewer["login"], "octocat");
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "the request did not wait: {:?}",
            started.elapsed()
        );
    }

    /// An ordinary request has two separate times: the wait for a documented
    /// reset, and the transfer. A reset longer than one transfer's timeout is
    /// still waited out, and the request that follows succeeds; a single
    /// shared budget would have refused it before it sent anything. Both times
    /// are scaled down under `cfg(test)`, so the reset outlasts the timeout
    /// while the test stays short.
    #[tokio::test]
    async fn an_ordinary_request_waits_out_a_reset_longer_than_its_transfer_timeout() {
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/user"))
            .respond_with(
                ResponseTemplate::new(200)
                    // Two whole seconds: longer than the test transfer timeout,
                    // well inside the test wait cap.
                    .append_header("retry-after", "2")
                    .set_body_json(serde_json::json!({"login": "octocat"})),
            )
            .mount(&server)
            .await;
        let client = ForgeHttp::new(
            ForgeKind::GitHub,
            &server.uri(),
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap();

        let url = format!("{}/user", server.uri());
        // The first answer is fine and records the reset, so the limiter knows
        // the wait before the next request starts.
        client.get_json(&url).await.expect("first request");

        let started = Instant::now();
        let viewer = client
            .get_json(&url)
            .await
            .expect("an ordinary request waits out the reset and then succeeds");
        let elapsed = started.elapsed();
        assert_eq!(viewer["login"], "octocat");
        assert!(
            elapsed > DEFAULT_REQUEST_TIMEOUT,
            "the request gave up on a wait longer than its transfer timeout: {elapsed:?}"
        );
    }
    fn reset_in(seconds: u64) -> String {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs()
            + seconds)
            .to_string()
    }

    fn github(server: &wiremock::MockServer) -> ForgeHttp {
        ForgeHttp::new(
            ForgeKind::GitHub,
            &server.uri(),
            auth_header("authorization", "Bearer test-token-value"),
            "application/json",
            120,
        )
        .unwrap()
    }

    fn window_reply(
        resource: &str,
        remaining: u64,
        limit: u64,
        reset: &str,
    ) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({"ok": true}))
            .append_header("x-ratelimit-resource", resource)
            .append_header("x-ratelimit-remaining", remaining.to_string().as_str())
            .append_header("x-ratelimit-limit", limit.to_string().as_str())
            .append_header("x-ratelimit-reset", reset)
    }

    /// A spent search window (30 a minute) must not stop REST calls, and a
    /// GraphQL reply with points left must not reopen a spent REST window.
    #[tokio::test]
    async fn search_graphql_and_rest_windows_are_kept_apart() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        let reset = reset_in(600);
        Mock::given(method("GET"))
            .and(path("/api/v3/search/issues"))
            .respond_with(window_reply("search", 0, 30, &reset))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/a/b"))
            .respond_with(window_reply("core", 0, 5000, &reset))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/graphql"))
            .respond_with(window_reply("graphql", 4900, 5000, &reset))
            .mount(&server)
            .await;
        let client = github(&server);
        let base = server.uri();

        client
            .get_json(&format!("{base}/api/v3/search/issues?q=x"))
            .await
            .expect("search");
        let started = Instant::now();
        client
            .get_json(&format!("{base}/api/v3/repos/a/b"))
            .await
            .expect("a spent search window leaves REST alone");
        assert!(started.elapsed() < Duration::from_secs(1));

        // REST is now spent too; GraphQL has points left in its own window.
        client
            .post_json(&format!("{base}/api/graphql"), &Value::Null)
            .await
            .expect("graphql");
        let error = client
            .get_json(&format!("{base}/api/v3/repos/a/b"))
            .await
            .expect_err("the GraphQL reply did not reopen REST");
        assert!(
            matches!(
                error,
                ForgeError::RateLimited {
                    retry_at: Some(_),
                    ..
                }
            ),
            "{error:?}"
        );
        client
            .post_json(&format!("{base}/api/graphql"), &Value::Null)
            .await
            .expect("GraphQL still has its own points");
    }

    /// Background reads stop while a tenth of the window is left; the
    /// person's own request still goes out.
    /// Counts the GETs `server` saw.
    async fn gets(server: &wiremock::MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|request| request.method.as_str() == "GET")
            .count()
    }

    /// A list read that completes while a write is still running holds the
    /// old state: once the write ends, a background read asks again.
    #[tokio::test]
    async fn a_read_answered_during_a_write_is_not_reused_after_it() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(serde_json::json!({"id": 1}))
                    .set_delay(Duration::from_millis(400)),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([]))
                    .insert_header("etag", "\"v1\""),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/repos/a/b/issues/1/comments", server.uri());
        let comment = serde_json::json!({"body": "hi"});
        let (posted, read) = tokio::join!(client.post_json(&url, &comment), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            background(client.get_json(&url)).await
        });
        posted.expect("posted");
        read.expect("read during the write");
        assert_eq!(gets(&server).await, 1);
        background(client.get_json(&url))
            .await
            .expect("read after the write");
        assert_eq!(gets(&server).await, 2, "the stale read was reused");
    }

    /// A read sent before a write but answered after it was sent cannot
    /// vouch for the state after the write.
    #[tokio::test]
    async fn a_read_sent_before_a_write_is_not_reused_after_it() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"id": 1})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([]))
                    .insert_header("etag", "\"v1\"")
                    .set_delay(Duration::from_millis(400)),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/repos/a/b/issues/1/comments", server.uri());
        let (read, posted) = tokio::join!(background(client.get_json(&url)), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            client
                .post_json(&url, &serde_json::json!({"body": "hi"}))
                .await
        });
        read.expect("read");
        posted.expect("posted");
        assert_eq!(gets(&server).await, 1);
        background(client.get_json(&url))
            .await
            .expect("read after the write");
        assert_eq!(gets(&server).await, 2, "the pre-write read was reused");
    }

    /// With no write in between, a background read reuses a body confirmed
    /// moments ago (the one-poll saving stays).
    #[tokio::test]
    async fn a_recent_read_is_reused_by_a_background_read() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([]))
                    .insert_header("etag", "\"v1\""),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/repos/a/b/issues/1/comments", server.uri());
        client.get_json(&url).await.expect("read");
        background(client.get_json(&url)).await.expect("reused");
        assert_eq!(gets(&server).await, 1);
    }

    fn client_at(forge: ForgeKind, base: &str) -> ForgeHttp {
        ForgeHttp::new(forge, base, None, "application/json", 120).unwrap()
    }

    /// Windows are named by the endpoint relative to the API root, so a
    /// repository called `search` or `graphql` stays in `core`.
    #[test]
    fn rate_windows_are_named_relative_to_the_api_root() {
        let github = client_at(ForgeKind::GitHub, "https://github.com");
        for (url, window) in [
            ("https://api.github.com/search/issues?q=x", "search"),
            ("https://api.github.com/search/code", "search"),
            ("https://api.github.com/graphql", "graphql"),
            ("https://api.github.com/repos/acme/search/pulls", "core"),
            (
                "https://api.github.com/repos/search/widget/search/x",
                "core",
            ),
            ("https://api.github.com/repos/acme/graphql", "core"),
        ] {
            assert_eq!(github.resource_for(url), window, "{url}");
        }
        let ghes = client_at(ForgeKind::GitHub, "https://ghe.example.com");
        for (url, window) in [
            ("https://ghe.example.com/api/v3/search/issues?q=x", "search"),
            ("https://ghe.example.com/api/graphql", "graphql"),
            (
                "https://ghe.example.com/api/v3/repos/acme/search/pulls",
                "core",
            ),
            ("https://ghe.example.com/api/v3/repos/acme/graphql", "core"),
        ] {
            assert_eq!(ghes.resource_for(url), window, "{url}");
        }
        let gitlab = client_at(ForgeKind::GitLab, "https://gitlab.com");
        assert_eq!(
            gitlab.resource_for("https://gitlab.com/api/v4/search?scope=issues"),
            "core"
        );
    }

    /// A spent search window does not hold back a REST call on a repository
    /// that happens to be named `search`.
    #[tokio::test]
    async fn a_spent_search_window_leaves_a_repo_named_search_alone() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/search/issues"))
            .respond_with(window_reply("search", 0, 30, &reset_in(600)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/search/pulls"))
            .respond_with(window_reply("core", 4000, 5000, &reset_in(600)))
            .mount(&server)
            .await;
        let client = github(&server);
        client
            .get_json(&format!("{}/api/v3/search/issues?q=x", server.uri()))
            .await
            .expect("search read");
        client
            .request_within(
                Method::GET,
                &format!("{}/api/v3/repos/acme/search/pulls", server.uri()),
                None,
                false,
                Duration::from_millis(500),
            )
            .await
            .expect("core is untouched by the spent search window");
    }

    /// A `Retry-After` on a reply naming another window (`code_search`) still
    /// holds back the window the next request is checked against.
    #[tokio::test]
    async fn retry_after_holds_the_requests_own_window_too() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                wiremock::ResponseTemplate::new(429)
                    .append_header("x-ratelimit-resource", "code_search")
                    .append_header("retry-after", "30"),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/search/code?q=x", server.uri());
        client.get_json(&url).await.expect_err("429");
        let started = Instant::now();
        let error = client
            .request_within(Method::GET, &url, None, false, Duration::from_millis(500))
            .await
            .expect_err("held back");
        assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");
        assert!(started.elapsed() < Duration::from_millis(400));
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1, "the second request went out");
    }

    #[tokio::test]
    async fn background_reads_leave_the_reserve_for_interactive_ones() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(window_reply("core", 450, 5000, &reset_in(600)))
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/repos/a/b", server.uri());
        client.get_json(&url).await.expect("first read");

        let started = Instant::now();
        let error = background(client.get_json(&url))
            .await
            .expect_err("9% left: background stays out");
        assert!(
            matches!(error, ForgeError::RateLimited { retry_after_secs: Some(seconds), .. } if seconds > 500),
            "{error:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "background slept"
        );
        client.get_json(&url).await.expect("interactive goes out");
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(
            requests.len(),
            2,
            "the background read never reached the forge"
        );
    }

    /// Once a window drops below the reserve it stays closed to background
    /// reads until its reset, even if a late reply from the same window
    /// reports more; a late reply never raises what is left either.
    #[tokio::test]
    async fn a_late_reply_from_the_same_window_does_not_reopen_it() {
        let limiter = RateLimiter::new(ForgeKind::GitHub, 120);
        let reset = reset_in(600);
        let headers = |remaining: u64| {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-ratelimit-remaining",
                HeaderValue::from_str(&remaining.to_string()).unwrap(),
            );
            headers.insert("x-ratelimit-limit", HeaderValue::from_static("5000"));
            headers.insert("x-ratelimit-reset", HeaderValue::from_str(&reset).unwrap());
            headers
        };
        limiter.observe("core", &headers(100), true);
        limiter.observe("core", &headers(4000), true);
        {
            let budget = limiter.budget.lock().unwrap();
            let window = &budget.windows["core"];
            assert_eq!(window.remaining, Some(100));
            assert!(window.reserve_closed);
        }
        let error = background(limiter.acquire("core"))
            .await
            .expect_err("closed");
        assert!(matches!(error, ForgeError::RateLimited { .. }), "{error:?}");
        limiter
            .acquire("core")
            .await
            .expect("interactive still goes out");
    }

    /// A proxy's `403` with a `Retry-After` and no rate-limit headers or
    /// wording is a refusal, not a limit, and pauses nothing.
    #[tokio::test]
    async fn a_proxy_403_with_retry_after_is_not_a_rate_limit() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(403)
                    .append_header("retry-after", "120")
                    .set_body_string("Access denied by the corporate proxy"),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let url = format!("{}/api/v3/repos/a/b", server.uri());
        let error = client.get_json(&url).await.expect_err("403");
        assert!(matches!(error, ForgeError::Forbidden { .. }), "{error:?}");
        let started = Instant::now();
        let error = client.get_json(&url).await.expect_err("403 again");
        assert!(matches!(error, ForgeError::Forbidden { .. }), "{error:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the 403 paused the client"
        );
    }

    #[tokio::test]
    async fn secondary_limit_does_not_inherit_the_primary_reset() {
        let server = wiremock::MockServer::start().await;
        let http = github(&server);
        for (remaining, delay) in [("4900", None), ("4900", Some(35)), ("0", None)] {
            let mut headers = HeaderMap::new();
            headers.insert("x-ratelimit-reset", "2000000000".parse().unwrap());
            headers.insert("x-ratelimit-remaining", remaining.parse().unwrap());
            if delay.is_some() {
                headers.insert("retry-after", "35".parse().unwrap());
            }
            let Some(ForgeError::RateLimited {
                retry_at,
                retry_after_secs,
                ..
            }) = http.forbidden_rate_limit_in(&headers, "secondary rate limit")
            else {
                panic!("expected a limit");
            };
            assert_eq!(retry_at.is_some(), remaining == "0");
            assert_eq!(retry_after_secs, delay);
        }
    }

    /// GitHub's secondary limit is a `403` whose body names it.
    #[tokio::test]
    async fn a_403_naming_a_secondary_limit_is_a_rate_limit() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(403)
                    .append_header("retry-after", "30")
                    .set_body_json(
                        serde_json::json!({"message": "You have exceeded a secondary rate limit."}),
                    ),
            )
            .mount(&server)
            .await;
        let client = github(&server);
        let error = client
            .get_json(&format!("{}/api/v3/repos/a/b", server.uri()))
            .await
            .expect_err("limited");
        assert!(
            matches!(
                error,
                ForgeError::RateLimited {
                    retry_after_secs: Some(30),
                    ..
                }
            ),
            "{error:?}"
        );
    }

    /// A background read never waits on the local token bucket either: below
    /// the reserve it fails at once.
    #[tokio::test]
    async fn background_reads_do_not_drain_the_local_bucket() {
        let limiter = RateLimiter::new(ForgeKind::GitHub, 10);
        for _ in 0..9 {
            background(limiter.acquire("core"))
                .await
                .expect("above the reserve");
        }
        let started = Instant::now();
        background(limiter.acquire("core"))
            .await
            .expect_err("the last token is the person's");
        assert!(started.elapsed() < Duration::from_millis(500));
        limiter.acquire("core").await.expect("interactive takes it");
    }

    /// An oversized body is refused instead of held.
    #[tokio::test]
    async fn an_oversized_body_is_refused() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(2048)))
            .mount(&server)
            .await;
        let client = github(&server);
        let response = client
            .client
            .get(format!("{}/big", server.uri()))
            .send()
            .await
            .unwrap();
        let error = client
            .read_body(response, 1024)
            .await
            .expect_err("too large");
        assert!(matches!(error, ForgeError::TooLarge(_)), "{error:?}");
    }
}
