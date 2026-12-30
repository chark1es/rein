//! HTTP transports: streamable HTTP (2025-03-26+) and legacy HTTP+SSE.
//!
//! Both carry the same JSON-RPC messages; they differ in how a response comes
//! back. Streamable HTTP answers a `POST` either with `application/json` or
//! with a short `text/event-stream`; legacy SSE keeps one `GET` stream open,
//! announces a message endpoint, and every request is a `POST` whose response
//! arrives on the stream. Implementing both here keeps session-id handling,
//! header injection and error mapping in one place.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::task::JoinHandle;

use super::{
    AbandonGuard, CANCELLED_REASON, ConnectedUpstream, MAX_MESSAGE_BYTES, Upstream, UpstreamError,
    UpstreamEvent, UpstreamLimits, cancelled_params, discover, initialize_params, spawn_detached,
};
use crate::jsonrpc::{self, Incoming};
use crate::oauth::{self, ServerAuth};
use crate::types::ServerCapabilities;

const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
/// The most read of an answer that refuses a request, and the characters of
/// it a message quotes. Much more is read than quoted, so that a token the
/// server sends back is whole when it is taken out.
const MAX_REFUSAL_BYTES: usize = 64 * 1024;
const QUOTED_CHARS: usize = 512;
const ACCEPT_VALUE: &str = "application/json, text/event-stream";
/// The most a `notifications/cancelled` sent after a dropped call may take.
const CANCEL_NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many same-origin redirects a request follows before it gives up.
const MAX_REDIRECTS: usize = 10;

/// The parts of a URL that make up its origin: scheme, host and port.
fn origin_of(url: &reqwest::Url) -> (String, Option<String>, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().map(str::to_ascii_lowercase),
        url.port_or_known_default(),
    )
}

/// Whether two URLs share scheme, host and port.
pub(crate) fn same_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
    origin_of(left) == origin_of(right)
}

/// Shows only a URL's origin, so an error never repeats a path or query that
/// may carry a token.
fn origin_label(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("?");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

/// Builds the HTTP client both transports use.
fn http_client() -> Result<reqwest::Client, UpstreamError> {
    http_client_builder().build().map_err(|error| {
        UpstreamError::Transport(format!("could not build an HTTP client: {error}"))
    })
}

/// How every request to a configured server is made.
///
/// Every request carries the server's configured headers, and reqwest strips
/// only `Authorization`, `Cookie` and their proxy kin on a cross-host
/// redirect: an `X-API-Key` would follow a redirect anywhere. So a redirect is
/// followed only while it stays on the origin it came from; any other redirect
/// stops, and [`refuse_redirect`] turns the 3xx into a clear error.
pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let stays = attempt
            .previous()
            .last()
            .is_some_and(|previous| same_origin(previous, attempt.url()));
        if stays {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::Client::builder().redirect(policy)
}

/// A reqwest error for a message, without its URL: reqwest's `Display` appends
/// ` for url (<full url>)`, which would repeat a token kept in a configured
/// URL's query. The error's causes (a refused connection, a DNS failure)
/// follow, since they say what actually went wrong.
pub(crate) fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !cause_text.is_empty() && !text.ends_with(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

/// Fails a response that is a redirect the client did not follow, which means
/// it pointed at another origin.
fn refuse_redirect(name: &str, response: &reqwest::Response) -> Result<(), UpstreamError> {
    if !response.status().is_redirection() {
        return Ok(());
    }
    let target = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| response.url().join(location).ok())
        .map(|url| origin_label(&url))
        .unwrap_or_else(|| "another address".to_owned());
    Err(UpstreamError::Transport(format!(
        "\"{name}\" redirected ({}) to {target}; rein follows a redirect only on the same \
         origin, so the server's headers are not sent there. Update the server's URL if it moved",
        response.status()
    )))
}

/// Sends the request `build` makes, with the server's sign-in when it has
/// one (ADR-265).
///
/// A token the server answers 401 to is refreshed and the request sent once
/// more, which is safe even for a tool call: the server never ran it. When
/// that does not help, the error says the person has to sign in. The token
/// goes where the configured headers go: to this server, and along a
/// redirect only while it stays on the same origin.
async fn send(
    auth: Option<&Arc<ServerAuth>>,
    failure: &str,
    build: impl Fn() -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, UpstreamError> {
    let mut refused: Option<String> = None;
    loop {
        let token = match auth {
            Some(auth) => auth.token(refused.as_deref()).await?,
            None => None,
        };
        let mut request = build();
        if let Some(token) = &token {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|error| UpstreamError::Transport(format!("{failure}: {}", describe(error))))?;
        let Some(auth) = auth else {
            return Ok(response);
        };
        let Some(challenge) = oauth::challenge(&response) else {
            if token.is_some() && response.status().is_success() {
                auth.accepted();
            }
            return Ok(response);
        };
        if token.is_some() && refused.is_none() && !challenge.step_up {
            refused = token;
            continue;
        }
        let status = response.status();
        let body = refusal(Some(auth), response).await;
        return Err(auth.refused(&challenge, status, &body));
    }
}

/// What a server wrote with an answer that refuses a request, for a message:
/// without the values it was sent, which are taken out before it is cut short.
async fn refusal(auth: Option<&Arc<ServerAuth>>, response: reqwest::Response) -> String {
    let body = read_body(response, MAX_REFUSAL_BYTES, true)
        .await
        .unwrap_or_default();
    let mut body = crate::references::live_values().redact(&body).into_owned();
    if let Some(auth) = auth {
        body = auth.scrub(&body);
    }
    body.trim().chars().take(QUOTED_CHARS).collect()
}

/// `error` without the tokens the server was sent, should it repeat them.
fn scrub_error(auth: Option<&Arc<ServerAuth>>, error: UpstreamError) -> UpstreamError {
    match auth {
        Some(auth) => error.map_text(&|text| *text = auth.scrub(text)),
        None => error,
    }
}

/// An answer without the tokens the server was sent.
fn scrub_answer(
    auth: Option<&Arc<ServerAuth>>,
    answer: Result<Value, UpstreamError>,
) -> Result<Value, UpstreamError> {
    answer
        .map(|mut value| {
            if let Some(auth) = auth {
                auth.scrub_json(&mut value);
            }
            value
        })
        .map_err(|error| scrub_error(auth, error))
}

fn empty_capabilities() -> &'static ServerCapabilities {
    static EMPTY: std::sync::OnceLock<ServerCapabilities> = std::sync::OnceLock::new();
    EMPTY.get_or_init(ServerCapabilities::default)
}

/// One decoded SSE event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SseEvent {
    /// `event:` field, when present.
    pub event: Option<String>,
    /// Concatenated `data:` lines.
    pub data: String,
}

/// Incremental SSE decoder.
///
/// Kept public for the tests that feed it chunks split at awkward byte
/// boundaries; production code only uses [`SseDecoder::push`].
#[derive(Default)]
pub struct SseDecoder {
    buffer: String,
    /// How much of `buffer` is already known to hold no event boundary. A
    /// boundary is at most 4 bytes, so a search resumes 3 bytes before it:
    /// a large event that arrives in small chunks is scanned once, not once
    /// per chunk (t3code #38249).
    scanned: usize,
}

impl SseDecoder {
    /// Adds bytes and returns every event completed by them.
    pub fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        let mut consumed = 0;
        loop {
            let from = floor_char_boundary(&self.buffer, self.scanned.saturating_sub(3));
            let from = from.max(consumed);
            match event_boundary(&self.buffer[from..]) {
                Some((index, width)) => {
                    let end = from + index;
                    if let Some(event) = parse_block(&self.buffer[consumed..end]) {
                        events.push(event);
                    }
                    consumed = end + width;
                    self.scanned = consumed;
                }
                None => {
                    self.scanned = self.buffer.len();
                    break;
                }
            }
        }
        if consumed > 0 {
            // One shift per push, however many events it completed.
            self.buffer.drain(..consumed);
            self.scanned -= consumed;
        }
        events
    }

    /// Bytes not yet part of a complete event.
    pub fn pending(&self) -> &str {
        &self.buffer
    }
}

/// The largest char boundary at or below `index`.
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The first blank line in `text`: its offset and width. One pass over the
/// bytes, so a search is linear in what it looks at.
fn event_boundary(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        match (bytes[index], bytes[index + 1]) {
            (b'\n', b'\n') => return Some((index, 2)),
            (b'\r', b'\r') => return Some((index, 2)),
            (b'\r', b'\n') if bytes.get(index + 2..index + 4) == Some(b"\r\n") => {
                return Some((index, 4));
            }
            _ => index += 1,
        }
    }
    None
}

fn parse_block(block: &str) -> Option<SseEvent> {
    let mut event = SseEvent::default();
    let mut data = Vec::new();
    for line in block.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => event.event = Some(value.to_owned()),
            "data" => data.push(value.to_owned()),
            _ => {}
        }
    }
    if data.is_empty() {
        if event.event.is_some() {
            return Some(event);
        }
        return None;
    }
    event.data = data.join("\n");
    Some(event)
}

/// Decodes streamed bytes without turning a split UTF-8 sequence into U+FFFD.
///
/// SSE chunks end at arbitrary byte boundaries; an incomplete trailing sequence
/// is carried into the next chunk, while genuinely invalid bytes decode lossily.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        // Only the incomplete suffix of the previous chunk is carried over, so
        // walking a chunk of invalid bytes never shifts the whole buffer.
        self.pending.extend_from_slice(bytes);
        let mut text = String::with_capacity(self.pending.len());
        let mut cursor = 0;
        loop {
            match std::str::from_utf8(&self.pending[cursor..]) {
                Ok(complete) => {
                    text.push_str(complete);
                    cursor = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if let Ok(prefix) = std::str::from_utf8(&self.pending[cursor..cursor + valid]) {
                        text.push_str(prefix);
                    }
                    cursor += valid;
                    match error.error_len() {
                        Some(len) => {
                            text.push(char::REPLACEMENT_CHARACTER);
                            cursor += len;
                        }
                        None => break,
                    }
                }
            }
        }
        // Keep only the bytes that could start a sequence continued by the
        // next chunk.
        self.pending.drain(..cursor);
        text
    }

    /// Flushes the end of a stream: leftover partial bytes become one U+FFFD
    /// instead of being dropped silently.
    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        self.pending.clear();
        String::from(char::REPLACEMENT_CHARACTER)
    }
}

/// A streamable-HTTP connection.
pub struct StreamableHttpUpstream {
    /// This connection, for the best-effort cancel a dropped call sends.
    this: Weak<Self>,
    name: String,
    url: String,
    headers: BTreeMap<String, String>,
    auth: Option<Arc<ServerAuth>>,
    client: reqwest::Client,
    session_id: Mutex<Option<String>>,
    /// Held while a session the server forgot is started again, so calls
    /// that all saw the same 404 start one new session between them.
    reinit: Mutex<()>,
    protocol_version: String,
    next_id: AtomicI64,
    events: broadcast::Sender<UpstreamEvent>,
    server_info: std::sync::OnceLock<Option<String>>,
    capabilities: std::sync::OnceLock<ServerCapabilities>,
    instructions: std::sync::OnceLock<Option<String>>,
}

/// Why one HTTP round trip did not produce an answer.
enum Attempt {
    /// It failed for good.
    Failed(UpstreamError),
    /// The server answered HTTP 404 to a request that carried this session
    /// id: it forgot the session (a restart, a deploy, an idle timeout).
    SessionGone(String),
}

impl From<UpstreamError> for Attempt {
    fn from(error: UpstreamError) -> Self {
        Self::Failed(error)
    }
}

impl Attempt {
    fn into_error(self) -> UpstreamError {
        match self {
            Self::Failed(error) => error,
            Self::SessionGone(_) => UpstreamError::Transport(
                "the upstream answered HTTP 404: it no longer knows this session".into(),
            ),
        }
    }
}

impl StreamableHttpUpstream {
    /// Posts one message. Returns the response and the session id it was
    /// sent with. A `fresh` post (an `initialize`) is sent with no session
    /// id, and its answer replaces the stored one, also with none: the stale
    /// id is kept until then, so a restart dropped half way (a Stop, the
    /// deadline) leaves the old id to be answered 404 and restarted again,
    /// not no id at all (WP44).
    async fn post(
        &self,
        body: &Value,
        fresh: bool,
    ) -> Result<(reqwest::Response, Option<String>), UpstreamError> {
        let sent = if fresh {
            None
        } else {
            self.session_id.lock().await.clone()
        };
        let failure = format!("HTTP request to \"{}\" failed", self.name);
        let response = send(self.auth.as_ref(), &failure, || {
            let mut request = self
                .client
                .post(&self.url)
                .header(ACCEPT, ACCEPT_VALUE)
                .header(CONTENT_TYPE, "application/json")
                .header(PROTOCOL_HEADER, &self.protocol_version)
                .json(body);
            for (key, value) in &self.headers {
                request = request.header(key, value);
            }
            if let Some(session) = &sent {
                request = request.header(SESSION_HEADER, session);
            }
            request
        })
        .await?;
        refuse_redirect(&self.name, &response)
            .map_err(|error| scrub_error(self.auth.as_ref(), error))?;
        let session = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if session.is_some() || (fresh && response.status().is_success()) {
            *self.session_id.lock().await = session;
        }
        Ok((response, sent))
    }

    /// One request and its answer, by `deadline`. Unless it is part of one,
    /// it waits for a session restart in progress, so it is never sent in
    /// the moment the old session is cleared and the new one not yet set.
    async fn exchange(
        &self,
        body: &Value,
        id: i64,
        deadline: tokio::time::Instant,
        restarting: bool,
    ) -> Result<Value, Attempt> {
        if !restarting {
            drop(
                tokio::time::timeout_at(deadline, self.reinit.lock())
                    .await
                    .map_err(|_| UpstreamError::Timeout)?,
            );
        }
        let (response, sent) = tokio::time::timeout_at(deadline, self.post(body, restarting))
            .await
            .map_err(|_| UpstreamError::Timeout)??;
        if response.status() == reqwest::StatusCode::NOT_FOUND
            && let Some(sent) = sent
        {
            return Err(Attempt::SessionGone(sent));
        }
        // Returns at the response for `id`; dropping the rest of an event
        // stream the server keeps open closes the connection.
        let answer = tokio::time::timeout_at(
            deadline,
            parse_http_response(self.auth.as_ref(), response, id),
        )
        .await
        .map_err(|_| UpstreamError::Timeout)?;
        Ok(scrub_answer(self.auth.as_ref(), answer)?)
    }

    /// Starts a new session after the server forgot `stale` (MCP 2025-06-18:
    /// a client that gets HTTP 404 for a request with a session id "MUST
    /// start a new session by sending a new InitializeRequest without a
    /// session ID").
    async fn reinitialize(
        &self,
        stale: &str,
        deadline: tokio::time::Instant,
    ) -> Result<(), UpstreamError> {
        let _gate = self.reinit.lock().await;
        if self.session_id.lock().await.as_deref() != Some(stale) {
            // Another call already started the new session.
            return Ok(());
        }
        // `stale` stays stored until the new id arrives: `initialize` is
        // posted fresh, without it.
        tracing::info!(server = %self.name, "the MCP server forgot its session; starting a new one");
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = jsonrpc::request(id, "initialize", initialize_params());
        self.exchange(&body, id, deadline, true)
            .await
            .map_err(Attempt::into_error)?;
        tokio::time::timeout_at(
            deadline,
            self.notify("notifications/initialized", Value::Null),
        )
        .await
        .map_err(|_| UpstreamError::Timeout)??;
        // The restarted server may offer other tools than the cached ones.
        for event in [
            UpstreamEvent::ToolsChanged {
                server: self.name.clone(),
            },
            UpstreamEvent::ResourcesChanged {
                server: self.name.clone(),
            },
            UpstreamEvent::PromptsChanged {
                server: self.name.clone(),
            },
        ] {
            let _ = self.events.send(event);
        }
        Ok(())
    }
}

/// Whether a `Content-Type` names an event stream, in any letter case and
/// with or without parameters.
fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Whether an SSE event carries a JSON-RPC message: the default event type
/// or `message`. Other named events (`endpoint`, a server's own) are not.
fn is_message_event(event: &SseEvent) -> bool {
    event.event.as_deref().is_none_or(|name| name == "message")
}

#[async_trait]
impl Upstream for StreamableHttpUpstream {
    fn server_info(&self) -> Option<&str> {
        self.server_info.get().and_then(|info| info.as_deref())
    }

    fn capabilities(&self) -> &ServerCapabilities {
        self.capabilities
            .get()
            .unwrap_or_else(|| empty_capabilities())
    }

    fn instructions(&self) -> Option<&str> {
        self.instructions.get().and_then(|text| text.as_deref())
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = jsonrpc::request(id, method, params);
        // A call dropped before its answer (a Stop, the hub's deadline) tells
        // the server to stop working on it; `initialize` is never cancelled.
        let guard = (method != "initialize").then(|| {
            let this = self.this.clone();
            AbandonGuard::new(move || {
                spawn_detached(async move {
                    if let Some(this) = this.upgrade() {
                        // Bounded: a hung server must not keep this task,
                        // the upstream and a socket alive for good.
                        let _ = tokio::time::timeout(
                            CANCEL_NOTIFY_TIMEOUT,
                            this.notify(
                                "notifications/cancelled",
                                cancelled_params(id, CANCELLED_REASON),
                            ),
                        )
                        .await;
                    }
                });
            })
        });
        let restarting = method == "initialize";
        let result = match self.exchange(&body, id, deadline, restarting).await {
            // The server never ran a request it answered 404, so sending it
            // again on the new session is safe, even for a tool call.
            Err(Attempt::SessionGone(stale)) if method != "initialize" => {
                match self.reinitialize(&stale, deadline).await {
                    Ok(()) => self
                        .exchange(&body, id, deadline, false)
                        .await
                        .map_err(Attempt::into_error),
                    Err(error) => Err(error),
                }
            }
            other => other.map_err(Attempt::into_error),
        };
        // A request that ran out of time is abandoned too: the guard fires.
        if let Some(guard) = guard
            && !matches!(result, Err(UpstreamError::Timeout))
        {
            guard.disarm();
        }
        result
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        let (response, _) = self
            .post(&jsonrpc::notification(method, params), false)
            .await?;
        if response.status().is_success() || response.status().as_u16() == 202 {
            return Ok(());
        }
        Err(UpstreamError::Transport(format!(
            "\"{}\" rejected a notification with HTTP {}",
            self.name,
            response.status()
        )))
    }

    async fn shutdown(&self) {
        // Streamable HTTP has no persistent process; deleting the session is
        // best-effort and a failure means the server already forgot it.
        let session = self.session_id.lock().await.take();
        if let Some(session) = session {
            let mut request = self
                .client
                .delete(&self.url)
                .header(SESSION_HEADER, session);
            for (key, value) in &self.headers {
                request = request.header(key, value);
            }
            if let Some(token) = self.auth.as_ref().and_then(|auth| auth.current()) {
                request = request.bearer_auth(token);
            }
            let _ = request.send().await;
        }
    }
}

async fn parse_http_response(
    auth: Option<&Arc<ServerAuth>>,
    response: reqwest::Response,
    id: i64,
) -> Result<Value, UpstreamError> {
    let status = response.status();
    if !status.is_success() {
        let body = refusal(auth, response).await;
        return Err(UpstreamError::Transport(format!(
            "the upstream answered HTTP {status}: {body}"
        )));
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if is_event_stream(&content_type) {
        return read_event_stream_response(response, id).await;
    }
    let text = read_body(response, MAX_MESSAGE_BYTES, false).await?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        UpstreamError::Protocol(format!("the upstream returned invalid JSON: {error}"))
    })?;
    if let Some(outcome) = response_outcome(value.clone(), id) {
        return outcome;
    }
    if let Value::Array(items) = value {
        for item in items {
            if let Some(outcome) = response_outcome(item, id) {
                return outcome;
            }
        }
    }
    Err(UpstreamError::Protocol(format!(
        "the upstream returned no response for request {id}"
    )))
}

/// Reads a streamable-HTTP event stream event by event and returns as soon
/// as the response for `id` arrives (t3code #37872). Closing the stream is
/// only a SHOULD for the server; one that keeps it open after answering
/// would otherwise hold every call until the tool deadline.
async fn read_event_stream_response(
    mut response: reqwest::Response,
    id: i64,
) -> Result<Value, UpstreamError> {
    let mut chunks = SseChunks::default();
    loop {
        let chunk = response.chunk().await.map_err(|error| {
            UpstreamError::Transport(format!("could not read the response body: {error}"))
        })?;
        let (events, ended) = match chunk {
            Some(chunk) => (chunks.push(&chunk), false),
            None => (chunks.finish(), true),
        };
        for event in events.into_iter().filter(is_message_event) {
            let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            if let Some(outcome) = response_outcome(value, id) {
                return outcome;
            }
        }
        if ended {
            return Err(UpstreamError::Protocol(format!(
                "the event stream ended without a response for request {id}"
            )));
        }
        // An event that never ends would otherwise buffer without limit.
        if chunks.decoder.pending().len() > MAX_MESSAGE_BYTES {
            return Err(too_large(MAX_MESSAGE_BYTES));
        }
    }
}

fn response_outcome(value: Value, id: i64) -> Option<Result<Value, UpstreamError>> {
    let matches = value
        .get("id")
        .and_then(jsonrpc::numeric_id)
        .is_some_and(|candidate| candidate == id);
    if !matches {
        return None;
    }
    if let Some(error) = value.get("error") {
        let error = serde_json::from_value(error.clone()).ok()?;
        return Some(Err(UpstreamError::Rpc(error)));
    }
    Some(Ok(value.get("result").cloned().unwrap_or(Value::Null)))
}

/// Connects to a streamable-HTTP endpoint and performs the handshake.
pub async fn connect_streamable(
    name: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    auth: Option<Arc<ServerAuth>>,
    limits: &UpstreamLimits,
    events: broadcast::Sender<UpstreamEvent>,
) -> Result<ConnectedUpstream, UpstreamError> {
    let client = http_client()?;
    let upstream = Arc::new_cyclic(|this| StreamableHttpUpstream {
        this: this.clone(),
        name: name.to_owned(),
        url: url.to_owned(),
        headers: headers.clone(),
        auth,
        client,
        session_id: Mutex::new(None),
        reinit: Mutex::new(()),
        protocol_version: crate::LATEST_PROTOCOL_VERSION.to_owned(),
        next_id: AtomicI64::new(1),
        events,
        server_info: std::sync::OnceLock::new(),
        capabilities: std::sync::OnceLock::new(),
        instructions: std::sync::OnceLock::new(),
    });
    let initialize = upstream
        .request("initialize", initialize_params(), limits.request_timeout)
        .await?;
    let capabilities =
        ServerCapabilities::from_json(initialize.get("capabilities").unwrap_or(&Value::Null));
    let _ = upstream.capabilities.set(capabilities);
    let _ = upstream.server_info.set(
        initialize
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    let _ = upstream.instructions.set(
        initialize
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    upstream
        .notify("notifications/initialized", Value::Null)
        .await?;
    discover(upstream, limits).await
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, UpstreamError>>>>>;

/// A legacy HTTP+SSE connection.
pub struct LegacySseUpstream {
    /// This connection, for the best-effort cancel a dropped call sends.
    this: Weak<Self>,
    name: String,
    post_url: String,
    headers: BTreeMap<String, String>,
    auth: Option<Arc<ServerAuth>>,
    client: reqwest::Client,
    pending: Pending,
    next_id: AtomicI64,
    /// Set when the event stream ends or the connection is shut down: no
    /// answer can arrive any more.
    closed: Arc<AtomicBool>,
    reader: Mutex<Option<SseReader>>,
    server_info: std::sync::OnceLock<Option<String>>,
    capabilities: std::sync::OnceLock<ServerCapabilities>,
    instructions: std::sync::OnceLock<Option<String>>,
}

// Own the stream from the moment it starts, including both halves of
// the handshake. Dropping a JoinHandle alone would detach its task.
struct SseReader(JoinHandle<()>);

impl Drop for SseReader {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl LegacySseUpstream {
    async fn post(&self, body: &Value) -> Result<(), UpstreamError> {
        let failure = format!("HTTP request to \"{}\" failed", self.name);
        let response = send(self.auth.as_ref(), &failure, || {
            let mut request = self
                .client
                .post(&self.post_url)
                .header(CONTENT_TYPE, "application/json")
                .json(body);
            for (key, value) in &self.headers {
                request = request.header(key, value);
            }
            request
        })
        .await?;
        refuse_redirect(&self.name, &response)
            .map_err(|error| scrub_error(self.auth.as_ref(), error))?;
        if response.status().is_success() {
            return Ok(());
        }
        Err(UpstreamError::Transport(format!(
            "\"{}\" rejected a message with HTTP {}",
            self.name,
            response.status()
        )))
    }
}

#[async_trait]
impl Upstream for LegacySseUpstream {
    fn server_info(&self) -> Option<&str> {
        self.server_info.get().and_then(|info| info.as_deref())
    }

    fn capabilities(&self) -> &ServerCapabilities {
        self.capabilities
            .get()
            .unwrap_or_else(|| empty_capabilities())
    }

    fn instructions(&self) -> Option<&str> {
        self.instructions.get().and_then(|text| text.as_deref())
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id, sender);
        // Dropped before its answer (a Stop, the hub's deadline, a timeout):
        // the waiter leaves the pending map and the server is told to stop.
        let guard = {
            let this = self.this.clone();
            let initialize = method == "initialize";
            AbandonGuard::new(move || {
                spawn_detached(async move {
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    this.pending.lock().await.remove(&id);
                    if !initialize && !this.closed.load(Ordering::SeqCst) {
                        let _ = tokio::time::timeout(
                            CANCEL_NOTIFY_TIMEOUT,
                            this.notify(
                                "notifications/cancelled",
                                cancelled_params(id, CANCELLED_REASON),
                            ),
                        )
                        .await;
                    }
                });
            })
        };
        if let Err(error) = self.post(&jsonrpc::request(id, method, params)).await {
            guard.disarm();
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => {
                guard.disarm();
                scrub_answer(self.auth.as_ref(), result)
            }
            Ok(Err(_)) => {
                guard.disarm();
                Err(UpstreamError::Transport(format!(
                    "\"{}\" closed before answering",
                    self.name
                )))
            }
            Err(_) => {
                drop(guard);
                Err(UpstreamError::Timeout)
            }
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        self.post(&jsonrpc::notification(method, params)).await
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        drop(self.reader.lock().await.take());
        let mut pending = self.pending.lock().await;
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err(UpstreamError::Transport(
                "the server was stopped".into(),
            )));
        }
    }
}

/// Connects to a legacy HTTP+SSE endpoint and performs the handshake.
pub async fn connect_legacy_sse(
    name: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    auth: Option<Arc<ServerAuth>>,
    limits: &UpstreamLimits,
    events: broadcast::Sender<UpstreamEvent>,
) -> Result<ConnectedUpstream, UpstreamError> {
    let client = http_client()?;
    let connect = send(auth.as_ref(), "SSE connect failed", || {
        let mut request = client.get(url).header(ACCEPT, "text/event-stream");
        for (key, value) in headers {
            request = request.header(key, value);
        }
        request
    });
    let response = tokio::time::timeout(limits.request_timeout, connect)
        .await
        .map_err(|_| UpstreamError::Timeout)??;
    refuse_redirect(name, &response).map_err(|error| scrub_error(auth.as_ref(), error))?;
    if !response.status().is_success() {
        return Err(UpstreamError::Transport(format!(
            "the SSE endpoint answered HTTP {}",
            response.status()
        )));
    }

    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let (endpoint_tx, endpoint_rx) = oneshot::channel();
    let reader = SseReader(tokio::spawn(read_sse_stream(
        response,
        Arc::clone(&pending),
        Arc::clone(&closed),
        url.to_owned(),
        name.to_owned(),
        events,
        endpoint_tx,
    )));
    let post_url = tokio::time::timeout(limits.request_timeout, endpoint_rx)
        .await
        .map_err(|_| UpstreamError::Timeout)?
        .map_err(|_| {
            UpstreamError::Protocol("the SSE stream closed before its endpoint event".into())
        })?
        .map_err(|error| scrub_error(auth.as_ref(), error))?;

    let upstream = Arc::new_cyclic(|this| LegacySseUpstream {
        this: this.clone(),
        name: name.to_owned(),
        post_url,
        headers: headers.clone(),
        auth,
        client,
        pending,
        next_id: AtomicI64::new(1),
        closed,
        reader: Mutex::new(Some(reader)),
        server_info: std::sync::OnceLock::new(),
        capabilities: std::sync::OnceLock::new(),
        instructions: std::sync::OnceLock::new(),
    });

    let initialize = upstream
        .request("initialize", initialize_params(), limits.request_timeout)
        .await?;
    let capabilities =
        ServerCapabilities::from_json(initialize.get("capabilities").unwrap_or(&Value::Null));
    let _ = upstream.capabilities.set(capabilities);
    let _ = upstream.server_info.set(
        initialize
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    let _ = upstream.instructions.set(
        initialize
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
    upstream
        .notify("notifications/initialized", Value::Null)
        .await?;
    discover(upstream, limits).await
}

/// Decodes one chunk of a legacy SSE byte stream into complete events.
///
/// The stream loop below calls this, so the UTF-8 decoder is on the path a
/// reader actually takes: a character split between two chunks is decoded once
/// (not two replacement characters) and an event split between two chunks is
/// joined before it is dispatched. An unfinished event stays buffered.
#[derive(Default)]
struct SseChunks {
    utf8: Utf8Stream,
    decoder: SseDecoder,
}

impl SseChunks {
    /// Decodes a chunk and returns the events it completed.
    fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let text = self.utf8.push(chunk);
        self.decoder.push(&text)
    }

    /// Finishes the stream. A truncated trailing character becomes one
    /// replacement character; an event without its terminating blank line is
    /// not dispatched, just as it never was on a live stream.
    fn finish(&mut self) -> Vec<SseEvent> {
        let text = self.utf8.finish();
        self.decoder.push(&text)
    }
}

/// Reads a response body as text, holding at most `max` bytes (ADR-127).
/// Past the limit it fails, or with `truncate` keeps what fit.
pub(crate) async fn read_body(
    mut response: reqwest::Response,
    max: usize,
    truncate: bool,
) -> Result<String, UpstreamError> {
    if !truncate
        && response
            .content_length()
            .is_some_and(|length| length > max as u64)
    {
        return Err(too_large(max));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        UpstreamError::Transport(format!(
            "could not read the response body: {}",
            describe(error)
        ))
    })? {
        if body.len() + chunk.len() > max {
            if truncate {
                body.extend_from_slice(&chunk[..max - body.len()]);
                break;
            }
            return Err(too_large(max));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn too_large(max: usize) -> UpstreamError {
    UpstreamError::Transport(format!(
        "the upstream's response is larger than {} MiB",
        max / (1024 * 1024)
    ))
}

async fn read_sse_stream(
    response: reqwest::Response,
    pending: Pending,
    closed: Arc<AtomicBool>,
    base_url: String,
    name: String,
    events: broadcast::Sender<UpstreamEvent>,
    endpoint_tx: oneshot::Sender<Result<String, UpstreamError>>,
) {
    let mut endpoint_tx = Some(endpoint_tx);
    let mut chunks = SseChunks::default();
    let mut stream = response.bytes_stream();
    let mut finished = false;
    loop {
        let complete = match stream.next().await {
            Some(Ok(chunk)) => {
                let complete = chunks.push(&chunk);
                // An event that never ends would otherwise buffer forever.
                if chunks.decoder.pending().len() > MAX_MESSAGE_BYTES {
                    tracing::warn!(server = %name, "an SSE event grew past the message limit");
                    if let Some(sender) = endpoint_tx.take() {
                        let _ = sender.send(Err(too_large(MAX_MESSAGE_BYTES)));
                    }
                    break;
                }
                complete
            }
            Some(Err(error)) => {
                if let Some(sender) = endpoint_tx.take() {
                    let _ = sender.send(Err(UpstreamError::Transport(describe(error))));
                }
                break;
            }
            None if !finished => {
                finished = true;
                chunks.finish()
            }
            None => break,
        };
        for event in complete {
            match event.event.as_deref() {
                Some("endpoint") | None if endpoint_tx.is_some() => {
                    if let Some(sender) = endpoint_tx.take() {
                        let _ = sender.send(resolve_endpoint(&base_url, event.data.trim()));
                    }
                }
                _ => {}
            }
            if !is_message_event(&event) || endpoint_tx.is_some() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            match jsonrpc::parse_message(value) {
                Ok(Incoming::Response { id, result, error }) => {
                    let Some(numeric) = jsonrpc::numeric_id(&id) else {
                        continue;
                    };
                    let Some(sender) = pending.lock().await.remove(&numeric) else {
                        continue;
                    };
                    let outcome = match (result, error) {
                        (_, Some(error)) => Err(UpstreamError::Rpc(error)),
                        (Some(result), None) => Ok(result),
                        (None, None) => Err(UpstreamError::Protocol(
                            "a response carried neither result nor error".into(),
                        )),
                    };
                    let _ = sender.send(outcome);
                }
                Ok(Incoming::Notification { method, .. }) => {
                    let event = match method.as_str() {
                        "notifications/tools/list_changed" => Some(UpstreamEvent::ToolsChanged {
                            server: name.clone(),
                        }),
                        "notifications/resources/list_changed" => {
                            Some(UpstreamEvent::ResourcesChanged {
                                server: name.clone(),
                            })
                        }
                        "notifications/prompts/list_changed" => {
                            Some(UpstreamEvent::PromptsChanged {
                                server: name.clone(),
                            })
                        }
                        _ => None,
                    };
                    if let Some(event) = event {
                        let _ = events.send(event);
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(sender) = endpoint_tx.take() {
        let _ = sender.send(Err(UpstreamError::Protocol(
            "the SSE stream closed before its endpoint event".into(),
        )));
    }
    // No answer can arrive any more: the hub takes this connection out of
    // service and starts a new one.
    closed.store(true, Ordering::SeqCst);
    let mut pending = pending.lock().await;
    for (_, sender) in pending.drain() {
        let _ = sender.send(Err(UpstreamError::Transport(format!("\"{name}\" closed"))));
    }
}

/// Resolves a legacy SSE `endpoint` event against the stream's URL.
///
/// Every message is then posted there with all the server's configured
/// headers, `Authorization` included, so the endpoint must stay on the stream's
/// origin. Like the official MCP TypeScript SDK, an endpoint on another
/// scheme, host or port is refused rather than trusted.
fn resolve_endpoint(base_url: &str, endpoint: &str) -> Result<String, UpstreamError> {
    let base = reqwest::Url::parse(base_url)
        .map_err(|_| UpstreamError::Protocol("the SSE stream URL is not a valid URL".into()))?;
    let joined = base
        .join(endpoint)
        .map_err(|_| UpstreamError::Protocol("the SSE endpoint event is not a valid URL".into()))?;
    if !same_origin(&base, &joined) {
        return Err(UpstreamError::Protocol(format!(
            "the SSE endpoint event names {}, not the stream's origin {}; rein sends the \
             server's headers only to its own origin",
            origin_label(&joined),
            origin_label(&base)
        )));
    }
    Ok(joined.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A streamable-HTTP MCP server that forgets sessions on demand, keeps
    /// an event stream open after answering, and never answers `hang`.
    #[derive(Default)]
    struct Server {
        inits: std::sync::atomic::AtomicU32,
        /// Never answer `initialize` while set.
        hang_init: std::sync::atomic::AtomicBool,
        sessions: std::sync::Mutex<std::collections::HashSet<String>>,
        cancelled: std::sync::Mutex<Vec<Value>>,
    }

    async fn serve_mcp(
        axum::extract::State(server): axum::extract::State<Arc<Server>>,
        headers: axum::http::HeaderMap,
        axum::Json(message): axum::Json<Value>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let id = message["id"].clone();
        if method == "initialize" && server.hang_init.load(Ordering::SeqCst) {
            return futures::future::pending().await;
        }
        if method == "initialize" {
            let n = server.inits.fetch_add(1, Ordering::SeqCst) + 1;
            let session = format!("s{n}");
            server.sessions.lock().unwrap().insert(session.clone());
            let body = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": crate::LATEST_PROTOCOL_VERSION,
                "capabilities": {},
                "serverInfo": {"name": "http-fixture"}
            }});
            return ([(SESSION_HEADER, session)], axum::Json(body)).into_response();
        }
        let known = headers
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|session| server.sessions.lock().unwrap().contains(session));
        if !known {
            return axum::http::StatusCode::NOT_FOUND.into_response();
        }
        if method == "notifications/cancelled" {
            server
                .cancelled
                .lock()
                .unwrap()
                .push(message["params"]["requestId"].clone());
        }
        if method.starts_with("notifications/") {
            return axum::http::StatusCode::ACCEPTED.into_response();
        }
        let reply = |text: &str| {
            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {
                "content": [{"type": "text", "text": text}]
            }})
        };
        match message["params"]["name"].as_str() {
            Some("open_stream") => {
                // A named event that is not a message comes first, then the
                // answer; the stream then stays open for good.
                let events = format!(
                    "event: progress\ndata: {}\n\nevent: message\ndata: {}\n\n",
                    reply("not the answer"),
                    reply("answered")
                );
                let stream = futures::stream::once(async move {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(events))
                })
                .chain(futures::stream::pending());
                (
                    [(CONTENT_TYPE, "Text/Event-Stream; charset=utf-8")],
                    axum::body::Body::from_stream(stream),
                )
                    .into_response()
            }
            Some("hang") => futures::future::pending().await,
            _ => axum::Json(reply("echo")).into_response(),
        }
    }

    async fn http_server() -> (Arc<Server>, String, tokio::task::JoinHandle<()>) {
        let server = Arc::new(Server::default());
        let app = axum::Router::new()
            .route("/mcp", axum::routing::post(serve_mcp))
            .with_state(Arc::clone(&server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (server, url, task)
    }

    async fn connect(url: &str) -> Arc<dyn Upstream> {
        let (events, _) = broadcast::channel(16);
        connect_streamable(
            "remote",
            url,
            &BTreeMap::new(),
            None,
            &UpstreamLimits::default(),
            events,
        )
        .await
        .expect("connects")
        .upstream
    }

    async fn call(upstream: &dyn Upstream, tool: &str) -> Result<Value, UpstreamError> {
        upstream
            .request(
                "tools/call",
                serde_json::json!({"name": tool, "arguments": {}}),
                Duration::from_secs(30),
            )
            .await
    }

    /// Regression: an event-stream answer was read to the end of the stream
    /// before it was parsed, so a server that answered and kept the stream
    /// open (allowed by the spec) held every call until the 300 s deadline.
    #[tokio::test]
    async fn an_event_stream_left_open_returns_at_its_answer() {
        let (_server, url, task) = http_server().await;
        let upstream = connect(&url).await;
        let result = tokio::time::timeout(Duration::from_secs(5), call(&*upstream, "open_stream"))
            .await
            .expect("returns as soon as the answer arrives")
            .expect("answered");
        assert_eq!(result["content"][0]["text"], "answered");
        task.abort();
    }

    /// Regression: a server that forgot the session (a redeploy) answered
    /// 404 to every call until the daemon restarted. The client now starts a
    /// new session, as the spec requires, and sends the call again once.
    #[tokio::test]
    async fn a_forgotten_session_is_started_again_and_the_call_sent_again() {
        let (server, url, task) = http_server().await;
        let upstream = connect(&url).await;
        assert!(call(&*upstream, "echo").await.is_ok());

        server.sessions.lock().unwrap().clear();
        let result = call(&*upstream, "echo")
            .await
            .expect("retried on a new session");
        assert_eq!(result["content"][0]["text"], "echo");
        assert_eq!(server.inits.load(Ordering::SeqCst), 2);

        // Several calls that all hit the same stale session start one.
        server.sessions.lock().unwrap().clear();
        let calls = (0..4).map(|_| call(&*upstream, "echo"));
        for result in futures::future::join_all(calls).await {
            assert!(result.is_ok(), "{result:?}");
        }
        assert_eq!(server.inits.load(Ordering::SeqCst), 3);
        task.abort();
    }

    /// Regression (WP44 r1): a session restart cleared the stored id before
    /// it sent `initialize`, so a call dropped in between (a Stop, the
    /// deadline) left no id at all; later calls went out without one, were
    /// answered 404 and, having sent no id, were never restarted.
    #[tokio::test]
    async fn a_session_restart_dropped_half_way_is_restarted_by_the_next_call() {
        let (server, url, task) = http_server().await;
        let upstream = connect(&url).await;
        assert!(call(&*upstream, "echo").await.is_ok());

        server.sessions.lock().unwrap().clear();
        server.hang_init.store(true, Ordering::SeqCst);
        let dropped = upstream
            .request(
                "tools/call",
                serde_json::json!({"name": "echo", "arguments": {}}),
                Duration::from_millis(300),
            )
            .await;
        assert_eq!(dropped, Err(UpstreamError::Timeout));

        server.hang_init.store(false, Ordering::SeqCst);
        let result = call(&*upstream, "echo")
            .await
            .expect("the stale id is answered 404 and the session restarted");
        assert_eq!(result["content"][0]["text"], "echo");
        task.abort();
    }

    /// A call dropped before its answer (a Stop) tells the server.
    #[tokio::test]
    async fn a_dropped_call_is_cancelled_on_the_server() {
        let (server, url, task) = http_server().await;
        let upstream = connect(&url).await;
        let hanging = {
            let upstream = Arc::clone(&upstream);
            tokio::spawn(async move { call(&*upstream, "hang").await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        hanging.abort();
        let mut cancelled = Vec::new();
        for _ in 0..100 {
            cancelled = server.cancelled.lock().unwrap().clone();
            if !cancelled.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(cancelled.len(), 1, "{cancelled:?}");
        assert!(cancelled[0].is_i64());
        task.abort();
    }

    #[test]
    fn event_stream_content_types_match_in_any_case() {
        assert!(is_event_stream("text/event-stream"));
        assert!(is_event_stream("Text/Event-Stream; charset=utf-8"));
        assert!(!is_event_stream("application/json"));
        assert!(!is_event_stream("text/event-streamx"));
    }

    /// Regression (t3code #38249): every chunk rescanned the whole pending
    /// buffer, so one large result in small chunks cost quadratic time and
    /// held the reader (and every call behind it) for minutes.
    #[test]
    fn a_large_event_in_small_chunks_decodes_in_linear_time() {
        let payload = "x".repeat(8 * 1024 * 1024);
        let text = format!("event: message\ndata: {payload}\n\n");
        let mut decoder = SseDecoder::default();
        let started = std::time::Instant::now();
        let mut events = Vec::new();
        for chunk in text.as_bytes().chunks(1024) {
            events.extend(decoder.push(std::str::from_utf8(chunk).unwrap()));
        }
        let elapsed = started.elapsed();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.len(), payload.len());
        assert!(
            elapsed < Duration::from_secs(3),
            "8 MiB in 1 KiB chunks took {elapsed:?}"
        );
    }

    #[test]
    fn a_boundary_split_across_chunks_is_found() {
        for boundary in ["\n\n", "\r\n\r\n", "\r\r"] {
            let text = format!("data: one{boundary}data: two{boundary}");
            for split in 0..=text.len() {
                let mut decoder = SseDecoder::default();
                let mut events = decoder.push(&text[..split]);
                events.extend(decoder.push(&text[split..]));
                let data: Vec<_> = events.into_iter().map(|event| event.data).collect();
                assert_eq!(data, ["one", "two"], "{boundary:?} split at {split}");
                assert_eq!(decoder.pending(), "");
            }
            // One byte at a time.
            let mut decoder = SseDecoder::default();
            let mut events = Vec::new();
            for index in 0..text.len() {
                events.extend(decoder.push(&text[index..index + 1]));
            }
            assert_eq!(events.len(), 2, "{boundary:?} byte by byte");
        }
    }

    #[tokio::test]
    async fn an_upstream_body_past_the_limit_is_refused_or_truncated() {
        let app = axum::Router::new()
            .route("/big", axum::routing::get(|| async { "x".repeat(10_000) }))
            .route(
                "/stream",
                axum::routing::get(|| async {
                    let chunks = futures::stream::iter(
                        (0..100).map(|_| Ok::<_, std::io::Error>("y".repeat(1_000))),
                    );
                    axum::body::Body::from_stream(chunks)
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::new();
        let get = |path: &str| client.get(format!("http://{address}{path}")).send();
        // A declared length past the limit is refused before reading it.
        assert!(
            read_body(get("/big").await.unwrap(), 1_000, false)
                .await
                .is_err()
        );
        // A chunked body is refused as soon as it passes the limit.
        assert!(
            read_body(get("/stream").await.unwrap(), 5_000, false)
                .await
                .is_err()
        );
        let kept = read_body(get("/stream").await.unwrap(), 5_000, true)
            .await
            .unwrap();
        assert_eq!(kept.len(), 5_000);
        let whole = read_body(get("/big").await.unwrap(), 20_000, false)
            .await
            .unwrap();
        assert_eq!(whole.len(), 10_000);
        server.abort();
    }

    #[test]
    fn sse_decoder_survives_split_chunks() {
        let mut decoder = SseDecoder::default();
        assert!(decoder.push("event: endpoint\ndata: /mess").is_empty());
        let events = decoder.push("age\n\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("endpoint".into()),
                data: "/message".into(),
            }]
        );
    }

    #[test]
    fn sse_data_survives_a_utf8_character_split_across_chunks() {
        let text = "event: message\ndata: {\"text\":\"🚀日本\"}\n\n";
        let bytes = text.as_bytes();
        for split in 0..=bytes.len() {
            let mut stream = Utf8Stream::default();
            let mut decoder = SseDecoder::default();
            let mut events = decoder.push(&stream.push(&bytes[..split]));
            events.extend(decoder.push(&stream.push(&bytes[split..])));
            assert_eq!(events.len(), 1, "split at byte {split}");
            assert_eq!(
                events[0].data, "{\"text\":\"🚀日本\"}",
                "split at byte {split}"
            );
        }
    }

    #[test]
    fn the_reader_loop_decodes_a_character_split_across_chunks() {
        // Drive the reader's own chunks -> events step: reverting the loop to
        // per-chunk lossy decoding would leave two replacement characters here.
        let text = "event: message\ndata: {\"text\":\"🚀日本\"}\n\n";
        let bytes = text.as_bytes();
        let split = text.find('🚀').expect("the emoji") + 1;
        let mut chunks = SseChunks::default();
        let mut events = chunks.push(&bytes[..split]);
        events.extend(chunks.push(&bytes[split..]));
        assert_eq!(events.len(), 1, "one event across the split");
        assert_eq!(events[0].data, "{\"text\":\"🚀日本\"}");
    }

    #[test]
    fn utf8_stream_stays_linear_on_a_chunk_of_invalid_bytes() {
        let mut stream = Utf8Stream::default();
        let garbage = vec![0xFFu8; 512 * 1024];
        let text = stream.push(&garbage);
        assert_eq!(text.chars().count(), garbage.len());
        assert!(text.chars().all(|ch| ch == char::REPLACEMENT_CHARACTER));
        assert_eq!(stream.finish(), "", "nothing was left incomplete");
    }

    #[test]
    fn utf8_stream_finishes_a_truncated_character() {
        let mut stream = Utf8Stream::default();
        assert_eq!(stream.push(b"ok\xE2\x82"), "ok");
        assert_eq!(stream.finish(), "\u{FFFD}");
        assert_eq!(stream.finish(), "", "finish is idempotent");
    }

    #[test]
    fn sse_decoder_joins_multiline_data_and_ignores_comments() {
        let mut decoder = SseDecoder::default();
        let events = decoder.push(": keepalive\n\nevent: message\ndata: {\"a\":\ndata: 1}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("message"));
        assert_eq!(events[0].data, "{\"a\":\n1}");
    }

    #[test]
    fn endpoints_resolve_relative_to_the_stream_url() {
        assert_eq!(
            resolve_endpoint("http://127.0.0.1:9/sse", "/message?sessionId=x").unwrap(),
            "http://127.0.0.1:9/message?sessionId=x"
        );
        assert_eq!(
            resolve_endpoint("http://host/sse", "http://host:80/message").unwrap(),
            "http://host/message"
        );
        assert_eq!(
            resolve_endpoint("https://host/a/sse", "msg?s=1").unwrap(),
            "https://host/a/msg?s=1"
        );
    }

    #[test]
    fn an_endpoint_on_another_origin_is_refused() {
        for endpoint in [
            "https://other/message",
            "//other/message",
            "https://host:8443/message",
            "http://host/message",
        ] {
            let error = resolve_endpoint("https://host/sse", endpoint)
                .expect_err(&format!("{endpoint} must be refused"));
            assert!(
                error.to_string().contains("not the stream's origin"),
                "{error}"
            );
        }
    }

    /// A tiny server that records every header it receives.
    async fn recording_server(
        app: axum::Router,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (address, server)
    }

    fn secret_headers(value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("x-api-key".to_owned(), value.to_owned())])
    }

    #[tokio::test]
    async fn configured_headers_never_follow_a_redirect_to_another_origin() {
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let record = Arc::clone(&seen);
        let other = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
            let record = Arc::clone(&record);
            async move {
                if let Some(value) = headers.get("x-api-key") {
                    record
                        .lock()
                        .unwrap()
                        .push(value.to_str().unwrap().to_owned());
                }
                axum::http::StatusCode::NOT_FOUND
            }
        });
        let (other_address, other_server) = recording_server(other).await;
        let target = format!("http://{other_address}/mcp");
        let origin = axum::Router::new().fallback(move || {
            let target = target.clone();
            async move {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, target)],
                )
            }
        });
        let (origin_address, origin_server) = recording_server(origin).await;
        let secret = format!("key-{}", std::process::id());
        let (events, _) = broadcast::channel(4);
        let limits = UpstreamLimits::default();

        let error = connect_streamable(
            "redirecting",
            &format!("http://{origin_address}/mcp"),
            &secret_headers(&secret),
            None,
            &limits,
            events.clone(),
        )
        .await
        .err()
        .expect("a cross-origin redirect fails the connect");
        assert!(error.to_string().contains("redirected"), "{error}");
        assert!(
            error.to_string().contains(&other_address.to_string()),
            "{error}"
        );

        let error = connect_legacy_sse(
            "redirecting",
            &format!("http://{origin_address}/sse"),
            &secret_headers(&secret),
            None,
            &limits,
            events,
        )
        .await
        .err()
        .expect("a cross-origin redirect fails the SSE connect");
        assert!(error.to_string().contains("redirected"), "{error}");

        assert!(
            seen.lock().unwrap().is_empty(),
            "the other origin must never receive the configured header"
        );
        origin_server.abort();
        other_server.abort();
    }

    /// Only the host differs (`127.0.0.1` against `localhost`, one port, one
    /// server): the redirect is still another origin, so the configured
    /// header never reaches it.
    #[tokio::test]
    async fn configured_headers_never_follow_a_redirect_to_another_host() {
        use axum::response::IntoResponse as _;
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let record = Arc::clone(&seen);
        let port: Arc<std::sync::OnceLock<u16>> = Arc::default();
        let port_for_app = Arc::clone(&port);
        let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
            let record = Arc::clone(&record);
            let port = *port_for_app.get().expect("the port is known");
            async move {
                let host = headers
                    .get(axum::http::header::HOST)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                if host.starts_with("127.0.0.1") {
                    return (
                        axum::http::StatusCode::TEMPORARY_REDIRECT,
                        [(
                            axum::http::header::LOCATION,
                            format!("http://localhost:{port}/mcp"),
                        )],
                    )
                        .into_response();
                }
                if let Some(value) = headers.get("x-api-key") {
                    record
                        .lock()
                        .unwrap()
                        .push(value.to_str().unwrap().to_owned());
                }
                axum::http::StatusCode::NOT_FOUND.into_response()
            }
        });
        let (address, server) = recording_server(app).await;
        port.set(address.port()).unwrap();
        let secret = format!("key-{}", std::process::id());
        let (events, _) = broadcast::channel(4);
        let limits = UpstreamLimits::default();

        let error = connect_streamable(
            "rehosted",
            &format!("http://127.0.0.1:{}/mcp", address.port()),
            &secret_headers(&secret),
            None,
            &limits,
            events.clone(),
        )
        .await
        .err()
        .expect("a cross-host redirect fails the connect");
        assert!(error.to_string().contains("redirected"), "{error}");
        assert!(error.to_string().contains("localhost"), "{error}");

        let error = connect_legacy_sse(
            "rehosted",
            &format!("http://127.0.0.1:{}/sse", address.port()),
            &secret_headers(&secret),
            None,
            &limits,
            events,
        )
        .await
        .err()
        .expect("a cross-host redirect fails the SSE connect");
        assert!(error.to_string().contains("redirected"), "{error}");

        assert!(
            seen.lock().unwrap().is_empty(),
            "the other host must never receive the configured header"
        );
        server.abort();
    }

    /// A failed request names the server, never its URL: a token in the
    /// query string must not reach the error text.
    #[tokio::test]
    async fn a_failed_request_never_repeats_the_url() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let token = format!("tok-{}-secret", std::process::id());
        let (events, _) = broadcast::channel(4);
        let limits = UpstreamLimits::default();
        let url = format!("http://127.0.0.1:{port}/mcp?access_token={token}");

        let error = connect_streamable(
            "closed",
            &url,
            &BTreeMap::new(),
            None,
            &limits,
            events.clone(),
        )
        .await
        .err()
        .expect("nothing listens there");
        let text = error.to_string();
        assert!(text.contains("\"closed\""), "{text}");
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains("access_token"), "{text}");

        let error = connect_legacy_sse("closed", &url, &BTreeMap::new(), None, &limits, events)
            .await
            .err()
            .expect("nothing listens there");
        let text = error.to_string();
        assert!(text.contains("SSE connect failed"), "{text}");
        assert!(!text.contains(&token), "{text}");
    }

    #[tokio::test]
    async fn a_same_origin_redirect_is_still_followed() {
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let record = Arc::clone(&seen);
        let app = axum::Router::new()
            .route(
                "/old",
                axum::routing::post(|| async {
                    (
                        axum::http::StatusCode::PERMANENT_REDIRECT,
                        [(axum::http::header::LOCATION, "/new")],
                    )
                }),
            )
            .route(
                "/new",
                axum::routing::post(move |headers: axum::http::HeaderMap| {
                    let record = Arc::clone(&record);
                    async move {
                        if let Some(value) = headers.get("x-api-key") {
                            record
                                .lock()
                                .unwrap()
                                .push(value.to_str().unwrap().to_owned());
                        }
                        axum::http::StatusCode::IM_A_TEAPOT
                    }
                }),
            );
        let (address, server) = recording_server(app).await;
        let secret = format!("key-{}", std::process::id());
        let (events, _) = broadcast::channel(4);
        let error = connect_streamable(
            "moved",
            &format!("http://{address}/old"),
            &secret_headers(&secret),
            None,
            &UpstreamLimits::default(),
            events,
        )
        .await
        .err()
        .expect("the fixture never answers MCP");
        assert!(error.to_string().contains("418"), "{error}");
        assert_eq!(*seen.lock().unwrap(), vec![secret]);
        server.abort();
    }

    #[tokio::test]
    async fn dropping_a_legacy_handshake_ends_its_reader() {
        let app = axum::Router::new().route(
            "/sse",
            axum::routing::get(|| async {
                let chunks =
                    futures::stream::once(async { Ok::<_, std::io::Error>(": waiting\n\n") })
                        .chain(futures::stream::pending());
                (
                    [(CONTENT_TYPE, "text/event-stream")],
                    axum::body::Body::from_stream(chunks),
                )
            }),
        );
        let (address, server) = recording_server(app).await;
        let (events, mut rx) = broadcast::channel(4);
        let limits = UpstreamLimits {
            request_timeout: Duration::from_millis(500),
            ..Default::default()
        };
        let error = connect_legacy_sse(
            "slow",
            &format!("http://{address}/sse"),
            &BTreeMap::new(),
            None,
            &limits,
            events,
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(error, UpstreamError::Timeout));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv()).await,
            Ok(Err(broadcast::error::RecvError::Closed))
        ));
        server.abort();
    }

    #[tokio::test]
    async fn a_legacy_endpoint_on_another_origin_fails_the_connect() {
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let record = Arc::clone(&seen);
        let other = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
            let record = Arc::clone(&record);
            async move {
                if let Some(value) = headers.get("x-api-key") {
                    record
                        .lock()
                        .unwrap()
                        .push(value.to_str().unwrap().to_owned());
                }
                axum::http::StatusCode::ACCEPTED
            }
        });
        let (other_address, other_server) = recording_server(other).await;
        let event = format!("event: endpoint\ndata: http://{other_address}/message\n\n");
        let origin = axum::Router::new().route(
            "/sse",
            axum::routing::get(move || {
                let event = event.clone();
                async move {
                    let chunks =
                        futures::stream::once(async move { Ok::<_, std::io::Error>(event) })
                            .chain(futures::stream::pending());
                    (
                        [(CONTENT_TYPE, "text/event-stream")],
                        axum::body::Body::from_stream(chunks),
                    )
                }
            }),
        );
        let (origin_address, origin_server) = recording_server(origin).await;
        let secret = format!("key-{}", std::process::id());
        let (events, _) = broadcast::channel(4);
        let error = connect_legacy_sse(
            "legacy",
            &format!("http://{origin_address}/sse"),
            &secret_headers(&secret),
            None,
            &UpstreamLimits::default(),
            events,
        )
        .await
        .err()
        .expect("an endpoint on another origin fails the connect");
        assert!(
            error.to_string().contains("not the stream's origin"),
            "{error}"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "the other origin must never receive the configured header"
        );
        origin_server.abort();
        other_server.abort();
    }
}
