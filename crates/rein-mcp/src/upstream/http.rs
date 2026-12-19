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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::task::JoinHandle;

use super::{
    ConnectedUpstream, MAX_MESSAGE_BYTES, Upstream, UpstreamError, UpstreamEvent, UpstreamLimits,
    discover, initialize_params,
};
use crate::jsonrpc::{self, Incoming};
use crate::types::ServerCapabilities;

const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
const ACCEPT_VALUE: &str = "application/json, text/event-stream";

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
fn same_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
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
///
/// Every request carries the server's configured headers, and reqwest strips
/// only `Authorization`, `Cookie` and their proxy kin on a cross-host
/// redirect: an `X-API-Key` would follow a redirect anywhere. So a redirect is
/// followed only while it stays on the origin it came from; any other redirect
/// stops, and [`refuse_redirect`] turns the 3xx into a clear error.
fn http_client() -> Result<reqwest::Client, UpstreamError> {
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
    reqwest::Client::builder()
        .redirect(policy)
        .build()
        .map_err(|error| {
            UpstreamError::Transport(format!("could not build an HTTP client: {error}"))
        })
}

/// A reqwest error for a message, without its URL: reqwest's `Display` appends
/// ` for url (<full url>)`, which would repeat a token kept in a configured
/// URL's query. The error's causes (a refused connection, a DNS failure)
/// follow, since they say what actually went wrong.
fn describe(error: reqwest::Error) -> String {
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
}

impl SseDecoder {
    /// Adds bytes and returns every event completed by them.
    pub fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        while let Some((index, width)) = event_boundary(&self.buffer) {
            let block = self.buffer[..index].to_owned();
            self.buffer.drain(..index + width);
            if let Some(event) = parse_block(&block) {
                events.push(event);
            }
        }
        events
    }

    /// Bytes not yet part of a complete event.
    pub fn pending(&self) -> &str {
        &self.buffer
    }
}

fn event_boundary(buffer: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for (needle, width) in [("\r\n\r\n", 4usize), ("\n\n", 2usize), ("\r\r", 2usize)] {
        if let Some(index) = buffer.find(needle) {
            best = Some(match best {
                Some((current, _)) if current <= index => (current, best.unwrap().1),
                _ => (index, width),
            });
        }
    }
    best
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
    name: String,
    url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    session_id: Mutex<Option<String>>,
    protocol_version: String,
    next_id: AtomicI64,
    server_info: std::sync::OnceLock<Option<String>>,
    capabilities: std::sync::OnceLock<ServerCapabilities>,
    instructions: std::sync::OnceLock<Option<String>>,
}

impl StreamableHttpUpstream {
    async fn post(&self, body: &Value) -> Result<reqwest::Response, UpstreamError> {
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
        if let Some(session) = self.session_id.lock().await.as_ref() {
            request = request.header(SESSION_HEADER, session);
        }
        let response = request.send().await.map_err(|error| {
            UpstreamError::Transport(format!(
                "HTTP request to \"{}\" failed: {}",
                self.name,
                describe(error)
            ))
        })?;
        refuse_redirect(&self.name, &response)?;
        if let Some(session) = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
        {
            *self.session_id.lock().await = Some(session.to_owned());
        }
        Ok(response)
    }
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
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = jsonrpc::request(id, method, params);
        let response = tokio::time::timeout(timeout, self.post(&body))
            .await
            .map_err(|_| UpstreamError::Timeout)??;
        parse_http_response(response, id, timeout).await
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        let response = self.post(&jsonrpc::notification(method, params)).await?;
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
            let _ = request.send().await;
        }
    }
}

async fn parse_http_response(
    response: reqwest::Response,
    id: i64,
    timeout: Duration,
) -> Result<Value, UpstreamError> {
    let status = response.status();
    if !status.is_success() {
        let body = read_body(response, 4 * 1024, true)
            .await
            .unwrap_or_default();
        return Err(UpstreamError::Transport(format!(
            "the upstream answered HTTP {status}: {}",
            body.chars().take(512).collect::<String>()
        )));
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if content_type.contains("text/event-stream") {
        let text = tokio::time::timeout(timeout, read_body(response, MAX_MESSAGE_BYTES, false))
            .await
            .map_err(|_| UpstreamError::Timeout)??;
        let mut decoder = SseDecoder::default();
        for event in decoder.push(&text) {
            let value: Value = match serde_json::from_str(&event.data) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if let Some(outcome) = response_outcome(value, id) {
                return outcome;
            }
        }
        return Err(UpstreamError::Protocol(format!(
            "the event stream ended without a response for request {id}"
        )));
    }
    let text = tokio::time::timeout(timeout, read_body(response, MAX_MESSAGE_BYTES, false))
        .await
        .map_err(|_| UpstreamError::Timeout)??;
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
    limits: &UpstreamLimits,
    _events: broadcast::Sender<UpstreamEvent>,
) -> Result<ConnectedUpstream, UpstreamError> {
    let client = http_client()?;
    let upstream = Arc::new(StreamableHttpUpstream {
        name: name.to_owned(),
        url: url.to_owned(),
        headers: headers.clone(),
        client,
        session_id: Mutex::new(None),
        protocol_version: crate::LATEST_PROTOCOL_VERSION.to_owned(),
        next_id: AtomicI64::new(1),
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
    name: String,
    post_url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    pending: Pending,
    next_id: AtomicI64,
    closed: AtomicBool,
    reader: Mutex<Option<JoinHandle<()>>>,
    server_info: std::sync::OnceLock<Option<String>>,
    capabilities: std::sync::OnceLock<ServerCapabilities>,
    instructions: std::sync::OnceLock<Option<String>>,
}

impl LegacySseUpstream {
    async fn post(&self, body: &Value) -> Result<(), UpstreamError> {
        let mut request = self
            .client
            .post(&self.post_url)
            .header(CONTENT_TYPE, "application/json")
            .json(body);
        for (key, value) in &self.headers {
            request = request.header(key, value);
        }
        let response = request.send().await.map_err(|error| {
            UpstreamError::Transport(format!(
                "HTTP request to \"{}\" failed: {}",
                self.name,
                describe(error)
            ))
        })?;
        refuse_redirect(&self.name, &response)?;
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
        if let Err(error) = self.post(&jsonrpc::request(id, method, params)).await {
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(UpstreamError::Transport(format!(
                "\"{}\" closed before answering",
                self.name
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(UpstreamError::Timeout)
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        self.post(&jsonrpc::notification(method, params)).await
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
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
    limits: &UpstreamLimits,
    events: broadcast::Sender<UpstreamEvent>,
) -> Result<ConnectedUpstream, UpstreamError> {
    let client = http_client()?;
    let mut request = client.get(url).header(ACCEPT, "text/event-stream");
    for (key, value) in headers {
        request = request.header(key, value);
    }
    let response = tokio::time::timeout(limits.request_timeout, request.send())
        .await
        .map_err(|_| UpstreamError::Timeout)?
        .map_err(|error| {
            UpstreamError::Transport(format!("SSE connect failed: {}", describe(error)))
        })?;
    refuse_redirect(name, &response)?;
    if !response.status().is_success() {
        return Err(UpstreamError::Transport(format!(
            "the SSE endpoint answered HTTP {}",
            response.status()
        )));
    }

    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let (endpoint_tx, endpoint_rx) = oneshot::channel();
    let reader = tokio::spawn(read_sse_stream(
        response,
        Arc::clone(&pending),
        url.to_owned(),
        name.to_owned(),
        events,
        endpoint_tx,
    ));
    let post_url = tokio::time::timeout(limits.request_timeout, endpoint_rx)
        .await
        .map_err(|_| UpstreamError::Timeout)?
        .map_err(|_| {
            UpstreamError::Protocol("the SSE stream closed before its endpoint event".into())
        })??;

    let upstream = Arc::new(LegacySseUpstream {
        name: name.to_owned(),
        post_url,
        headers: headers.clone(),
        client,
        pending,
        next_id: AtomicI64::new(1),
        closed: AtomicBool::new(false),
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
async fn read_body(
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
            if event.event.as_deref() == Some("endpoint") || endpoint_tx.is_some() {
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

        let error = connect_streamable("closed", &url, &BTreeMap::new(), &limits, events.clone())
            .await
            .err()
            .expect("nothing listens there");
        let text = error.to_string();
        assert!(text.contains("\"closed\""), "{text}");
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains("access_token"), "{text}");

        let error = connect_legacy_sse("closed", &url, &BTreeMap::new(), &limits, events)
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
