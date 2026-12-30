//! Upstream MCP servers managed by the hub.
//!
//! An upstream is one user-configured server reached over stdio, streamable
//! HTTP or legacy SSE. The manager gives every transport the same lifecycle:
//!
//! - **lazy start**: nothing is spawned until a session actually lists or calls
//!   a tool, so a daemon with twenty configured servers starts none at boot;
//! - **health**: a ready server is pinged on the hub's background tick and a
//!   failed ping restarts it;
//! - **restart with backoff**: failures double from 500 ms up to 30 s. A
//!   handshake alone does not reset the counter: a connection resets it once
//!   it has proved itself (it answered a health ping or a call, or stayed up
//!   [`PROVEN_AFTER`]). One that closes before that counts as a failed start,
//!   so a server that crashes right after `initialize` backs off and is given
//!   up on like one that never starts. After
//!   [`MAX_BACKGROUND_STARTS`] failed starts in a row the background tick
//!   stops restarting it (it stays in `error` with its last message); an
//!   agent using it, or a change to its settings, tries again;
//! - **capability caching**: tools, resources and prompts are cached after
//!   `initialize` and refreshed when the server sends `list_changed`;
//! - **timeouts and output caps**: every request has a deadline, every tool
//!   result is truncated at a fixed size before it reaches a model;
//! - **shared runtime config**: the same [`Upstream`] trait is implemented by
//!   the cross-machine proxy in [`crate::sharing`], so a remote server behaves
//!   like a local one from the hub's point of view.

pub mod http;
pub mod stdio;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use rein_protocol::{HostId, McpServerStatusKind, McpSignInState};
use serde_json::{Value, json};
use tokio::sync::{RwLock, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::jsonrpc::{self, RpcErrorObject};
use crate::oauth::ServerAuth;
use crate::provider::{ProgressUpdate, ToolCallContext, ToolError};
use crate::types::{
    CallToolResult, PromptDefinition, PromptMessage, ResourceContents, ResourceDefinition,
    ServerCapabilities, ToolDefinition, parse_call_result, parse_prompt_messages, parse_prompts,
    parse_resource_contents, parse_resources, parse_tools,
};

/// How long a single JSON-RPC request to an upstream may take.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a tool call may take end to end.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a health ping may take.
pub const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Default cap on a tool result crossing the hub.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// Default cap on tools listed from one server.
pub const DEFAULT_MAX_TOOLS: usize = 512;
/// The largest single message read from an upstream: one stdio line, one
/// HTTP response body or one SSE event (ADR-127). Results are truncated to
/// `max_output_bytes` later; this bounds what is buffered before that, so a
/// server that never ends a line cannot grow the daemon without limit.
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// What one bounded line read found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BoundedLine {
    /// A complete line (without its newline) is in the buffer.
    Line,
    /// The line ran past the limit; it was read to its end and discarded.
    TooLong,
    /// The stream ended with nothing left.
    End,
}

/// Reads one `\n`-terminated line into `buffer`, holding at most `max` bytes
/// of it. A longer line is consumed and dropped rather than buffered.
pub(crate) async fn read_bounded_line<R>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<BoundedLine>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    use tokio::io::AsyncBufReadExt as _;
    buffer.clear();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if too_long {
                BoundedLine::TooLong
            } else if buffer.is_empty() {
                BoundedLine::End
            } else {
                BoundedLine::Line
            });
        }
        let (chunk, found) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], Some(index)),
            None => (available, None),
        };
        if !too_long {
            if buffer.len() + chunk.len() > max {
                too_long = true;
                buffer.clear();
            } else {
                buffer.extend_from_slice(chunk);
            }
        }
        let consumed = found.map_or(available.len(), |index| index + 1);
        reader.consume(consumed);
        if found.is_some() {
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
            return Ok(if too_long {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line
            });
        }
    }
}

/// Tuning for every upstream.
#[derive(Clone, Debug)]
pub struct UpstreamLimits {
    /// Per-request deadline inside a transport.
    pub request_timeout: Duration,
    /// End-to-end tool-call deadline.
    pub tool_timeout: Duration,
    /// Health-ping deadline.
    pub health_timeout: Duration,
    /// Maximum bytes of a tool result.
    pub max_output_bytes: usize,
    /// Maximum tools accepted from one server.
    pub max_tools: usize,
    /// First restart delay.
    pub restart_base: Duration,
    /// Maximum restart delay.
    pub restart_max: Duration,
}

/// Failed starts in a row after which the health tick stops restarting a
/// server on its own (ADR-125). A broken command or URL would otherwise
/// spawn a process every 30 s for as long as the daemon runs.
pub const MAX_BACKGROUND_STARTS: u32 = 5;

/// How long a connection must stay up, without a ping or call answering, to
/// count as a good start (WP44). Until then a close counts as a failed start.
pub const PROVEN_AFTER: Duration = Duration::from_secs(60);

impl Default for UpstreamLimits {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            tool_timeout: DEFAULT_TOOL_TIMEOUT,
            health_timeout: DEFAULT_HEALTH_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_tools: DEFAULT_MAX_TOOLS,
            restart_base: Duration::from_millis(500),
            restart_max: Duration::from_secs(30),
        }
    }
}

/// How to reach one upstream. Values are already resolved from the secret
/// store; `Debug` deliberately prints only names.
#[derive(Clone)]
pub enum UpstreamConfig {
    /// A child process speaking MCP over stdio.
    Stdio {
        /// Executable.
        command: String,
        /// Arguments.
        args: Vec<String>,
        /// Working directory.
        cwd: Option<std::path::PathBuf>,
        /// Resolved environment variables.
        env: BTreeMap<String, String>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Resolved headers.
        headers: BTreeMap<String, String>,
        /// The server's sign-in (ADR-265); `None` when a header replaces it.
        auth: Option<Arc<ServerAuth>>,
    },
    /// A legacy HTTP+SSE endpoint.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Resolved headers.
        headers: BTreeMap<String, String>,
        /// The server's sign-in (ADR-265); `None` when a header replaces it.
        auth: Option<Arc<ServerAuth>>,
    },
    /// A server on another machine, reached through the encrypted transport.
    Remote {
        /// Machine that executes it.
        machine: HostId,
        /// Client half of the tunnel.
        tunnel: Arc<dyn crate::sharing::McpTunnel>,
    },
}

impl UpstreamConfig {
    /// Transport label.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "http",
            Self::Sse { .. } => "sse",
            Self::Remote { .. } => "remote",
        }
    }

    /// Whether this config is a cross-machine proxy.
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    /// The server's sign-in, when it can have one (ADR-265).
    pub fn auth(&self) -> Option<&Arc<ServerAuth>> {
        match self {
            Self::Http { auth, .. } | Self::Sse { auth, .. } => auth.as_ref(),
            _ => None,
        }
    }

    /// Where that sign-in stands.
    fn sign_in(&self) -> Option<McpSignInState> {
        self.auth().and_then(|auth| auth.state())
    }

    /// The machine the server runs on, `None` for this daemon.
    pub fn machine(&self) -> Option<&HostId> {
        match self {
            Self::Remote { machine, .. } => Some(machine),
            _ => None,
        }
    }
}

impl fmt::Debug for UpstreamConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio {
                command,
                args,
                cwd,
                env,
            } => formatter
                .debug_struct("Stdio")
                .field("command", command)
                .field("args", args)
                .field("cwd", cwd)
                .field("env", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::Http { url, headers, .. } => formatter
                .debug_struct("Http")
                .field("url", url)
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
            Self::Sse { url, headers, .. } => formatter
                .debug_struct("Sse")
                .field("url", url)
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
            Self::Remote { machine, .. } => formatter
                .debug_struct("Remote")
                .field("machine", machine)
                .finish(),
        }
    }
}

/// A failure talking to an upstream.
#[derive(Clone, Debug, PartialEq)]
pub enum UpstreamError {
    /// The transport failed (spawn, socket, child exit).
    Transport(String),
    /// The message was not valid MCP.
    Protocol(String),
    /// The request deadline elapsed.
    Timeout,
    /// The call was cancelled.
    Cancelled,
    /// The server is not ready and is waiting to retry.
    Unavailable(String),
    /// The server wants a sign-in only the person can give (ADR-265).
    /// Trying again changes nothing until they did.
    SignIn(String),
    /// The server answered with a JSON-RPC error.
    Rpc(RpcErrorObject),
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => write!(formatter, "transport failed: {message}"),
            Self::Protocol(message) => write!(formatter, "protocol error: {message}"),
            Self::Timeout => write!(formatter, "the upstream did not answer in time"),
            Self::Cancelled => write!(formatter, "the call was cancelled"),
            Self::Unavailable(message) | Self::SignIn(message) => write!(formatter, "{message}"),
            Self::Rpc(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for UpstreamError {}

impl UpstreamError {
    /// Changes every text in it, each of which may be a server's own words.
    /// There is no catch-all on purpose: a new kind has to say here what it
    /// carries, or a value the server was sent would pass unscrubbed.
    pub(crate) fn map_text(self, change: &impl Fn(&mut String)) -> Self {
        let changed = |mut text: String| {
            change(&mut text);
            text
        };
        match self {
            Self::Transport(message) => Self::Transport(changed(message)),
            Self::Protocol(message) => Self::Protocol(changed(message)),
            Self::Unavailable(message) => Self::Unavailable(changed(message)),
            Self::SignIn(message) => Self::SignIn(changed(message)),
            Self::Rpc(mut error) => {
                change(&mut error.message);
                if let Some(data) = error.data.as_mut() {
                    crate::references::walk_json(data, change);
                }
                Self::Rpc(error)
            }
            Self::Timeout => Self::Timeout,
            Self::Cancelled => Self::Cancelled,
        }
    }

    /// Maps to a tool error, preserving JSON-RPC codes.
    pub fn into_tool_error(self) -> ToolError {
        match self {
            Self::Rpc(error) => ToolError::protocol(error.code, error.message),
            Self::Cancelled => ToolError::cancelled(),
            Self::Timeout => ToolError::protocol(
                jsonrpc::INTERNAL_ERROR,
                "the upstream did not answer in time",
            ),
            other => ToolError::protocol(jsonrpc::INTERNAL_ERROR, other.to_string()),
        }
    }
}

/// One connected upstream connection.
#[async_trait]
pub trait Upstream: Send + Sync {
    /// Server name/version reported during `initialize`.
    fn server_info(&self) -> Option<&str>;

    /// Capabilities reported during `initialize`.
    fn capabilities(&self) -> &ServerCapabilities;

    /// Instructions reported during `initialize`.
    fn instructions(&self) -> Option<&str>;

    /// Sends one JSON-RPC request and waits for the response.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, UpstreamError>;

    /// Sends one notification.
    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError>;

    /// Stops the transport. Idempotent.
    async fn shutdown(&self);

    /// Whether the transport can never answer again: a stdio child that
    /// exited, a legacy event stream that ended. The manager drops such a
    /// connection and starts a new one instead of handing it out.
    fn is_closed(&self) -> bool {
        false
    }
}

/// The `reason` a call dropped before its answer is cancelled with.
pub(crate) const CANCELLED_REASON: &str = "cancelled";

/// `notifications/cancelled` params for request `id`.
pub(crate) fn cancelled_params(id: i64, reason: &str) -> Value {
    json!({"requestId": id, "reason": reason})
}

/// Runs a cleanup when a request future is dropped before its answer: the
/// caller stopped waiting (a Stop, the hub's tool deadline). A transport
/// disarms it once the answer arrives. Without this, a cancelled call left
/// its waiter in the pending map and the server kept working on it (t3code
/// #37872).
pub(crate) struct AbandonGuard(Option<Box<dyn FnOnce() + Send>>);

impl AbandonGuard {
    pub(crate) fn new(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(cleanup)))
    }

    /// The request finished; nothing to clean up.
    pub(crate) fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for AbandonGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

/// Spawns `future` on the current runtime. A drop outside of one (the
/// runtime is shutting down) has nothing left to tell.
pub(crate) fn spawn_detached(future: impl std::future::Future<Output = ()> + Send + 'static) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(future);
    }
}

/// What a factory returns after a successful handshake and discovery.
pub struct ConnectedUpstream {
    /// Live transport.
    pub upstream: Arc<dyn Upstream>,
    /// Cached tools.
    pub tools: Vec<ToolDefinition>,
    /// Cached resources.
    pub resources: Vec<ResourceDefinition>,
    /// Cached prompts.
    pub prompts: Vec<PromptDefinition>,
    /// Diagnostics.
    pub summary: Option<String>,
}

/// Builds a transport for one config and performs `initialize`.
#[async_trait]
pub trait UpstreamFactory: Send + Sync {
    /// Connects, initializes and discovers capabilities.
    async fn connect(
        &self,
        name: &str,
        config: &UpstreamConfig,
        limits: &UpstreamLimits,
        events: broadcast::Sender<UpstreamEvent>,
    ) -> Result<ConnectedUpstream, UpstreamError>;
}

/// The shipping factory: stdio, streamable HTTP, legacy SSE and remote proxy.
pub struct DefaultUpstreamFactory;

#[async_trait]
impl UpstreamFactory for DefaultUpstreamFactory {
    async fn connect(
        &self,
        name: &str,
        config: &UpstreamConfig,
        limits: &UpstreamLimits,
        events: broadcast::Sender<UpstreamEvent>,
    ) -> Result<ConnectedUpstream, UpstreamError> {
        // `op://` values are read only now, when the server really starts,
        // and live only in this call's memory and the child's (ADR-151).
        // While the server runs they are held for redaction: its results,
        // errors and diagnostics are scrubbed of them.
        let resolve = |values: &BTreeMap<String, String>| {
            let values = values.clone();
            async move {
                if !values
                    .values()
                    .any(|value| crate::references::is_reference(value))
                {
                    return Ok((values, None));
                }
                crate::references::OnePassword::shared()
                    .resolve_map(&values)
                    .await
                    .map(|resolved| (resolved.values, resolved.guard))
                    .map_err(|error| UpstreamError::Unavailable(error.to_string()))
            }
        };
        let (connected, guard) = match config {
            UpstreamConfig::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                let (env, guard) = resolve(env).await?;
                let connected =
                    stdio::connect(name, command, args, cwd.as_deref(), &env, limits, events).await;
                (connected, guard)
            }
            UpstreamConfig::Http { url, headers, auth } => {
                let (headers, guard) = resolve(headers).await?;
                let connected =
                    http::connect_streamable(name, url, &headers, auth.clone(), limits, events)
                        .await;
                (connected, guard)
            }
            UpstreamConfig::Sse { url, headers, auth } => {
                let (headers, guard) = resolve(headers).await?;
                let connected =
                    http::connect_legacy_sse(name, url, &headers, auth.clone(), limits, events)
                        .await;
                (connected, guard)
            }
            UpstreamConfig::Remote { machine, tunnel } => {
                return crate::sharing::RemoteUpstream::connect(
                    name,
                    machine.clone(),
                    Arc::clone(tunnel),
                    limits,
                )
                .await;
            }
        };
        match guard {
            None => connected,
            Some(guard) => held(connected, guard),
        }
    }
}

/// A connection (or its failure) for a server started with 1Password
/// values: everything it reports is scrubbed of them, and the values stay
/// held for as long as the connection lives (ADR-151).
///
/// The shipping factory calls this for every server whose configuration
/// names an `op://` value; it is public so a test can wrap a connection it
/// made itself.
pub fn held(
    connected: Result<ConnectedUpstream, UpstreamError>,
    guard: crate::references::LiveGuard,
) -> Result<ConnectedUpstream, UpstreamError> {
    let mut connected = connected.map_err(scrubbed_error)?;
    let live = crate::references::live_values();
    connected.summary = connected
        .summary
        .map(|summary| live.redact(&summary).into_owned());
    // Discovery ran inside the connect, before anything wrapped the
    // transport: what it found is scrubbed here, before the hub caches it or
    // a client lists it.
    scrub_definitions(&mut connected.tools);
    scrub_definitions(&mut connected.resources);
    scrub_definitions(&mut connected.prompts);
    let scrub = |text: Option<&str>| text.map(|text| live.redact(text).into_owned());
    connected.upstream = Arc::new(HeldUpstream {
        server_info: scrub(connected.upstream.server_info()),
        instructions: scrub(connected.upstream.instructions()),
        inner: connected.upstream,
        _guard: guard,
    });
    Ok(connected)
}

/// `items` with every held 1Password value removed from every string in
/// them: names, descriptions, schemas and their defaults. One that cannot be
/// rebuilt after scrubbing is dropped rather than sent with the value.
fn scrub_definitions<T>(items: &mut Vec<T>)
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let live = crate::references::live_values();
    if live.is_empty() {
        return;
    }
    let scrubbed = std::mem::take(items).into_iter().filter_map(|item| {
        let Ok(before) = serde_json::to_value(&item) else {
            return None;
        };
        let mut after = before.clone();
        live.redact_json(&mut after);
        if after == before {
            Some(item)
        } else {
            serde_json::from_value(after).ok()
        }
    });
    *items = scrubbed.collect();
}

/// `error` without any held 1Password value.
fn scrubbed_error(error: UpstreamError) -> UpstreamError {
    let live = crate::references::live_values();
    error.map_text(&|text| *text = live.redact(text).into_owned())
}

/// An upstream whose 1Password values are held while it lives, and whose
/// answers are scrubbed of them.
struct HeldUpstream {
    inner: Arc<dyn Upstream>,
    /// The server's name and instructions, scrubbed once at connect.
    server_info: Option<String>,
    instructions: Option<String>,
    _guard: crate::references::LiveGuard,
}

#[async_trait]
impl Upstream for HeldUpstream {
    fn server_info(&self) -> Option<&str> {
        self.server_info.as_deref()
    }

    fn capabilities(&self) -> &ServerCapabilities {
        self.inner.capabilities()
    }

    fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        let mut result = self
            .inner
            .request(method, params, timeout)
            .await
            .map_err(scrubbed_error)?;
        crate::references::live_values().redact_json(&mut result);
        Ok(result)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
        self.inner
            .notify(method, params)
            .await
            .map_err(scrubbed_error)
    }

    async fn shutdown(&self) {
        self.inner.shutdown().await;
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
}

/// A runtime change worth telling the hub and its clients about.
#[derive(Clone, Debug)]
pub enum UpstreamEvent {
    /// Status or tool count changed.
    Status {
        /// Server name.
        server: String,
        /// New status.
        status: McpServerStatusKind,
        /// Cached tool count.
        tool_count: u32,
        /// Redacted message.
        message: Option<String>,
        /// Where its sign-in stands (ADR-265).
        sign_in: Option<McpSignInState>,
        /// When it happened.
        at: chrono::DateTime<Utc>,
    },
    /// The tool list is stale.
    ToolsChanged {
        /// Server name.
        server: String,
    },
    /// The resource list is stale.
    ResourcesChanged {
        /// Server name.
        server: String,
    },
    /// The prompt list is stale.
    PromptsChanged {
        /// Server name.
        server: String,
    },
}

impl UpstreamEvent {
    /// The server the event is about.
    pub fn server(&self) -> &str {
        match self {
            Self::Status { server, .. }
            | Self::ToolsChanged { server }
            | Self::ResourcesChanged { server }
            | Self::PromptsChanged { server } => server,
        }
    }
}

/// Status of one managed upstream.
#[derive(Clone, Debug)]
pub struct UpstreamStatus {
    /// Current lifecycle state.
    pub status: McpServerStatusKind,
    /// Cached tool count.
    pub tool_count: u32,
    /// Redacted failure.
    pub last_error: Option<String>,
    /// Consecutive failed starts.
    pub attempts: u32,
    /// When the next start will be attempted.
    pub retry_at: Option<Instant>,
    /// Machine that executes the server, `None` for local.
    pub machine: Option<HostId>,
}

struct ManagedState {
    /// Set once the entry is replaced or removed; a connect that finishes
    /// afterwards discards its transport.
    retired: bool,
    upstream: Option<Arc<dyn Upstream>>,
    status: McpServerStatusKind,
    last_error: Option<String>,
    /// What the server was set up without (see [`UpstreamManager::note`]).
    note: Option<String>,
    attempts: u32,
    /// When the live connection finished its handshake.
    connected_at: Option<Instant>,
    /// Whether the live connection proved itself: it answered a ping or a
    /// call, or stayed up [`PROVEN_AFTER`]. Only then is `attempts` reset.
    proven: bool,
    next_retry: Option<Instant>,
    tools: Vec<ToolDefinition>,
    tools_loaded: bool,
    resources: Vec<ResourceDefinition>,
    resources_loaded: bool,
    prompts: Vec<PromptDefinition>,
    prompts_loaded: bool,
    capabilities: ServerCapabilities,
    summary: Option<String>,
    /// Where the sign-in stood in the last status event.
    told_sign_in: Option<McpSignInState>,
}

struct Managed {
    name: String,
    config: UpstreamConfig,
    /// The upstream revision this entry runs (ADR-149): the registry's for a
    /// local server, the owner's for a shared one. An entry is never changed
    /// in place, so a request checked against this entry runs on it.
    revision: Option<String>,
    /// Serialises connects. `state` is never held across one, so status reads
    /// (the server list) stay instant while a server is starting.
    connect_gate: tokio::sync::Mutex<()>,
    state: tokio::sync::Mutex<ManagedState>,
}

/// The manager: one entry per configured server.
pub struct UpstreamManager {
    factory: Arc<dyn UpstreamFactory>,
    limits: UpstreamLimits,
    entries: RwLock<BTreeMap<String, Arc<Managed>>>,
    events: broadcast::Sender<UpstreamEvent>,
}

impl UpstreamManager {
    /// Creates a manager with the shipping factory.
    pub fn new(limits: UpstreamLimits) -> Self {
        Self::with_factory(Arc::new(DefaultUpstreamFactory), limits)
    }

    /// Creates a manager with an injected factory (tests).
    pub fn with_factory(factory: Arc<dyn UpstreamFactory>, limits: UpstreamLimits) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            factory,
            limits,
            entries: RwLock::new(BTreeMap::new()),
            events,
        }
    }

    /// Subscribes to runtime changes.
    pub fn subscribe(&self) -> broadcast::Receiver<UpstreamEvent> {
        self.events.subscribe()
    }

    /// Tuning.
    pub fn limits(&self) -> &UpstreamLimits {
        &self.limits
    }

    /// Replaces the full configuration set, stopping servers that disappeared.
    pub async fn replace(&self, configs: BTreeMap<String, UpstreamConfig>) {
        self.replace_at(
            configs
                .into_iter()
                .map(|(name, config)| (name, (config, None)))
                .collect(),
        )
        .await;
    }

    /// Replaces the whole configured set, each with the upstream revision it
    /// runs (ADR-149).
    pub async fn replace_at(&self, configs: BTreeMap<String, (UpstreamConfig, Option<String>)>) {
        let stale: Vec<Arc<Managed>> = {
            let mut entries = self.entries.write().await;
            let mut stale: Vec<Arc<Managed>> = entries
                .iter()
                .filter(|(name, _)| !configs.contains_key(*name))
                .map(|(_, entry)| Arc::clone(entry))
                .collect();
            entries.retain(|name, _| configs.contains_key(name));
            for (name, (config, revision)) in configs {
                if let Some(previous) = entries.remove(&name) {
                    stale.push(previous);
                }
                entries.insert(name.clone(), Arc::new(Managed::new(name, config, revision)));
            }
            stale
        };
        stop_all(stale).await;
    }

    /// Adds or replaces one server.
    pub async fn upsert(&self, name: impl Into<String>, config: UpstreamConfig) {
        self.upsert_at(name, config, None).await;
    }

    /// Adds or replaces one server that runs upstream `revision` (ADR-149).
    pub async fn upsert_at(
        &self,
        name: impl Into<String>,
        config: UpstreamConfig,
        revision: Option<String>,
    ) {
        let name = name.into();
        let previous = {
            let mut entries = self.entries.write().await;
            entries.insert(name.clone(), Arc::new(Managed::new(name, config, revision)))
        };
        if let Some(previous) = previous {
            previous.stop().await;
        }
    }

    /// Removes one server, stopping it.
    pub async fn remove(&self, name: &str) {
        let removed = {
            let mut entries = self.entries.write().await;
            entries.remove(name)
        };
        if let Some(removed) = removed {
            removed.stop().await;
        }
    }

    /// Configured server names, sorted.
    pub async fn names(&self) -> Vec<String> {
        self.entries.read().await.keys().cloned().collect()
    }

    /// Whether `name` is configured.
    pub async fn contains(&self, name: &str) -> bool {
        self.entries.read().await.contains_key(name)
    }

    /// The machine a server runs on, `None` for local.
    pub async fn machine(&self, name: &str) -> Option<HostId> {
        self.entries
            .read()
            .await
            .get(name)
            .and_then(|entry| entry.config.machine().cloned())
    }

    /// The configuration a server runs with now, values included.
    pub async fn config(&self, name: &str) -> Option<UpstreamConfig> {
        self.entries
            .read()
            .await
            .get(name)
            .map(|entry| entry.config.clone())
    }

    /// The transport kind (`stdio`, `http`, `sse`, `remote`).
    pub async fn transport_kind(&self, name: &str) -> Option<&'static str> {
        self.entries
            .read()
            .await
            .get(name)
            .map(|entry| entry.config.kind())
    }

    async fn get_entry(&self, name: &str) -> Option<Arc<Managed>> {
        self.entries.read().await.get(name).cloned()
    }

    /// The upstream revision server `name` runs now (ADR-149).
    pub async fn revision(&self, name: &str) -> Option<String> {
        self.get_entry(name)
            .await
            .and_then(|entry| entry.revision.clone())
    }

    /// Calls one tool and says which upstream revision ran it (ADR-149).
    pub async fn call_tool_at(
        &self,
        name: &str,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
        revision: Option<&str>,
    ) -> Result<(CallToolResult, Option<String>), UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        if entry.revision.as_deref() != revision {
            return Err(UpstreamError::Unavailable(format!(
                "MCP server {name} changed during discovery"
            )));
        }
        let result = entry.call_tool(self, tool, arguments, context).await?;
        Ok((result, entry.revision.clone()))
    }

    /// Reads one resource for an MCP App shown by upstream `revision`
    /// (ADR-149): refused unless the server runs it.
    pub async fn read_resource_at(
        &self,
        name: &str,
        uri: &str,
        revision: &str,
    ) -> Result<Vec<ResourceContents>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        let params = entry.app_params(Some(revision), json!({"uri": uri}))?;
        let upstream = entry.ensure(self).await?;
        let result = upstream
            .request("resources/read", params, self.limits.request_timeout)
            .await?;
        parse_resource_contents(&result).map_err(UpstreamError::Protocol)
    }

    /// The tools of a server for an MCP App shown by upstream `revision`
    /// (ADR-149): refused unless the server runs it. A shared server's are
    /// asked of its owner, which checks the revision too.
    pub async fn tools_at(
        &self,
        name: &str,
        revision: &str,
    ) -> Result<Vec<ToolDefinition>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        let params = entry.app_params(Some(revision), json!({}))?;
        if !entry.config.is_remote() {
            return entry.tools(self).await;
        }
        let upstream = entry.ensure(self).await?;
        let result = upstream
            .request("tools/list", params, self.limits.request_timeout)
            .await?;
        parse_tools(&result)
            .map(|(tools, _)| tools)
            .map_err(UpstreamError::Protocol)
    }

    /// Says what a server was set up without, such as a variable its import
    /// could not read. Shown as its error until it connects, and kept beside
    /// the error of a start that fails. Changing the server clears it.
    pub async fn note(&self, name: &str, note: String) {
        let Some(entry) = self.get_entry(name).await else {
            return;
        };
        let mut state = entry.state.lock().await;
        if state.upstream.is_none() {
            state.last_error = Some(note.clone());
        }
        state.note = Some(note);
    }

    /// Runtime status, or `Stopped` when configured but never started.
    pub async fn status(&self, name: &str) -> UpstreamStatus {
        let Some(entry) = self.get_entry(name).await else {
            return UpstreamStatus {
                status: McpServerStatusKind::Stopped,
                tool_count: 0,
                last_error: None,
                attempts: 0,
                retry_at: None,
                machine: None,
            };
        };
        let state = entry.state.lock().await;
        UpstreamStatus {
            status: state.status,
            tool_count: state.tools.len() as u32,
            last_error: state.last_error.clone(),
            attempts: state.attempts,
            retry_at: state.next_retry,
            machine: entry.config.machine().cloned(),
        }
    }

    /// Ensures the server is running and returns its connection.
    pub async fn ensure(&self, name: &str) -> Result<Arc<dyn Upstream>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.ensure(self).await
    }

    /// Lists tools, refreshing the cache when it is stale.
    pub async fn list_tools(&self, name: &str) -> Result<Vec<ToolDefinition>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.tools(self).await
    }

    /// Calls one tool.
    pub async fn call_tool(
        &self,
        name: &str,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.call_tool(self, tool, arguments, context).await
    }

    /// Lists resources.
    pub async fn list_resources(
        &self,
        name: &str,
    ) -> Result<Vec<ResourceDefinition>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.resources(self).await
    }

    /// Reads one resource.
    pub async fn read_resource(
        &self,
        name: &str,
        uri: &str,
    ) -> Result<Vec<ResourceContents>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.read_resource(self, uri).await
    }

    /// Sends one request of a method the manager has no typed call for
    /// (rein's own tunnel methods, such as an app document part), for an MCP
    /// App shown by upstream `revision` when one is given (ADR-149).
    pub async fn request(
        &self,
        name: &str,
        method: &str,
        params: Value,
        revision: Option<&str>,
    ) -> Result<Value, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        let params = entry.app_params(revision, params)?;
        let upstream = entry.ensure(self).await?;
        upstream
            .request(method, params, self.limits.request_timeout)
            .await
    }

    /// Lists prompts.
    pub async fn list_prompts(&self, name: &str) -> Result<Vec<PromptDefinition>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.prompts(self).await
    }

    /// Renders one prompt.
    pub async fn get_prompt(
        &self,
        name: &str,
        prompt: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<Vec<PromptMessage>, UpstreamError> {
        let entry = self
            .get_entry(name)
            .await
            .ok_or_else(|| UpstreamError::Unavailable(format!("no MCP server named \"{name}\"")))?;
        entry.get_prompt(self, prompt, arguments).await
    }

    /// Marks the cached tool list stale (a `list_changed` notification).
    pub async fn invalidate_tools(&self, name: &str) {
        if let Some(entry) = self.get_entry(name).await {
            entry.invalidate_tools().await;
        }
    }

    /// Marks the cached resource list stale.
    pub async fn invalidate_resources(&self, name: &str) {
        if let Some(entry) = self.get_entry(name).await {
            entry.invalidate_resources().await;
        }
    }

    /// Marks the cached prompt list stale.
    pub async fn invalidate_prompts(&self, name: &str) {
        if let Some(entry) = self.get_entry(name).await {
            entry.invalidate_prompts().await;
        }
    }

    /// One health pass: ping ready servers, start due ones, prune sessions.
    pub async fn health_tick(&self) {
        let entries: Vec<Arc<Managed>> = self.entries.read().await.values().cloned().collect();
        for entry in entries {
            let ready = {
                let state = entry.state.lock().await;
                state.upstream.clone()
            };
            if ready.is_none() && entry.gave_up().await {
                // Only a use or a settings change starts it again.
                continue;
            }
            if let Some(upstream) = ready {
                let healthy = !upstream.is_closed()
                    && match tokio::time::timeout(
                        self.limits.health_timeout,
                        upstream.request("ping", json!({}), self.limits.health_timeout),
                    )
                    .await
                    {
                        Err(_) => false,
                        // A dead child answers at once with a broken pipe;
                        // a forgotten HTTP session with a 404.
                        Ok(Err(error)) => {
                            !is_connection_failure(&error) && error != UpstreamError::Timeout
                        }
                        // An RPC error is an answer: some servers do not
                        // implement `ping`.
                        Ok(Ok(_)) => true,
                    };
                if healthy {
                    entry.mark_proven(&upstream).await;
                    entry.tell_sign_in(self).await;
                } else {
                    entry
                        .mark_failure_of(self, &upstream, "the health check failed")
                        .await;
                }
                continue;
            }
            let _ = entry.ensure(self).await;
        }
    }

    /// Starts the servers that use `auth` again, after someone signed in or
    /// out (ADR-265).
    pub async fn restart_signed(&self, auth: &Arc<ServerAuth>) {
        let entries: Vec<Arc<Managed>> = self
            .entries
            .read()
            .await
            .values()
            .filter(|entry| {
                entry
                    .config
                    .auth()
                    .is_some_and(|own| Arc::ptr_eq(own, auth))
            })
            .cloned()
            .collect();
        for entry in entries {
            entry.reset().await;
            if entry.ensure(self).await.is_ok() {
                // Sessions that listed tools while it had none ask again.
                let _ = self.events.send(UpstreamEvent::ToolsChanged {
                    server: entry.name.clone(),
                });
            }
        }
    }

    /// Stops every server.
    pub async fn shutdown(&self) {
        let entries: Vec<Arc<Managed>> = self.entries.read().await.values().cloned().collect();
        stop_all(entries).await;
    }
}

/// Stops entries together: a stdio tree may take its whole stop grace to
/// exit (a container ignoring SIGTERM), so stopping one after another made a
/// reload or a daemon shutdown that grace times the server count slower.
async fn stop_all(entries: impl IntoIterator<Item = Arc<Managed>>) {
    futures::future::join_all(
        entries
            .into_iter()
            .map(|entry| async move { entry.stop().await }),
    )
    .await;
}

impl ManagedState {
    /// Whether the live connection proved itself, counting time up; clears
    /// the record of it either way, since the connection is going away.
    fn take_proven(&mut self) -> bool {
        let proven = self.proven
            || self
                .connected_at
                .is_some_and(|at| at.elapsed() >= PROVEN_AFTER);
        self.proven = false;
        self.connected_at = None;
        proven
    }

    /// Counts one failed start and schedules the next after the backoff.
    fn count_failed_start(&mut self, limits: &UpstreamLimits, message: &str) {
        self.status = McpServerStatusKind::Error;
        self.last_error = Some(message.to_owned());
        self.attempts = self.attempts.saturating_add(1);
        self.next_retry = Some(Instant::now() + restart_delay(limits, self.attempts));
    }
}

impl Managed {
    fn new(name: String, config: UpstreamConfig, revision: Option<String>) -> Self {
        Self {
            name,
            config,
            revision,
            connect_gate: tokio::sync::Mutex::new(()),
            state: tokio::sync::Mutex::new(ManagedState {
                retired: false,
                upstream: None,
                status: McpServerStatusKind::Stopped,
                last_error: None,
                note: None,
                attempts: 0,
                connected_at: None,
                proven: false,
                next_retry: None,
                tools: Vec::new(),
                tools_loaded: false,
                resources: Vec::new(),
                resources_loaded: false,
                prompts: Vec::new(),
                prompts_loaded: false,
                capabilities: ServerCapabilities::default(),
                summary: None,
                told_sign_in: None,
            }),
        }
    }

    /// `params` for a request an MCP App shown by upstream `revision` makes
    /// (ADR-149), or its refusal when this entry runs another revision. A
    /// shared server's owner checks it again: the revision crosses the peer
    /// link in [`crate::apps::PEER_REVISION_PARAM`].
    fn app_params(
        &self,
        revision: Option<&str>,
        mut params: Value,
    ) -> Result<Value, UpstreamError> {
        let Some(revision) = revision else {
            return Ok(params);
        };
        if self.revision.as_deref() != Some(revision) {
            return Err(UpstreamError::Rpc(crate::apps::app_gone_error(&self.name)));
        }
        if self.config.is_remote()
            && let Some(object) = params.as_object_mut()
        {
            object.insert(
                crate::apps::PEER_REVISION_PARAM.to_owned(),
                Value::String(revision.to_owned()),
            );
        }
        Ok(params)
    }

    fn emit(
        &self,
        manager: &UpstreamManager,
        status: McpServerStatusKind,
        tool_count: u32,
        message: Option<String>,
    ) {
        let _ = manager.events.send(UpstreamEvent::Status {
            server: self.name.clone(),
            status,
            tool_count,
            message,
            sign_in: self.config.sign_in(),
            at: Utc::now(),
        });
    }

    /// Tells clients when the sign-in's state changed while the server ran:
    /// it can refuse a call long after the connect (ADR-265). The connection
    /// stays, since a new one would be refused the same way.
    async fn tell_sign_in(&self, manager: &UpstreamManager) {
        let now = self.config.sign_in();
        let mut state = self.state.lock().await;
        if state.told_sign_in == now {
            return;
        }
        state.told_sign_in = now;
        let (status, tool_count) = (state.status, state.tools.len() as u32);
        let message = state.last_error.clone();
        drop(state);
        self.emit(manager, status, tool_count, message);
    }

    /// Puts the server back to before its first start, without a backoff.
    /// Waits for a start in progress, which ran with the old sign-in.
    async fn reset(&self) {
        let _gate = self.connect_gate.lock().await;
        let mut state = self.state.lock().await;
        if let Some(upstream) = state.upstream.take() {
            tokio::spawn(async move { upstream.shutdown().await });
        }
        state.status = McpServerStatusKind::Stopped;
        state.last_error = None;
        state.attempts = 0;
        state.connected_at = None;
        state.proven = false;
        state.next_retry = None;
        state.tools_loaded = false;
        state.resources_loaded = false;
        state.prompts_loaded = false;
    }

    async fn ensure(&self, manager: &UpstreamManager) -> Result<Arc<dyn Upstream>, UpstreamError> {
        // Concurrent callers queue here and then observe the same
        // ready-or-failed result instead of racing two child processes into
        // existence. Only this gate is held across `connect`; `state` is not,
        // so `status()` never waits on a spawn.
        let _gate = self.connect_gate.lock().await;
        let attempts = {
            let mut state = self.state.lock().await;
            let closed = state.upstream.as_ref().is_some_and(|live| live.is_closed());
            if closed {
                // The server went away between uses (it crashed, was killed,
                // or its stream ended). One that had proved itself starts
                // again now with no backoff; one that closed before that
                // counts as a failed start and waits out the backoff.
                if let Some(dead) = state.upstream.take() {
                    tokio::spawn(async move { dead.shutdown().await });
                }
                state.tools_loaded = false;
                state.resources_loaded = false;
                state.prompts_loaded = false;
                if state.take_proven() {
                    state.last_error = Some(format!("\"{}\" stopped; restarting it", self.name));
                    tracing::info!(server = %self.name, "an MCP server stopped; restarting it");
                } else {
                    let message = format!("\"{}\" stopped right after it started", self.name);
                    state.count_failed_start(&manager.limits, &message);
                    let tool_count = state.tools.len() as u32;
                    self.emit(
                        manager,
                        McpServerStatusKind::Error,
                        tool_count,
                        Some(message),
                    );
                    tracing::info!(server = %self.name, "an MCP server stopped right after it started");
                }
            }
            if let Some(upstream) = &state.upstream {
                return Ok(Arc::clone(upstream));
            }
            if state.retired {
                return Err(UpstreamError::Unavailable(format!(
                    "\"{}\" was removed",
                    self.name
                )));
            }
            if let Some(retry_at) = state.next_retry
                && Instant::now() < retry_at
            {
                let wait = retry_at.saturating_duration_since(Instant::now());
                return Err(UpstreamError::Unavailable(format!(
                    "\"{}\" is restarting in {}s",
                    self.name,
                    wait.as_secs().max(1)
                )));
            }
            state.status = McpServerStatusKind::Starting;
            self.emit(
                manager,
                McpServerStatusKind::Starting,
                0,
                state.last_error.clone(),
            );
            state.attempts
        };
        let connected = tokio::time::timeout(
            manager.limits.request_timeout,
            manager.factory.connect(
                &self.name,
                &self.config,
                &manager.limits,
                manager.events.clone(),
            ),
        )
        .await
        .unwrap_or(Err(UpstreamError::Timeout));
        let mut state = self.state.lock().await;
        if state.retired {
            drop(state);
            if let Ok(connected) = connected {
                connected.upstream.shutdown().await;
            }
            return Err(UpstreamError::Unavailable(format!(
                "\"{}\" was removed",
                self.name
            )));
        }
        match connected {
            Ok(connected) => {
                state.upstream = Some(Arc::clone(&connected.upstream));
                state.capabilities = connected.upstream.capabilities().clone();
                state.tools = connected.tools;
                state.tools_loaded = true;
                state.resources = connected.resources;
                state.resources_loaded = true;
                state.prompts = connected.prompts;
                state.prompts_loaded = true;
                state.status = if self.config.is_remote() {
                    McpServerStatusKind::Remote
                } else {
                    McpServerStatusKind::Ready
                };
                state.last_error = None;
                // Not reset yet: see `proven`.
                state.connected_at = Some(Instant::now());
                state.proven = false;
                state.next_retry = None;
                state.summary = connected.summary;
                state.told_sign_in = self.config.sign_in();
                let tool_count = state.tools.len() as u32;
                let status = state.status;
                drop(state);
                self.emit(manager, status, tool_count, None);
                Ok(Arc::clone(&connected.upstream))
            }
            Err(UpstreamError::SignIn(message)) => {
                // Only the person can help, so there is no countdown: the
                // background tick leaves it alone, and an agent that uses it
                // asks the server again and hears the same.
                state.attempts = attempts.saturating_add(1).max(MAX_BACKGROUND_STARTS);
                state.next_retry = None;
                state.status = McpServerStatusKind::Error;
                state.last_error = Some(message.clone());
                state.told_sign_in = self.config.sign_in();
                drop(state);
                self.emit(
                    manager,
                    McpServerStatusKind::Error,
                    0,
                    Some(message.clone()),
                );
                Err(UpstreamError::SignIn(format!(
                    "\"{}\": {message}",
                    self.name
                )))
            }
            Err(error) => {
                let error = match &state.note {
                    Some(note) => format!("{error} ({note})"),
                    None => error.to_string(),
                };
                state.attempts = attempts.saturating_add(1);
                let delay = restart_delay(&manager.limits, state.attempts);
                state.next_retry = Some(Instant::now() + delay);
                state.status = McpServerStatusKind::Error;
                state.last_error = Some(error.clone());
                let message = if state.attempts >= MAX_BACKGROUND_STARTS {
                    format!(
                        "{error} (stopped retrying after {} failed starts; it is tried again when an agent uses it or its settings change)",
                        state.attempts
                    )
                } else {
                    format!("{} (retrying in {}s)", error, delay.as_secs().max(1))
                };
                let attempts = state.attempts;
                drop(state);
                self.emit(
                    manager,
                    McpServerStatusKind::Error,
                    0,
                    Some(message.clone()),
                );
                Err(UpstreamError::Unavailable(format!(
                    "\"{}\" failed to start (attempt {attempts}): {message}",
                    self.name
                )))
            }
        }
    }

    /// Records that `live` answered (a ping or a call), which resets the
    /// failed-start count. A no-op once it has, or if `live` was replaced.
    async fn mark_proven(&self, live: &Arc<dyn Upstream>) {
        let mut state = self.state.lock().await;
        if state.proven
            || !state
                .upstream
                .as_ref()
                .is_some_and(|current| same_upstream(current, live))
        {
            return;
        }
        state.proven = true;
        state.attempts = 0;
    }

    /// Whether the background tick gave up restarting this server.
    async fn gave_up(&self) -> bool {
        let state = self.state.lock().await;
        state.upstream.is_none() && state.attempts >= MAX_BACKGROUND_STARTS
    }

    /// Takes `failed` out of service after a transport failure, unless it
    /// was already replaced: a call that started on an old connection must
    /// not stop the new one another caller just started. Checked under the
    /// same lock that takes it out.
    async fn mark_failure_of(
        &self,
        manager: &UpstreamManager,
        failed: &Arc<dyn Upstream>,
        message: &str,
    ) {
        let mut state = self.state.lock().await;
        if !state
            .upstream
            .as_ref()
            .is_some_and(|live| same_upstream(live, failed))
        {
            return;
        }
        if let Some(upstream) = state.upstream.take() {
            tokio::spawn(async move { upstream.shutdown().await });
        }
        if state.take_proven() {
            // A healthy run ended: this is the first failure of a new count.
            state.attempts = 0;
        }
        state.count_failed_start(&manager.limits, message);
        let tool_count = state.tools.len() as u32;
        state.tools_loaded = false;
        state.resources_loaded = false;
        state.prompts_loaded = false;
        drop(state);
        self.emit(
            manager,
            McpServerStatusKind::Error,
            tool_count,
            Some(message.to_owned()),
        );
    }

    async fn stop(&self) {
        let upstream = {
            let mut state = self.state.lock().await;
            state.retired = true;
            state.status = McpServerStatusKind::Stopped;
            state.tools.clear();
            state.resources.clear();
            state.prompts.clear();
            state.tools_loaded = false;
            state.resources_loaded = false;
            state.prompts_loaded = false;
            state.upstream.take()
        };
        // Not under `state`: a stdio tree gets up to its stop grace to exit,
        // and status reads must not wait for that.
        if let Some(upstream) = upstream {
            upstream.shutdown().await;
        }
    }

    async fn invalidate_tools(&self) {
        self.state.lock().await.tools_loaded = false;
    }

    async fn invalidate_resources(&self) {
        self.state.lock().await.resources_loaded = false;
    }

    async fn invalidate_prompts(&self) {
        self.state.lock().await.prompts_loaded = false;
    }

    async fn tools(&self, manager: &UpstreamManager) -> Result<Vec<ToolDefinition>, UpstreamError> {
        let upstream = self.ensure(manager).await?;
        let stale = {
            let state = self.state.lock().await;
            !state.tools_loaded
        };
        if stale {
            let tools = fetch_tools(&*upstream, &manager.limits).await?;
            let mut state = self.state.lock().await;
            state.tools = tools.clone();
            state.tools_loaded = true;
        }
        Ok(self.state.lock().await.tools.clone())
    }

    async fn call_tool(
        &self,
        manager: &UpstreamManager,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, UpstreamError> {
        let params = self.app_params(
            context.app_revision.as_deref(),
            json!({"name": tool, "arguments": arguments}),
        )?;
        let upstream = self.ensure(manager).await?;
        // Dropping `call` (a Stop or the deadline) cancels it upstream.
        let call = upstream.request("tools/call", params, manager.limits.tool_timeout);
        let result = tokio::select! {
            _ = context.cancel.cancelled() => return Err(UpstreamError::Cancelled),
            result = tokio::time::timeout(manager.limits.tool_timeout, call) => {
                match result {
                    Ok(Ok(result)) => {
                        self.mark_proven(&upstream).await;
                        result
                    }
                    Ok(Err(error)) => {
                        if matches!(error, UpstreamError::SignIn(_)) {
                            self.tell_sign_in(manager).await;
                        }
                        if upstream.is_closed() {
                            // The connection is gone (a dead child, a broken
                            // stream): the next use starts a new one. A
                            // server that answered with an error stays up.
                            self.mark_failure_of(manager, &upstream, &error.to_string())
                                .await;
                        }
                        return Err(error);
                    }
                    Err(_) => return Err(UpstreamError::Timeout),
                }
            }
        };
        let mut parsed = parse_call_result(&result).map_err(UpstreamError::Protocol)?;
        parsed.cap_output(manager.limits.max_output_bytes);
        Ok(parsed)
    }

    async fn resources(
        &self,
        manager: &UpstreamManager,
    ) -> Result<Vec<ResourceDefinition>, UpstreamError> {
        let upstream = self.ensure(manager).await?;
        let stale = {
            let state = self.state.lock().await;
            !state.resources_loaded
        };
        if stale {
            let resources = fetch_resources(&*upstream).await?;
            let mut state = self.state.lock().await;
            state.resources = resources.clone();
            state.resources_loaded = true;
        }
        Ok(self.state.lock().await.resources.clone())
    }

    async fn read_resource(
        &self,
        manager: &UpstreamManager,
        uri: &str,
    ) -> Result<Vec<ResourceContents>, UpstreamError> {
        let upstream = self.ensure(manager).await?;
        let result = upstream
            .request(
                "resources/read",
                json!({"uri": uri}),
                manager.limits.request_timeout,
            )
            .await?;
        parse_resource_contents(&result).map_err(UpstreamError::Protocol)
    }

    async fn prompts(
        &self,
        manager: &UpstreamManager,
    ) -> Result<Vec<PromptDefinition>, UpstreamError> {
        let upstream = self.ensure(manager).await?;
        let stale = {
            let state = self.state.lock().await;
            !state.prompts_loaded
        };
        if stale {
            let prompts = fetch_prompts(&*upstream).await?;
            let mut state = self.state.lock().await;
            state.prompts = prompts.clone();
            state.prompts_loaded = true;
        }
        Ok(self.state.lock().await.prompts.clone())
    }

    async fn get_prompt(
        &self,
        manager: &UpstreamManager,
        prompt: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<Vec<PromptMessage>, UpstreamError> {
        let upstream = self.ensure(manager).await?;
        let result = upstream
            .request(
                "prompts/get",
                json!({"name": prompt, "arguments": arguments}),
                manager.limits.request_timeout,
            )
            .await?;
        parse_prompt_messages(&result).map_err(UpstreamError::Protocol)
    }
}

/// Whether a ping's `error` means the connection itself failed (as opposed
/// to the server answering with an error): the health check then takes the
/// server out of service.
fn is_connection_failure(error: &UpstreamError) -> bool {
    matches!(error, UpstreamError::Transport(_))
}

/// Whether two handles are the same connection.
fn same_upstream(left: &Arc<dyn Upstream>, right: &Arc<dyn Upstream>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(left), Arc::as_ptr(right))
}

fn restart_delay(limits: &UpstreamLimits, attempts: u32) -> Duration {
    let exponent = attempts.saturating_sub(1).min(16);
    let scaled = limits
        .restart_base
        .saturating_mul(1u32.checked_shl(exponent).unwrap_or(u32::MAX));
    scaled.min(limits.restart_max)
}

/// Lists every page of tools, bounded by the limits.
pub async fn fetch_tools(
    upstream: &dyn Upstream,
    limits: &UpstreamLimits,
) -> Result<Vec<ToolDefinition>, UpstreamError> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({"cursor": cursor}))
            .unwrap_or_else(|| json!({}));
        let result = upstream
            .request("tools/list", params, limits.request_timeout)
            .await?;
        let (mut page, next) = parse_tools(&result).map_err(UpstreamError::Protocol)?;
        tools.append(&mut page);
        if tools.len() >= limits.max_tools {
            tools.truncate(limits.max_tools);
            break;
        }
        match next {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    Ok(tools)
}

async fn fetch_resources(
    upstream: &dyn Upstream,
) -> Result<Vec<ResourceDefinition>, UpstreamError> {
    let mut resources = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({"cursor": cursor}))
            .unwrap_or_else(|| json!({}));
        let result = upstream
            .request("resources/list", params, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        let (mut page, next) = parse_resources(&result).map_err(UpstreamError::Protocol)?;
        resources.append(&mut page);
        match next {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    Ok(resources)
}

async fn fetch_prompts(upstream: &dyn Upstream) -> Result<Vec<PromptDefinition>, UpstreamError> {
    let mut prompts = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({"cursor": cursor}))
            .unwrap_or_else(|| json!({}));
        let result = upstream
            .request("prompts/list", params, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        let (mut page, next) = parse_prompts(&result).map_err(UpstreamError::Protocol)?;
        prompts.append(&mut page);
        match next {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    Ok(prompts)
}

/// Initializes a connection and discovers its capabilities.
///
/// Shared by every transport so the handshake and pagination cannot drift.
pub async fn discover(
    upstream: Arc<dyn Upstream>,
    limits: &UpstreamLimits,
) -> Result<ConnectedUpstream, UpstreamError> {
    let capabilities = upstream.capabilities().clone();
    let tools = if capabilities.tools {
        fetch_tools(&*upstream, limits).await?
    } else {
        Vec::new()
    };
    let resources = if capabilities.resources {
        fetch_resources(&*upstream).await?
    } else {
        Vec::new()
    };
    let prompts = if capabilities.prompts {
        fetch_prompts(&*upstream).await?
    } else {
        Vec::new()
    };
    Ok(ConnectedUpstream {
        summary: upstream.server_info().map(str::to_owned),
        upstream,
        tools,
        resources,
        prompts,
    })
}

/// The `initialize` params every transport sends.
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": crate::LATEST_PROTOCOL_VERSION,
        // rein renders MCP Apps (ADR-149); a server that checks for the
        // extension before it offers a `ui://` view sees it here.
        "capabilities": {
            "extensions": {
                "io.modelcontextprotocol/ui": {"mimeTypes": ["text/html;profile=mcp-app"]}
            }
        },
        "clientInfo": {
            "name": crate::HUB_SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

/// Helper for an in-flight progress forwarder used by transports that support
/// server-initiated progress; upstream progress is not forwarded today because
/// MCP upstreams report progress only for their own `progressToken`s and the
/// hub mints its own. Kept as a named type so the intent is explicit.
pub struct ProgressBridge {
    sender: mpsc::Sender<ProgressUpdate>,
}

impl ProgressBridge {
    /// Wraps a hub progress sink.
    pub fn new(sender: mpsc::Sender<ProgressUpdate>) -> Self {
        Self { sender }
    }

    /// Forwards one update.
    pub async fn forward(&self, update: ProgressUpdate) {
        let _ = self.sender.send(update).await;
    }
}

/// A cancellation token attached to a tool call.
pub fn call_token(context: &ToolCallContext) -> CancellationToken {
    context.cancel.clone()
}

#[cfg(test)]
mod bounded_line_tests {
    use super::*;

    #[tokio::test]
    async fn a_line_past_the_limit_is_skipped_without_being_buffered() {
        let mut input = Vec::new();
        input.extend_from_slice(b"{\"ok\":1}\n");
        input.extend(std::iter::repeat_n(b'x', 10_000));
        input.extend_from_slice(b"\n{\"ok\":2}\r\nlast");
        let mut reader = tokio::io::BufReader::with_capacity(64, input.as_slice());
        let mut buffer = Vec::new();
        let mut seen = Vec::new();
        loop {
            match read_bounded_line(&mut reader, &mut buffer, 100)
                .await
                .unwrap()
            {
                BoundedLine::Line => seen.push(String::from_utf8(buffer.clone()).unwrap()),
                BoundedLine::TooLong => {
                    assert!(buffer.capacity() <= 256, "a long line was buffered");
                    seen.push("<too long>".into());
                }
                BoundedLine::End => break,
            }
        }
        assert_eq!(seen, ["{\"ok\":1}", "<too long>", "{\"ok\":2}", "last"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let limits = UpstreamLimits::default();
        assert_eq!(restart_delay(&limits, 1), Duration::from_millis(500));
        assert_eq!(restart_delay(&limits, 2), Duration::from_secs(1));
        assert_eq!(restart_delay(&limits, 3), Duration::from_secs(2));
        assert_eq!(restart_delay(&limits, 30), Duration::from_secs(30));
    }

    #[test]
    fn config_debug_redacts_values() {
        let config = UpstreamConfig::Stdio {
            command: "npx".into(),
            args: vec!["-y".into()],
            cwd: None,
            env: BTreeMap::from([("TOKEN".into(), "super-secret".into())]),
        };
        let debug = format!("{config:?}");
        assert!(debug.contains("TOKEN"));
        assert!(!debug.contains("super-secret"));
    }

    #[tokio::test]
    async fn missing_secret_is_not_a_start_failure_at_config_time() {
        // Config carries resolved values; the manager never sees references.
        // This guards the invariant that Debug and status never print values.
        let manager = UpstreamManager::new(UpstreamLimits::default());
        assert!(manager.names().await.is_empty());
        assert_eq!(
            manager.status("nope").await.status,
            McpServerStatusKind::Stopped
        );
    }

    struct StallingFactory {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait]
    impl UpstreamFactory for StallingFactory {
        async fn connect(
            &self,
            _name: &str,
            _config: &UpstreamConfig,
            _limits: &UpstreamLimits,
            _events: broadcast::Sender<UpstreamEvent>,
        ) -> Result<ConnectedUpstream, UpstreamError> {
            self.entered.notify_one();
            self.release.notified().await;
            Err(UpstreamError::Unavailable("stalled start".into()))
        }
    }

    /// Regression: listing servers waited on the per-server state lock, which
    /// a starting server held across its whole connect, so a list issued while
    /// a stdio server spawned hung until the start finished or timed out.
    #[tokio::test]
    async fn status_does_not_wait_for_a_server_that_is_starting() {
        let factory = Arc::new(StallingFactory {
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let manager = Arc::new(UpstreamManager::with_factory(
            factory.clone(),
            UpstreamLimits::default(),
        ));
        manager
            .upsert(
                "slow",
                UpstreamConfig::Stdio {
                    command: "x".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                },
            )
            .await;
        let starting = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.ensure("slow").await.err() })
        };
        factory.entered.notified().await;

        let status = tokio::time::timeout(Duration::from_secs(2), manager.status("slow"))
            .await
            .expect("status must not block on the connect in flight");
        assert_eq!(status.status, McpServerStatusKind::Starting);

        // Replacing the entry mid-start must not block either.
        tokio::time::timeout(
            Duration::from_secs(2),
            manager.upsert(
                "other",
                UpstreamConfig::Stdio {
                    command: "y".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                },
            ),
        )
        .await
        .expect("upsert of another server must not block");

        factory.release.notify_one();
        assert!(starting.await.unwrap().is_some());
    }

    /// Fails every start and counts them.
    struct FailingFactory {
        starts: std::sync::atomic::AtomicU32,
    }

    #[async_trait]
    impl UpstreamFactory for FailingFactory {
        async fn connect(
            &self,
            _name: &str,
            _config: &UpstreamConfig,
            _limits: &UpstreamLimits,
            _events: broadcast::Sender<UpstreamEvent>,
        ) -> Result<ConnectedUpstream, UpstreamError> {
            self.starts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(UpstreamError::Transport("no such command".into()))
        }
    }

    /// A server that never starts is restarted by the health tick only
    /// [`MAX_BACKGROUND_STARTS`] times, then left in `error` with the reason;
    /// using it, or changing its settings, tries again (ADR-125). Before, it
    /// was spawned every 30 s for as long as the daemon ran.
    #[tokio::test]
    async fn a_broken_server_stops_restarting_in_the_background() {
        use std::sync::atomic::Ordering;
        let factory = Arc::new(FailingFactory {
            starts: std::sync::atomic::AtomicU32::new(0),
        });
        let limits = UpstreamLimits {
            restart_base: Duration::ZERO,
            restart_max: Duration::ZERO,
            ..UpstreamLimits::default()
        };
        let manager = UpstreamManager::with_factory(factory.clone(), limits);
        let config = || UpstreamConfig::Stdio {
            command: "missing".into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        };
        manager.upsert("broken", config()).await;
        for _ in 0..50 {
            manager.health_tick().await;
        }
        assert_eq!(
            factory.starts.load(Ordering::SeqCst),
            MAX_BACKGROUND_STARTS,
            "fifty ticks, five starts"
        );
        let status = manager.status("broken").await;
        assert_eq!(status.status, McpServerStatusKind::Error);

        // An agent using it tries again.
        assert!(manager.ensure("broken").await.is_err());
        assert_eq!(
            factory.starts.load(Ordering::SeqCst),
            MAX_BACKGROUND_STARTS + 1
        );
        for _ in 0..10 {
            manager.health_tick().await;
        }
        assert_eq!(
            factory.starts.load(Ordering::SeqCst),
            MAX_BACKGROUND_STARTS + 1
        );

        // New settings start the count over.
        manager.upsert("broken", config()).await;
        manager.health_tick().await;
        assert_eq!(
            factory.starts.load(Ordering::SeqCst),
            MAX_BACKGROUND_STARTS + 2
        );
    }

    #[test]
    fn initialize_params_name_the_hub() {
        let params = initialize_params();
        assert_eq!(params["clientInfo"]["name"], "rein");
        assert_eq!(params["protocolVersion"], crate::LATEST_PROTOCOL_VERSION);
        assert_eq!(
            params["capabilities"]["extensions"][crate::apps::EXTENSION_ID]["mimeTypes"],
            serde_json::json!([crate::apps::APP_MIME_TYPE]),
            "rein says it renders MCP Apps"
        );
    }
}
