//! The local WebSocket server.
//!
//! `GET /healthz` is unauthenticated liveness for supervisors and `doctor`.
//! `GET /ws` requires the local access token and then carries the typed
//! protocol of `rein-protocol` (ADR-001). JSON frames are requests, responses
//! and ordered events; binary frames are reserved for PTY output and blobs.
//!
//! Resilience rules:
//! - every connection has its own bounded outbound queue;
//! - a caller that falls behind reconnects from its own last received sequence;
//! - a slow writer never blocks the thread manager or another client.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::connect_info::Connected;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{
    HeaderMap, StatusCode,
    header::{HeaderName, HeaderValue, SEC_WEBSOCKET_PROTOCOL},
};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router, serve};
use futures::future::OptionFuture;
use futures::{Sink, SinkExt, Stream, StreamExt};
use rein_protocol::{
    BINARY_HEADER_LEN, BinaryFrame, BinaryKind, ClientFrame, ClientRequest, DeviceId, DeviceInfo,
    Event, MAX_WEBHOOK_BODY_BYTES, PROTOCOL_VERSION, PairScope, ProtoError, ProtoErrorCode,
    ResponseBody, SeqEvent, ServerFrame, Topic,
};
use rein_transport::server::{
    AcceptOutcome, Link, LinkError, SecureError, SecureService, SessionSender,
};
use rein_transport::session::AppFrame;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::auth::{TokenStore, authorize};
use crate::blobs::{BlobError, BlobReader, BlobSource, BlobStore, UploadOwner};
use crate::forge::ForgeService;
use crate::fs::{FsError, FsService, MAX_RESPONSE_BYTES, file_fits_frame, omit_file_payload};
use crate::hosts::HostInventory;
use crate::mcp::McpService;
use crate::remote::{RemoteAudit, SessionOrigin};
use crate::terminal::{OpenSpec, QueryReply, TerminalManager, Viewer};
use crate::threads::ThreadManager;

mod cli_appearance;
mod forward;
mod handlers;
mod reads;
mod thread_watch;

/// Capacity of one connection's outbound queue.
pub const OUTBOUND_CAPACITY: usize = 128;

/// How long one frame may take to reach a client before it is considered dead.
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shared state for the axum router.
#[derive(Clone)]
pub struct AppState {
    /// Requests that may change state, including deferred writes (ADR-304).
    pub(crate) active_requests: Arc<AtomicU64>,
    /// Thread manager and live sessions.
    pub manager: Arc<ThreadManager>,
    /// Delegated child threads and their budgets (ADR-038).
    pub subagents: Arc<crate::subagents::SubagentManager>,
    /// Tracked git worktrees: subagent, thread and harness-made.
    pub worktrees: Arc<crate::worktrees::WorktreeTracker>,
    /// Thread starts by client start id, so a resent start never makes a
    /// second thread (ADR-062).
    pub thread_starts:
        Arc<crate::thread_starts::StartRegistry<crate::thread_starts::ThreadStartOutcome>>,
    /// Sends by thread and client message id, so a resent message is never
    /// appended twice (ADR-093).
    pub message_sends: Arc<crate::thread_starts::StartRegistry<MessageSendOutcome>>,
    /// This machine's defaults for new thread worktrees.
    pub worktree_settings: Arc<crate::worktrees::settings::WorktreeSettingsStore>,
    /// This machine's Labs switches for rewinding a thread.
    pub rewind_settings: Arc<crate::rewind::RewindSettingsStore>,
    /// This machine's Labs switch for git actions (fork pull requests).
    pub git_settings: Arc<crate::git_settings::GitSettingsStore>,
    /// What this computer's administrator set.
    pub managed_policy: Arc<rein_managed_policy::ManagedPolicy>,
    /// This computer's colour (ADR-150).
    pub machine_appearance: Arc<crate::machine_appearance::MachineAppearanceStore>,
    /// Widgets agents made for the phone's home screen (ADR-276).
    pub home_widgets: Arc<crate::home_widgets::HomeWidgetStore>,
    /// Speech models this computer runs itself.
    pub local_speech: Arc<crate::local_speech::LocalSpeechService>,
    /// Each project's other repositories and folders (ADR-278).
    pub project_folders: Arc<crate::project_folders::ProjectFolderService>,
    /// Secret cards and their delivered files (ADR-151).
    pub secret_requests: Arc<crate::secret_requests::SecretRequests>,
    /// Host inventory.
    pub hosts: Arc<HostInventory>,
    /// The computer's name on disk and on rein-connect (ADR-141).
    pub computer_names: Arc<crate::computer_name::ComputerNames>,
    /// Daemon-owned PTY terminals.
    pub terminals: Arc<TerminalManager>,
    /// Content-addressed attachment blobs (ADR-008).
    pub blobs: Arc<BlobStore>,
    /// Images agents show in a thread by path (ADR-128).
    pub message_images: Arc<crate::message_images::MessageImages>,
    /// Local access token.
    pub tokens: TokenStore,
    /// Workspace-scoped filesystem and git service for IDE mode.
    pub fs: Arc<FsService>,
    /// Forge accounts, clients and watched-PR checks polling.
    pub forge: Arc<ForgeService>,
    /// Thread ↔ pull request links and the PR watch.
    pub pr_links: Arc<crate::pr_links::PrLinkService>,
    /// Connected Linear workspaces, teams and issue reads.
    pub linear: Arc<crate::linear::LinearService>,
    /// Connected Jira Cloud accounts, project bindings and issue work.
    pub jira: Arc<crate::jira::JiraService>,
    /// Thread ↔ issue links.
    pub issue_links: Arc<crate::issue_links::IssueLinkService>,
    /// Skill registry, installers and connect sync (ADR-034, ADR-035).
    pub skills: Arc<rein_skills::SkillsService>,
    /// Noise-encrypted multipath transport, when enabled.
    pub secure: Option<Arc<SecureService>>,
    /// Remote-action audit trail, when the daemon is signed in to connect.
    pub remote: Option<Arc<RemoteAudit>>,
    /// Persisted device registry: the only source of remote authorisation.
    pub devices: Arc<crate::remote::DeviceRegistry>,
    /// Daemon-owned network listener and its persisted setting.
    pub network: Arc<crate::network_access::NetworkAccess>,
    /// CLIProxyAPI profiles and routing (ADR-015).
    pub proxy: Arc<rein_proxy::ProxyService>,
    /// The daemon-owned MCP hub (ADR-006).
    pub mcp: Arc<McpService>,
    /// Outside-agent OAuth and its MCP endpoint (ADR-046).
    pub outside: Arc<crate::mcp_server::OutsideAgents>,
    /// Durable metering, limits and auto-resume (ADR-024).
    pub meter: Arc<rein_meter::MeterHub>,
    /// Harness CLI versions and updates (ADR-043).
    pub harness_versions: Arc<crate::harness_versions::HarnessVersionService>,
    /// Installing and signing in harnesses (ADR-116).
    pub harness_setup: Arc<crate::harness_setup::HarnessSetupService>,
    /// Cached harness model lists and their detection.
    pub harness_models: Arc<crate::harness_models::HarnessModelService>,
    /// Harness commands and skills for the composer's `/` menu (ADR-119).
    pub harness_commands: Arc<crate::harness_commands::HarnessCommandService>,
    /// Updates of this machine asked for from another rein (ADR-095).
    pub host_updates: Arc<crate::host_update::HostUpdateService>,
    /// This machine's load warnings (ADR-140).
    pub host_load: Arc<crate::host_load::HostLoadService>,
    /// Account limits for the Usage page (ADR-064).
    pub account_limits: Arc<crate::account_limits::AccountLimitService>,
    /// User-configured local ACP agents.
    pub acp_agents: Arc<crate::acp_agents::AcpAgentService>,
    /// Registered sidebar projects.
    pub projects: Arc<crate::projects::ProjectService>,
    /// `rein.json` approvals, overrides and action runs (ADR-147).
    pub project_actions: Arc<crate::project_config::ProjectActions>,
    /// Discovery and import of other harnesses' saved conversations.
    pub import: Arc<crate::import::ImportService>,
    /// Title generation: coding-agent CLI or a configured text generator.
    pub text_generation: Arc<crate::text_generation::TextGenerationService>,
    /// Guest links and messages waiting for the owner (ADR-044).
    pub guest: Arc<crate::guest::GuestService>,
    /// Phone alerts published through Connect while switched on (ADR-051).
    pub alerts: Arc<crate::alerts::AgentAlertService>,
    /// The daemon's relay socket: peer dialling and the link status.
    pub relay: Arc<crate::remote::RelayDialer>,
    /// The desktop-started sign-in of this computer (ADR-096).
    pub connect_sign_in: Arc<crate::remote::ConnectSignIn>,
    /// Scheduled tasks and webhook automations.
    pub schedules: Arc<crate::schedules::ScheduleService>,
    /// Cross-harness memory (ADR-085).
    pub memory: Arc<crate::memory::MemoryService>,
    /// The person's instruction layers (ADR-242).
    pub instructions: Arc<crate::instructions::InstructionService>,
    /// Vault sync of memory, projects and instructions (ADR-249).
    pub vault: Arc<crate::vault::VaultService>,
    /// Durable multi-stage workflows (ADR-152).
    pub workflows: Arc<crate::workflows::WorkflowService>,
    /// Whether this machine is usually on (ADR-115).
    pub uptime: Arc<crate::uptime::UptimeTracker>,
    /// Dev servers threads started, and the preview tunnel setting (ADR-158).
    pub local_servers: Arc<crate::local_servers::LocalServerService>,
    /// Agents using the built-in browser of a desktop app (ADR-148).
    pub browser_agent: Arc<crate::browser_agent::BrowserAgentService>,
    /// The browser on this computer itself (ADR-283).
    pub server_browser: Arc<crate::server_browser::ServerBrowserService>,
    /// Apps whose theme and sidebar agents can read and change.
    pub app_appearance: Arc<crate::app_appearance::AppAppearanceService>,
    /// Simulators, emulators and Android phones (ADR-153).
    pub device_hub: Arc<crate::devices::DeviceService>,
    /// Server boot time, for `/healthz`.
    pub started: Instant,
}

/// Which socket accepted a request.
///
/// Routing is explicit per listener: a webhook path is a bearer secret, so only
/// the binds the operator named carry it; OAuth and `/mcp` carry plaintext
/// bearer credentials, so only a socket bound to loopback carries them; a
/// guest link is a bearer token in a URL, so its direct routes exist only where
/// the bound address can answer this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListenerKind {
    /// A socket this machine reaches as loopback: the primary `--bind` when its
    /// address is loopback.
    Loopback,
    /// An address the operator named that is not loopback: an extra bind, or a
    /// `--bind` to the wildcard or a LAN address.
    ExtraBind,
    /// The address discovered on the tailnet by Tailscale auto mode.
    Tailnet,
    /// The opt-in LAN listener from Settings → Network access.
    NetworkAccess,
}

impl ListenerKind {
    /// The kind of an operator-named bind, from the address it really has.
    ///
    /// The flag cannot say this on its own: `--bind 0.0.0.0:47800` is a
    /// wildcard socket, not a loopback one, and OAuth plus `/mcp` carry
    /// plaintext bearer credentials. Only a socket whose bound address is
    /// loopback serves them.
    pub fn for_bind(addr: std::net::SocketAddr) -> Self {
        if addr.ip().is_loopback() {
            Self::Loopback
        } else {
            Self::ExtraBind
        }
    }

    /// Whether this listener serves `/webhooks/{secret}`.
    ///
    /// Only the binds the operator named do. The tailnet address and the LAN
    /// listener carry the encrypted session routes only, so a webhook secret
    /// never leaves the listeners the operator chose.
    pub fn serves_webhooks(self) -> bool {
        matches!(self, Self::Loopback | Self::ExtraBind)
    }

    /// The router this listener serves.
    ///
    /// Every decision comes from the address the listener actually bound, not
    /// from the flag that created it: `--bind 0.0.0.0` is still the primary
    /// listener, but it is not a loopback address, so [`for_bind`] makes it an
    /// `ExtraBind` and it serves no OAuth. `/mcp` is mounted there behind the
    /// loopback guard, so a harness on this machine keeps its tools while a
    /// network peer is refused. [`operator_router`] still mounts the direct
    /// guest routes for a wildcard bind, because its loopback connection is the
    /// same socket.
    ///
    /// [`for_bind`]: ListenerKind::for_bind
    pub fn router(self, state: AppState, bound: SocketAddr) -> Router {
        match self {
            Self::Loopback => router(state),
            Self::ExtraBind => operator_router(state, bound),
            Self::Tailnet => core_router(state),
            Self::NetworkAccess => network_router(state),
        }
    }
}

/// Builds the daemon router served by the loopback listener.
///
/// This is the router that carries OAuth, `/mcp` and the direct guest routes:
/// a redirect that finishes on `localhost` is the only one the daemon admits,
/// the MCP endpoint carries bearer tokens, and a guest link is a bearer token
/// in a URL. An operator-named bind that is not loopback serves the routes that
/// are safe there (liveness, the typed socket, webhooks and, through a
/// loopback connection, the guest page) through [`operator_router`]; a tailnet
/// or LAN listener serves even less.
///
/// `/secure` is always registered so a remote client gets a clear "not enabled"
/// response instead of a 404, while plain WebSocket access stays loopback-only
/// (ADR-009).
pub fn router(state: AppState) -> Router {
    let outside = Arc::clone(&state.outside);
    let mcp = mcp_router(state.clone());
    core_routes()
        .route("/loopback-proof", get(loopback_proof))
        .route(crate::cli::theme::PATH, post(cli_appearance::handle))
        .route("/webhooks/{secret}", post(webhook_post))
        .route("/webhooks/workflows/{secret}", post(workflow_webhook_post))
        .merge(guest_router())
        .with_state(state)
        .merge(mcp)
        .merge(crate::mcp_server::router(outside))
}

/// The `/mcp` route every loopback-serving listener mounts.
///
/// It carries bearer tokens for harness sessions and for outside agents, so it
/// is guarded like the OAuth routes: only this daemon's own page and a loopback
/// peer may reach it. The operator router mounts this too, so a wildcard or LAN
/// bind still lets harness sessions on this machine reach their tools while a
/// peer from the network is refused.
fn mcp_router(state: AppState) -> Router {
    let outside = Arc::clone(&state.outside);
    Router::new()
        .route(
            "/mcp",
            get(mcp_http_get)
                .post(mcp_http_post)
                .delete(mcp_http_delete),
        )
        // `DELETE /mcp` ends a grant, so it shares the aggregate bucket the
        // OAuth mutations use. Only that method is counted; a POST is a tool
        // call and has its own per-client limit.
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&outside),
            crate::mcp_server::http::aggregate_guard,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&outside),
            crate::mcp_server::http::loopback_guard,
        ))
        .with_state(state)
}

/// The router an operator-named bind that is not loopback serves.
///
/// It carries the webhook endpoint because the operator chose where it
/// listens, and `/mcp` behind the loopback guard so a harness session on this
/// machine keeps its tools when the daemon is bound to the wildcard or a LAN
/// address. It never carries OAuth: the redirect and the authorization store
/// stay on the loopback listener. `/secure` is always registered so a remote
/// client gets a clear "not enabled" response instead of a 404, while plain
/// WebSocket access stays loopback-only (ADR-009). Direct guest routes are
/// mounted only where the bound address can answer this machine: the wildcard
/// address, whose loopback connection is the same socket. The guest handlers
/// repeat the check on the peer address, so a wildcard bind still refuses a LAN
/// peer.
fn operator_router(state: AppState, bound: SocketAddr) -> Router {
    let app = core_routes()
        .route("/webhooks/{secret}", post(webhook_post))
        .route("/webhooks/workflows/{secret}", post(workflow_webhook_post));
    let app = if serves_direct_guest(bound) {
        // These handlers each require a loopback peer, including when
        // the local CLI reaches this socket via a wildcard bind.
        app.route("/loopback-proof", get(loopback_proof))
            .route(crate::cli::theme::PATH, post(cli_appearance::handle))
            .merge(guest_router())
    } else {
        app
    };
    app.with_state(state.clone()).merge(mcp_router(state))
}

/// Whether an address is this machine's own loopback.
///
/// Every address in `127.0.0.0/8` and `::1` qualifies, and an IPv4-mapped
/// address counts as the IPv4 address it names. Listener selection and guest
/// URL validation both use this one rule, so a daemon bound to `127.0.0.2`
/// serves its guest page and a link to it is accepted.
pub(crate) fn is_loopback_ip(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// Whether a listener bound to `bound` may serve the direct guest routes.
///
/// A direct guest link is a bearer token in a URL over plaintext HTTP, so the
/// socket must be one only this machine can reach: a loopback bind, or the
/// wildcard address, whose loopback connection is the same socket. The guest
/// handlers repeat the check on the peer address, so a wildcard bind still
/// refuses a LAN peer. A concrete non-loopback bind has no direct guest path;
/// Connect is the way to share from there. The address is canonicalised first,
/// so an IPv4-mapped bind such as `[::ffff:127.0.0.1]` is judged as the IPv4
/// loopback it names.
fn serves_direct_guest(bound: SocketAddr) -> bool {
    let ip = bound.ip().to_canonical();
    is_loopback_ip(ip) || ip.is_unspecified()
}

/// The loopback URL a listener's direct guest routes answer on, when it has any.
///
/// A wildcard bind answers a loopback connection on the same port, so the link
/// names `127.0.0.1` for an unspecified IPv4 bind and `[::1]` for an IPv6
/// loopback or unspecified bind. An IPv4-mapped bind names the IPv4 address it
/// really bound, because that is where the socket answers. A concrete
/// non-loopback bind has no direct path at all.
pub(crate) fn direct_guest_base(bound: SocketAddr) -> Option<String> {
    if !serves_direct_guest(bound) {
        return None;
    }
    let host = match bound.ip().to_canonical() {
        IpAddr::V4(ip) if ip.is_loopback() => ip.to_string(),
        IpAddr::V4(_) => "127.0.0.1".to_owned(),
        IpAddr::V6(ip) if ip.is_loopback() => "[::1]".to_owned(),
        IpAddr::V6(_) => "[::1]".to_owned(),
    };
    Some(format!("http://{host}:{}/guest", bound.port()))
}

/// Whether a peer is this machine, including an IPv4-mapped address.
///
/// A dual-stack `[::]` bind reports an IPv4 connection as `::ffff:127.0.0.1`,
/// which is not itself a loopback address. Canonicalizing first makes that
/// connection the loopback peer it really is.
fn peer_is_loopback(peer: SocketAddr) -> bool {
    is_loopback_ip(peer.ip())
}

/// Every route except the webhook endpoint.
///
/// The tailnet address serves this so the typed socket still works there while
/// a webhook bearer path does not.
fn core_router(state: AppState) -> Router {
    core_routes().with_state(state)
}

/// The route table before a state is attached.
///
/// OAuth and `/mcp` are added by [`router`] only, so a listener that should not
/// serve them cannot accidentally get them.
fn core_routes() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/ws", get(ws_handler))
        .route("/secure", get(secure_handler))
        .route("/secure-mcp", get(secure_mcp_handler))
}

/// Router for the network listener: liveness and the encrypted routes.
///
/// Plaintext `/ws` is deliberately absent, so a device on the LAN cannot open
/// an unencrypted session even if it learns the access token. `/mcp` is absent
/// too: the hub endpoint carries a bearer token and stays loopback-only, and so
/// do the OAuth routes, because a redirect that finishes on `localhost` is the
/// only one the daemon admits.
///
/// Guest routes are absent for the same reason a plaintext `/ws` is: a guest
/// link is a bearer token in a URL, and serving it over a LAN listener would
/// put that token on the network in the clear. Direct links live on loopback
/// only; a teammate on another machine reaches the link through Connect.
pub fn network_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/secure", get(secure_handler))
        .route("/secure-mcp", get(secure_mcp_handler))
        .with_state(state)
}

/// Capacity of a guest message body, including base64 overhead.
const GUEST_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// Routes the guest page reads.
///
/// A message carries up to 10 MB of files, which is about 13.4 MB as base64 in
/// JSON, so these routes raise axum's default body limit for themselves.
fn guest_router() -> Router<AppState> {
    Router::new()
        .route("/guest/{token}", get(guest_page_handler))
        .route("/guest/{token}/state", get(guest_state_handler))
        .route(
            "/guest/{token}/state/{since}",
            get(guest_state_since_handler),
        )
        .route("/guest/{token}/messages", post(guest_message_handler))
        .route("/guest/{token}/blob/{id}", get(guest_blob_handler))
        .layer(DefaultBodyLimit::max(GUEST_BODY_LIMIT))
}

/// Streamable-HTTP MCP endpoint for harness sessions (ADR-006).
async fn mcp_http_post(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if crate::mcp_server::outside::is_outside_request(&headers) {
        return state.outside.handle_mcp(headers, body).await;
    }
    crate::mcp::http_post(state.mcp.http_state(), headers, body).await
}

async fn mcp_http_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if crate::mcp_server::outside::is_outside_request(&headers) {
        return crate::mcp_server::http::outside_get(&state.outside, headers).await;
    }
    crate::mcp::http_get(state.mcp.http_state()).await
}

async fn mcp_http_delete(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if crate::mcp_server::outside::is_outside_request(&headers) {
        return crate::mcp_server::http::outside_delete(&state.outside, headers).await;
    }
    crate::mcp::http_delete(state.mcp.http_state(), headers).await
}

// ---------------------------------------------------------------------------
// Guest links (ADR-044)
// ---------------------------------------------------------------------------

/// The guest page for one link token.
async fn guest_page_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = guest_peer_refused(peer) {
        return response;
    }
    guest_exchange(
        &state,
        crate::guest::Method::Get,
        format!("/guest/{token}"),
        None,
        &headers,
        Vec::new(),
    )
    .await
}

/// The guest snapshot, with history from the start.
async fn guest_state_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = guest_peer_refused(peer) {
        return response;
    }
    guest_exchange(
        &state,
        crate::guest::Method::Get,
        format!("/guest/{token}/state"),
        None,
        &headers,
        Vec::new(),
    )
    .await
}

/// The guest snapshot after one sequence.
async fn guest_state_since_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((token, since)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = guest_peer_refused(peer) {
        return response;
    }
    guest_exchange(
        &state,
        crate::guest::Method::Get,
        format!("/guest/{token}/state/{since}"),
        None,
        &headers,
        Vec::new(),
    )
    .await
}

/// One guest message with its files.
///
/// The link and its browser binding are checked from the headers *before* the
/// body is read: an unauthenticated upload is refused without buffering it.
async fn guest_message_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    if let Some(response) = guest_peer_refused(peer) {
        return response;
    }
    let input = guest_input(
        crate::guest::Method::Post,
        format!("/guest/{token}/messages"),
        None,
        &headers,
        Vec::new(),
    );
    if let Err(output) = state.guest.check_submission(&input).await {
        return guest_output(output);
    }
    let body = match read_guest_body(body, GUEST_BODY_LIMIT).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    // The submission runs in its own task. A browser that disconnects while
    // the row is being written must not cancel it half-way: that would leave a
    // `reserving` row, its files and its quota behind until the next restart.
    let guest = Arc::clone(&state.guest);
    let task = tokio::spawn(async move {
        let mut input = input;
        input.body = body;
        guest.handle(input).await
    });
    match task.await {
        Ok(output) => guest_output(output),
        Err(error) => guest_output(crate::guest::GuestHttpOutput::text(
            500,
            &format!("The message could not be submitted: {error}"),
        )),
    }
}

/// One attachment the thread shows.
async fn guest_blob_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((token, id)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = guest_peer_refused(peer) {
        return response;
    }
    // Forward the value unchanged: the guest surface decides what `1` and `0`
    // mean, and a bare `?thumbnail=0` must not turn into a thumbnail request.
    let suffix = query
        .get("thumbnail")
        .map(|value| format!("?thumbnail={value}"))
        .unwrap_or_default();
    guest_exchange(
        &state,
        crate::guest::Method::Get,
        format!("/guest/{token}/blob/{id}{suffix}"),
        None,
        &headers,
        Vec::new(),
    )
    .await
}

/// Refuses a direct guest request from a peer that is not this machine.
///
/// The direct routes are mounted only on a loopback or wildcard bind, but a
/// wildcard socket also accepts LAN peers. This is the second guard, the same
/// one `/ws` makes. It answers 404 like an unmounted route: a network peer
/// must not be able to confirm that a guest path exists.
fn guest_peer_refused(peer: SocketAddr) -> Option<Response> {
    (!peer_is_loopback(peer))
        .then(|| guest_output(crate::guest::GuestHttpOutput::text(404, "Not found.")))
}

/// Runs one exchange through the guest surface and renders its answer.
pub(crate) async fn guest_exchange(
    state: &AppState,
    method: crate::guest::Method,
    path: String,
    public_prefix: Option<String>,
    headers: &HeaderMap,
    body: Vec<u8>,
) -> Response {
    let output = state
        .guest
        .handle(guest_input(method, path, public_prefix, headers, body))
        .await;
    guest_output(output)
}

/// Builds the guest surface's input from request headers.
pub(crate) fn guest_input(
    method: crate::guest::Method,
    path: String,
    public_prefix: Option<String>,
    headers: &HeaderMap,
    body: Vec<u8>,
) -> crate::guest::GuestHttpInput {
    let cookie = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(guest_cookie);
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    crate::guest::GuestHttpInput {
        method,
        path,
        public_prefix,
        cookie,
        content_type: header("content-type"),
        origin: header("origin"),
        host: header("host"),
        fetch_site: header("sec-fetch-site"),
        body,
    }
}

/// Reads a guest request body, refusing it as soon as it passes the limit.
async fn read_guest_body(body: axum::body::Body, limit: usize) -> Result<Vec<u8>, Box<Response>> {
    use futures::StreamExt as _;
    let mut stream = body.into_data_stream();
    let mut buffer = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return Err(Box::new(guest_output(crate::guest::GuestHttpOutput::text(
                400,
                "The message body could not be read.",
            ))));
        };
        if buffer.len().saturating_add(chunk.len()) > limit {
            return Err(Box::new(guest_output(crate::guest::GuestHttpOutput::text(
                413,
                "A message holds at most 10 MB of files.",
            ))));
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer)
}

/// Extracts the guest cookie from a `Cookie` header.
pub(crate) fn guest_cookie(header: &str) -> Option<String> {
    header.split(';').find_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == rein_protocol::GUEST_COOKIE).then(|| value.to_owned())
    })
}

/// Turns a guest answer into an HTTP response.
pub(crate) fn guest_output(output: crate::guest::GuestHttpOutput) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(output.content_type),
    );
    for (name, value) in output.headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::try_from(name),
            axum::http::HeaderValue::try_from(value),
        ) {
            headers.insert(name, value);
        }
    }
    if let Some(cookie) = output.set_cookie
        && let Ok(value) = axum::http::HeaderValue::try_from(cookie)
    {
        headers.insert(axum::http::header::SET_COOKIE, value);
    }
    (
        StatusCode::from_u16(output.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        headers,
        output.body,
    )
        .into_response()
}

/// One webhook delivery.
///
/// The path is the secret, the method is POST (axum answers every other method
/// with 405), and the body is capped below. The path is checked and a rate
/// slot taken *before* the body is read, the query is parsed or the headers
/// are copied, so a wrong path costs no body read. The run starts on its own
/// task, so a harness that takes seconds to start never delays the 202.
async fn webhook_post(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    serve_webhook_request(&state.schedules, secret, request).await
}

/// The webhook handler's logic, without axum's shared state.
///
/// Exposed to the crate so a test can hand it a body that fails if it is ever
/// read and prove a wrong path is refused before that happens.
pub(crate) async fn serve_webhook_request(
    schedules: &crate::schedules::ScheduleService,
    secret: String,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    let admission = match schedules.begin_webhook(&secret).await {
        crate::schedules::WebhookStart::Start(admission) => *admission,
        crate::schedules::WebhookStart::NotFound => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "no webhook task owns this path" })),
            )
                .into_response();
        }
        crate::schedules::WebhookStart::RateLimited => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "too many deliveries; try again later" })),
            )
                .into_response();
        }
        crate::schedules::WebhookStart::Rejected(reason) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))).into_response();
        }
    };

    // Only now read the request: the secret is known good and a delivery slot
    // is held.
    let query: std::collections::BTreeMap<String, String> = request
        .uri()
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let headers = request
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_ascii_lowercase(), value.to_owned()))
        })
        .collect();
    let body = match axum::body::to_bytes(request.into_body(), MAX_WEBHOOK_BODY_BYTES + 1).await {
        Ok(body) if body.len() <= MAX_WEBHOOK_BODY_BYTES => {
            String::from_utf8_lossy(&body).into_owned()
        }
        Ok(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "the body is larger than the webhook allows" })),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "the body is larger than the webhook allows" })),
            )
                .into_response();
        }
    };
    let request = crate::schedules::WebhookRequest {
        method: "POST".to_owned(),
        path: format!("{}{secret}", crate::schedules::WEBHOOK_PREFIX),
        query,
        headers,
        body,
        secret: Some(secret),
    };
    // Once the body is complete, a disconnect must not cancel admission
    // between reserving the task and saving its launch. Dropping this
    // handle leaves the delivery running through dispatch or refusal.
    let schedules = schedules.clone();
    let delivery = tokio::spawn(async move { schedules.deliver_webhook(admission, request).await });
    match delivery.await.unwrap_or_else(|error| {
        tracing::error!(%error, "webhook delivery task failed");
        crate::schedules::WebhookOutcome::Unavailable
    }) {
        crate::schedules::WebhookOutcome::Accepted => {
            (StatusCode::ACCEPTED, Json(json!({ "status": "accepted" }))).into_response()
        }
        // Accepted, so the sender does not send it again.
        crate::schedules::WebhookOutcome::Filtered => (
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "ignored",
                "reason": "the delivery does not match the task's filters",
            })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::Skipped => (
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "skipped",
                "reason": "another run of this task is starting or still working",
            })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::Held => (
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "skipped",
                "reason": "the task is waiting for recovery",
            })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "could not save this launch; try again later" })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no webhook task owns this path" })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::RateLimited => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many deliveries; try again later" })),
        )
            .into_response(),
        crate::schedules::WebhookOutcome::Rejected(reason) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))).into_response()
        }
    }
}

/// One workflow webhook delivery (ADR-152).
///
/// Same shape as a scheduled task's: the secret path is checked and a rate
/// slot taken before the body is read, the body is capped, and the answer is
/// 202 as soon as the run is recorded. A run that cannot start (the workflow
/// is full) answers 429 so a sender retries later.
async fn workflow_webhook_post(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    serve_workflow_webhook(&state.workflows, secret, request).await
}

/// The workflow webhook handler's logic, without axum's shared state.
pub(crate) async fn serve_workflow_webhook(
    workflows: &crate::workflows::WorkflowService,
    secret: String,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    let workflow = match workflows.begin_webhook(&secret).await {
        crate::workflows::WebhookStart::Start(workflow) => workflow,
        crate::workflows::WebhookStart::NotFound => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "no workflow owns this path" })),
            )
                .into_response();
        }
        crate::workflows::WebhookStart::RateLimited => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "too many deliveries; try again later" })),
            )
                .into_response();
        }
    };
    let query: std::collections::BTreeMap<String, String> = request
        .uri()
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let headers = request
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_ascii_lowercase(), value.to_owned()))
        })
        .collect();
    let body = match axum::body::to_bytes(request.into_body(), MAX_WEBHOOK_BODY_BYTES + 1).await {
        Ok(body) if body.len() <= MAX_WEBHOOK_BODY_BYTES => {
            String::from_utf8_lossy(&body).into_owned()
        }
        _ => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "the body is larger than the webhook allows" })),
            )
                .into_response();
        }
    };
    let request = crate::schedules::WebhookRequest {
        method: "POST".to_owned(),
        path: format!("{}{secret}", crate::workflows::WEBHOOK_PREFIX),
        query,
        headers,
        body,
        secret: Some(secret),
    };
    match workflows.deliver_webhook(&workflow, &request).await {
        Ok(run) => (
            StatusCode::ACCEPTED,
            Json(json!({ "status": "accepted", "run": run.run_id.0 })),
        )
            .into_response(),
        Err(crate::workflows::WorkflowError::Conflict(reason)) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": reason })),
        )
            .into_response(),
        Err(
            crate::workflows::WorkflowError::Off | crate::workflows::WorkflowError::NotFound(_),
        ) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no workflow owns this path" })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Owner half of cross-machine MCP sharing (ADR-006).
///
/// The peer authenticates with the same Noise identity it uses for `/secure`;
/// the hub then applies the `server -> machine` grant and audits each call.
async fn secure_mcp_handler(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    let Some(service) = state.secure.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "the secure transport is not enabled on this daemon",
            })),
        )
            .into_response();
    };
    let mcp = Arc::clone(&state.mcp);
    ws.on_upgrade(move |socket| async move {
        let link = Box::new(WsLink { socket });
        mcp.serve_secure_mcp(service, link).await;
    })
}

/// Covers the handoff from the connection to a worker, including time
/// waiting for an earlier save. A cancelled request releases its count too.
struct ActiveRequest(Arc<AtomicU64>);

impl AppState {
    fn track_request(&self, body: &ClientRequest) -> Option<ActiveRequest> {
        if body.required_scope() == PairScope::View {
            return None;
        }
        self.active_requests.fetch_add(1, Ordering::SeqCst);
        Some(ActiveRequest(Arc::clone(&self.active_requests)))
    }
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Unauthenticated liveness response.
pub async fn healthz(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    if query.get("probe").is_some_and(|probe| probe == "1") {
        return Json(json!({ "status": "ok", "version": crate::version() }));
    }
    let threads = state.manager.list_threads(&Default::default()).await.len();
    let (active_turns, session_work) = state.manager.active_turns_and_session_work().await;
    let running_installs = state.harness_versions.machine_installs().in_flight();
    let open_terminals = state.terminals.running_count();
    // Keep the actual turn count for diagnostics. A session can outlive
    // its turn, and a clone or workflow command may have no turn at all.
    let restart_idle = active_turns == 0
        && !session_work
        && running_installs == 0
        && open_terminals == 0
        && !state.subagents.has_pending_work().await
        && !state.workflows.has_drivers()
        && !state.schedules.starting_run()
        && !state.projects.cloning()
        && !state.import.importing()
        && !state.host_updates.busy()
        && !state.thread_starts.any_running()
        && !state.message_sends.any_running()
        && state.active_requests.load(Ordering::SeqCst) == 0;
    Json(json!({
        "status": "ok",
        "version": crate::version(),
        "threads": threads,
        "active_turns": active_turns,
        "running_installs": running_installs,
        "open_terminals": open_terminals,
        "restart_idle": restart_idle,
        "uptime_ms": state.started.elapsed().as_millis() as u64,
    }))
}

/// Computes RFC 2104 HMAC-SHA256 and encodes the 32-byte tag as lowercase hex.
pub(crate) fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    const BLOCK: usize = 64;
    let mut key_block = [0_u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36_u8; BLOCK];
    let mut opad = [0x5c_u8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let tag = outer.finalize();

    let mut out = String::with_capacity(64);
    for byte in tag {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Both ends of an accepted connection, as the daemon's own socket has them.
#[derive(Clone, Copy, Debug)]
struct ConnectionEnds {
    peer: SocketAddr,
    /// The address the peer reached, which a wildcard bind does not say.
    local: Option<SocketAddr>,
}

impl Connected<serve::IncomingStream<'_, TcpListener>> for ConnectionEnds {
    fn connect_info(stream: serve::IncomingStream<'_, TcpListener>) -> Self {
        // Runs once per accepted socket, before it serves anything. Nagle's
        // algorithm would hold a small frame until the last one is acked.
        let _ = stream.io().set_nodelay(true);
        Self {
            peer: *stream.remote_addr(),
            local: stream.io().local_addr().ok(),
        }
    }
}

/// Gives the handlers the peer address they ask for by its plain type.
async fn with_peer_address(
    ConnectInfo(ends): ConnectInfo<ConnectionEnds>,
    mut request: Request,
) -> Request {
    request.extensions_mut().insert(ConnectInfo(ends.peer));
    request
}

/// Signs a loopback proof for the one TCP connection it is given on.
///
/// `proof` is the `rein-loopback-proof-v1` tag, which covers everything else in
/// the answer. A program that took the daemon's port can pass a challenge on to
/// the real daemon, but only over a connection of its own: its two addresses
/// differ from the ones the client sees, so the tag it gets back is no use.
pub(crate) fn connection_proof(
    token: &[u8],
    nonce: &str,
    client: SocketAddr,
    daemon: SocketAddr,
    proof: &str,
) -> String {
    // A dual-stack socket names an IPv4 peer as `::ffff:127.0.0.1`.
    let plain = |addr: SocketAddr| SocketAddr::new(addr.ip().to_canonical(), addr.port());
    hmac_sha256_hex(
        token,
        format!(
            "rein-loopback-proof-v2:{nonce}:{}>{}:{proof}",
            plain(client),
            plain(daemon)
        )
        .as_bytes(),
    )
}

/// Loopback-only challenge/response identity proof (ADR-179).
///
/// Proves that the listener on `127.0.0.1:<port>` possesses this daemon's local
/// access token and journal id before a client discloses the bearer token on
/// `/ws` (initial connect or automatic redial). Never exposes the token itself.
///
/// `proof` alone says that a daemon answered, not that it is the other end of
/// the client's connection. `connection_proof` says that too, for a client that
/// goes on to use the same connection.
async fn loopback_proof(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    ends: Option<Extension<ConnectInfo<ConnectionEnds>>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !peer_is_loopback(peer) {
        return (
            StatusCode::FORBIDDEN,
            Json(ProtoError::new(
                ProtoErrorCode::Unauthorized,
                "the loopback proof endpoint is loopback-only",
                "Connect locally over loopback",
            )),
        )
            .into_response();
    }

    let Some(nonce) = query.get("nonce").map(String::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing nonce" })),
        )
            .into_response();
    };
    if nonce.len() < 16 || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid nonce" })),
        )
            .into_response();
    }

    let token = match state.tokens.load() {
        Ok(Some(tok)) => tok,
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "access token unavailable" })),
            )
                .into_response();
        }
    };
    let Some(journal_id) = state.manager.journal_id().await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "journal id unavailable" })),
        )
            .into_response();
    };

    let active_turns = state.manager.active_turn_count().await;
    let running_installs = state.harness_versions.machine_installs().in_flight();
    let version = crate::version();
    let uptime_ms = state.started.elapsed().as_millis() as u64;
    // Include the exact observation used for the desktop's idle decision.
    let payload = format!(
        "rein-loopback-proof-v1:{nonce}:{journal_id}:{version}:{active_turns}:{running_installs}:{uptime_ms}"
    );
    let proof = hmac_sha256_hex(token.as_bytes(), payload.as_bytes());
    let mut answer = json!({
        "status": "ok",
        "version": version,
        "journal_id": journal_id,
        "active_turns": active_turns,
        "running_installs": running_installs,
        "uptime_ms": uptime_ms,
        "proof": proof,
    });
    if let Some(Extension(ConnectInfo(ends))) = ends
        && let Some(local) = ends.local
    {
        answer["connection_proof"] =
            connection_proof(token.as_bytes(), nonce, ends.peer, local, &proof).into();
    }
    (StatusCode::OK, Json(answer)).into_response()
}

async fn ws_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Plain WebSocket is unencrypted. It is only allowed on loopback; every
    // remote path must use `/secure`, where Noise authenticates and encrypts.
    if !peer_is_loopback(peer) {
        return (
            StatusCode::FORBIDDEN,
            Json(ProtoError::new(
                ProtoErrorCode::Unauthorized,
                "the plain WebSocket endpoint is loopback-only",
                "Connect remotely over /secure, which requires the Noise handshake",
            )),
        )
            .into_response();
    }

    let protocol_header = headers
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok());

    let grant = match authorize(
        &state.tokens,
        query.get("token").map(String::as_str),
        protocol_header,
    ) {
        Ok(grant) => grant,
        Err(error) => return (StatusCode::UNAUTHORIZED, Json(error)).into_response(),
    };

    let upgrade = match grant.protocol {
        // Echo one of the offered subprotocols, which browsers require before
        // they accept the socket. `bearer, <token>` echoes `bearer`; the
        // `bearer.<token>` shape echoes the exact offered value.
        Some(protocol) => ws.protocols([protocol]),
        None => ws,
    };
    // The token was checked above, on a loopback peer: the same trust
    // boundary as an encrypted session (ADR-151).
    upgrade.on_upgrade(move |socket| {
        handle_socket(socket, state, SessionOrigin::local_authenticated(), None)
    })
}

/// Upgrades to the Noise-encrypted multipath transport.
///
/// A client dials this route on every candidate path; each socket gets a fresh
/// handshake (ADR-010) and is bound to the logical session named in the packet
/// header. The decrypted application frames then flow through the same
/// [`handle_socket`] loop as plain WebSocket traffic.
async fn secure_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(service) = state.secure.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "the secure transport is not enabled on this daemon",
            })),
        )
            .into_response();
    };
    // An SSH pairing's secret pairs only a peer on loopback, where the SSH
    // forward ends (ADR-142); a LAN or tailnet peer is refused it.
    let origin = if peer_is_loopback(peer) {
        rein_transport::server::LinkOrigin::Loopback
    } else {
        rein_transport::server::LinkOrigin::Remote
    };
    // Optional plain `Noise_IK` message 1 piggybacked on the HTTP upgrade
    // (`x-rein-handshake` header for native clients, or `?hs=<hex>` query param
    // for browser WebSockets) so upgrade and handshake share one RTT (ADR-178).
    // Bounded to 4 KiB hex to prevent oversized allocations.
    let decode_upgrade_hs = |text: &str| -> Option<Vec<u8>> {
        if text.is_empty() || text.len() > 4096 {
            return None;
        }
        let bytes = hex::decode(text).ok()?;
        let packet = rein_transport::wire::Packet::decode(&bytes).ok()?;
        (packet.kind == rein_transport::wire::PacketKind::Handshake).then_some(bytes)
    };
    let header_packet = headers
        .get(rein_transport::wire::HANDSHAKE_UPGRADE_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(decode_upgrade_hs);
    let (initial_packet, from_query) = match header_packet {
        Some(bytes) => (Some(bytes), false),
        None => match query.get("hs").and_then(|value| decode_upgrade_hs(value)) {
            Some(bytes) => (Some(bytes), true),
            None => (None, false),
        },
    };
    let accepted_upgrade_hs = initial_packet.is_some();
    let mut response = ws.on_upgrade(move |socket| async move {
        let link: Box<dyn rein_transport::server::Link> = if from_query {
            Box::new(DropDuplicateInitialLink {
                inner: WsLink { socket },
                expected: initial_packet.clone(),
            })
        } else {
            Box::new(WsLink { socket })
        };
        match service
            .accept_with_initial_packet(link, origin, initial_packet)
            .await
        {
            Ok(AcceptOutcome::New(handle)) => {
                if refuse_peer_daemon(&state, &handle.device) {
                    handle.into_parts().0.close();
                    return;
                }
                let mut origin = SessionOrigin::secure(handle.device);
                origin.device_id = state.devices.device_for_key(&handle.device);
                let (sender, frames) = handle.into_parts();
                let bulk = Some(sender.clone());
                handle_socket(SecureSocket { sender, frames }, state, origin, bulk).await;
            }
            // The path attached to a live session. Its application loop is
            // already running, so there is nothing to start here: returning
            // drops the raw socket and leaves the path task to drive it.
            Ok(AcceptOutcome::Resumed { session_id }) => {
                tracing::debug!(
                    session = %hex::encode(session_id),
                    "secure session resumed on a new path"
                );
            }
            Err(error) => tracing::warn!(%error, "secure transport handshake failed"),
        }
    });
    if accepted_upgrade_hs && response.status() == StatusCode::SWITCHING_PROTOCOLS {
        response.headers_mut().insert(
            HeaderName::from_static(rein_transport::wire::HANDSHAKE_UPGRADE_HEADER),
            HeaderValue::from_static("1"),
        );
    }
    response
}

/// Whether `key` is a registered peer daemon. Peer daemons authenticate on
/// `/secure-mcp` only: on the client protocol route they get no session at all,
/// whatever the allowlist says.
fn refuse_peer_daemon(state: &AppState, key: &[u8; rein_transport::keys::KEY_LEN]) -> bool {
    let peer = state
        .devices
        .authorization(key)
        .is_some_and(|auth| auth.role == crate::remote::Role::Host);
    if peer {
        tracing::warn!(
            key = %hex::encode(key),
            "refused a peer daemon key on the client route; peers may only use /secure-mcp"
        );
    }
    peer
}

/// Runs one accepted secure session through the normal protocol loop.
///
/// Both `/secure` and the relay connector call this, so a relayed session is
/// indistinguishable from a direct one after the Noise handshake. `origin`
/// carries the authenticated device identity for the audit trail.
pub(crate) async fn serve_secure_link(
    service: Arc<SecureService>,
    link: Box<dyn rein_transport::server::Link>,
    state: AppState,
    origin: SessionOrigin,
) {
    match service.accept(link).await {
        Ok(AcceptOutcome::New(handle)) => {
            if refuse_peer_daemon(&state, &handle.device) {
                handle.into_parts().0.close();
                return;
            }
            // Identity is the key the Noise handshake authenticated. A device id
            // the relay put in its open frame is only a claim: it is replaced by
            // the registry's answer for that key, even when they disagree.
            let mut origin = origin;
            origin.device_key = Some(handle.device);
            origin.device_id = state.devices.device_for_key(&handle.device);
            let (sender, frames) = handle.into_parts();
            let bulk = Some(sender.clone());
            handle_socket(SecureSocket { sender, frames }, state, origin, bulk).await;
        }
        Ok(AcceptOutcome::Resumed { session_id }) => {
            tracing::debug!(
                session = %hex::encode(session_id),
                "secure session resumed on a new path"
            );
        }
        Err(error) => tracing::warn!(%error, "secure transport handshake failed"),
    }
}

/// Adapts an axum WebSocket to the transport's packet-oriented [`Link`].
struct WsLink {
    socket: WebSocket,
}

#[async_trait::async_trait]
impl Link for WsLink {
    async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
        self.socket
            .send(Message::Binary(packet.into()))
            .await
            .map_err(|error| LinkError::Transport(error.to_string()))
    }

    async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        loop {
            match self.socket.recv().await {
                Some(Ok(Message::Binary(bytes))) => return Ok(Some(bytes.to_vec())),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                // Text/ping frames are not transport packets; keep reading.
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(LinkError::Transport(error.to_string())),
            }
        }
    }
}

/// Drops at most one leading binary frame that matches the `?hs=` upgrade
/// query parameter byte-for-byte, so browser WebSockets can safely send the
/// same message 1 on `onopen` for 2.7.0 compatibility (ADR-178).
struct DropDuplicateInitialLink {
    inner: WsLink,
    expected: Option<Vec<u8>>,
}

#[async_trait::async_trait]
impl Link for DropDuplicateInitialLink {
    async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
        self.inner.send_packet(packet).await
    }

    async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        let Some(packet) = self.inner.recv_packet().await? else {
            return Ok(None);
        };
        if let Some(expected) = self.expected.take()
            && packet == expected
        {
            return self.inner.recv_packet().await;
        }
        Ok(Some(packet))
    }
}

/// Presents an established secure session as a `Sink`/`Stream` of WebSocket
/// messages, so [`handle_socket`] is reused unchanged.
struct SecureSocket {
    sender: SessionSender,
    frames: mpsc::Receiver<AppFrame>,
}

impl Stream for SecureSocket {
    type Item = Result<Message, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.frames.poll_recv(cx) {
            Poll::Ready(Some(frame)) => Poll::Ready(Some(Ok(if frame.binary {
                Message::Binary(frame.payload.into())
            } else {
                Message::Text(String::from_utf8_lossy(&frame.payload).into_owned().into())
            }))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Sink<Message> for SecureSocket {
    type Error = std::io::Error;

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        let frame = match item {
            Message::Text(text) => AppFrame::text(text.as_str()),
            Message::Binary(bytes) => AppFrame::binary(bytes.to_vec()),
            // The secure transport carries its own liveness pings; a WebSocket
            // ping from the application layer has no equivalent here.
            Message::Ping(_) | Message::Pong(_) => return Ok(()),
            Message::Close(_) => {
                this.sender.close();
                return Ok(());
            }
        };
        this.sender
            .send(frame)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut().sender.close();
        Poll::Ready(Ok(()))
    }
}

/// A request's authority, rechecked after waits. Never capture the writer's
/// sender here: an item in its own queue would keep the socket alive.
#[derive(Clone)]
pub struct Permission(Arc<GrantCheck>);

struct GrantCheck {
    check: Box<dyn Fn() -> Result<(), ProtoError> + Send + Sync>,
    changes: Option<watch::Receiver<u64>>,
}

tokio::task_local! {
    static REQUEST_PERMISSION: Option<Permission>;
}

/// Recheck the initiating request at the point of mutation. Services also run
/// outside client requests, for example during scheduled workspace cleanup.
pub(crate) fn check_effect() -> Result<(), ProtoError> {
    REQUEST_PERMISSION
        .try_with(|p| p.as_ref().map_or(Ok(()), Permission::check))
        .unwrap_or(Ok(()))
}

/// Preserve the caller of each item in an ordered input queue.
pub(crate) fn current_permission() -> Option<Permission> {
    REQUEST_PERMISSION.try_with(Clone::clone).ok().flatten()
}

fn spawn_checked(work: impl Future<Output = ()> + Send + 'static) {
    tokio::spawn(checked_task(current_permission(), async move {
        if check_effect().is_ok() {
            work.await;
        }
    }));
}

/// Carry the initiating request across a blocking-pool handoff.
pub(crate) fn checked_worker<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let permission = current_permission();
    move || REQUEST_PERMISSION.sync_scope(permission, work)
}

pub(crate) async fn checked_task<T>(
    permission: Option<Permission>,
    work: impl Future<Output = T>,
) -> T {
    let checked = rein_forge::with_request_check(
        || check_effect().map_err(|e| rein_forge::ForgeError::Conflict(e.message)),
        work,
    );
    REQUEST_PERMISSION.scope(permission, checked).await
}

impl Permission {
    pub(crate) fn new(check: impl Fn() -> Result<(), ProtoError> + Send + Sync + 'static) -> Self {
        Self(Arc::new(GrantCheck {
            check: Box::new(check),
            changes: None,
        }))
    }

    fn stream(
        changes: watch::Receiver<u64>,
        check: impl Fn() -> Result<(), ProtoError> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(GrantCheck {
            check: Box::new(check),
            changes: Some(changes),
        }))
    }

    pub(crate) fn check(&self) -> Result<(), ProtoError> {
        (self.0.check)()
    }
}

/// Release even an idle or credit-starved watch as soon as it loses its scope.
pub(crate) async fn while_authorized(
    permission: Option<Permission>,
    work: impl Future<Output = ()>,
) {
    let Some(grant) = permission else {
        return work.await;
    };
    let revoked = async {
        let mut updates = grant.0.changes.clone();
        while grant.check().is_ok() {
            let Some(changes) = &mut updates else {
                return std::future::pending::<()>().await;
            };
            if changes.changed().await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        biased;
        _ = revoked => {},
        _ = checked_task(Some(grant.clone()),work) => {},
    }
}

impl std::fmt::Debug for Permission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Permission")
    }
}

/// One WebSocket message queued for a connection.
///
/// The writer task owns the socket and turns these into text or binary
/// messages, so terminal viewers can enqueue output without touching the sink.
#[derive(Debug)]
pub enum Outbound {
    /// A JSON protocol frame.
    Text(String),
    /// A framed binary message (PTY output, snapshot, blob chunk or ack).
    Binary(Vec<u8>),
    /// A screen frame that can lose permission in the writer queue.
    Screen(Vec<u8>, Permission),
    /// A preview tunnel's ack, built when the writer sends it (ADR-205).
    TunnelAck(Arc<TunnelAck>),
    /// A JSON frame the daemon composed in bulk: a thread page, the thread
    /// list or a replayed event. Written like [`Outbound::Text`]; on a paired
    /// session it may be compressed before it is sealed, when the client
    /// inflates (ADR-211). Never a live delta, and never a frame that carries
    /// a credential.
    Bulk(String),
    /// A reply bound to the requesting engine, or a download announcement.
    Reply {
        /// Recheck after waiting in the writer queue.
        permission: Option<Permission>,
        /// The serialized response.
        text: String,
        /// The original engine, absent for a plain WebSocket.
        paired: Option<Box<SessionSender>>,
        /// A thread page or thread list eligible for compression (ADR-211).
        bulk: bool,
        /// Releases the stream producer after its announcement is written.
        written: Option<oneshot::Sender<()>>,
    },
}

impl Outbound {
    pub(crate) fn for_watch(self) -> Self {
        self.guarded(current_permission())
    }

    fn guarded(self, permission: Option<Permission>) -> Self {
        if let Self::Binary(bytes) = self {
            return match permission {
                Some(grant) => Self::Screen(bytes, grant),
                None => Self::Binary(bytes),
            };
        }
        if permission.is_none() {
            return self;
        }
        match self {
            Self::Text(text) => Self::Reply {
                text,
                permission,
                bulk: false,
                written: None,
                paired: None,
            },
            Self::Reply {
                text,
                paired,
                bulk,
                written,
                ..
            } => Self::Reply {
                text,
                paired,
                bulk,
                written,
                permission,
            },
            other => other,
        }
    }

    /// A guarded reply can be discarded in the writer queue if its client
    /// was replaced or permission was revoked. Start streaming only once the writer accepted
    /// the reply. Plain sockets keep their existing FIFO ordering.
    pub(crate) async fn announce_stream(mut self, tx: &mpsc::Sender<Self>) -> bool {
        let Self::Reply {
            paired, written, ..
        } = &mut self
        else {
            return tx.send(self).await.is_ok();
        };
        let owner = paired.as_deref().cloned();
        let (sent, accepted) = oneshot::channel();
        *written = Some(sent);
        tx.send(self).await.is_ok()
            && accepted.await.is_ok()
            && owner.is_none_or(|s| s.check_engine().is_ok())
    }
}

/// A preview tunnel's ack of client bytes its server took (ADR-205).
///
/// The writer reads the running total when it builds the frame, so however
/// many bursts end while the writer is busy, a tunnel has at most one ack
/// waiting on the main queue, and it carries the latest total.
#[derive(Debug)]
pub struct TunnelAck {
    stream_id: u32,
    total: AtomicU64,
    /// An ack for this tunnel waits in the main queue.
    queued: AtomicBool,
}

impl TunnelAck {
    pub(crate) fn new(stream_id: u32) -> Arc<Self> {
        Arc::new(Self {
            stream_id,
            total: AtomicU64::new(0),
            queued: AtomicBool::new(false),
        })
    }

    /// Records `total`. True when no ack is waiting, so the caller queues one.
    pub(crate) fn offer(&self, total: u64) -> bool {
        self.total.fetch_max(total, Ordering::SeqCst);
        !self.queued.swap(true, Ordering::SeqCst)
    }

    /// The frame, with the latest total. An offer after this queues another.
    pub(crate) fn frame(&self) -> Vec<u8> {
        // Cleared before the total is read: an offer in between either sees
        // the flag clear and queues a frame (at worst a duplicate total, which
        // the client ignores), or its total is the one read here.
        self.queued.store(false, Ordering::SeqCst);
        let total = self.total.load(Ordering::SeqCst);
        BinaryFrame::new(BinaryKind::TunnelAck, self.stream_id, total).encode()
    }
}

struct Connection {
    state: AppState,
    hello_done: bool,
    // A legacy answer can identify only a device. None means that this
    // connection has seen more than one key for it, even across empty polls.
    pairing_cards: HashMap<String, Option<String>>,
    topics: Arc<RwLock<Vec<Topic>>>,
    ready: Arc<AtomicBool>,
    last_seq: Arc<AtomicU64>,
    device: Option<DeviceInfo>,
    viewer_id: crate::terminal::ViewerId,
    paste_budget: Arc<Semaphore>,
    tx: mpsc::Sender<Outbound>,
    /// Who opened this session, for the remote audit trail.
    origin: SessionOrigin,
    /// One filesystem watcher subscription per requested workspace.
    watches: HashMap<String, oneshot::Sender<()>>,
    reads: reads::Work,
    git_view: handlers::git_actions::View,
    /// Workspace searches still forwarding results, by search id. Ending a
    /// task drops its receiver, which stops the search's walk (ADR-209).
    searches: HashMap<String, JoinHandle<()>>,
    /// Workspace files being sent (ADR-256); dropping the set ends them.
    downloads: tokio::task::JoinSet<()>,
    /// Attachment blobs being sent or waiting for a turn; dropping the set
    /// ends them.
    blob_sends: tokio::task::JoinSet<()>,
    /// Turns for `blob_sends`: [`MAX_BLOB_SENDS`] read and send at once.
    blob_turns: Arc<Semaphore>,
    /// The queue the writer serves after `tx`, for a download's bytes: on `tx`
    /// they would hold back live events until it overflows. A paired session
    /// has one of its own ([`PairedLane`]); a plain WebSocket shares the
    /// preview tunnels' (ADR-205).
    page_queue: DownloadQueue,
    /// Client frames being reassembled from chunks, by request id.
    chunks: HashMap<u64, ChunkAssembly>,
    /// Set when this connection must be dropped with a resume hint.
    overflowed: Arc<AtomicBool>,
    /// Wakes the writer loop when a forwarder overflows this connection.
    notify: Arc<Notify>,
    /// Held for writing while a subscribe replay streams; the journal
    /// forwarder waits on it, so live events follow the replay on the wire
    /// without the replay holding the manager's append lock (ADR-094).
    replay_gate: Arc<tokio::sync::RwLock<()>>,
    /// Held for writing from before a hello, host list or watched thread list is put together
    /// until its answer is queued. The forwarders of what these say wait on
    /// it: a change queued first would be undone by the older answer after
    /// it, and nothing would say it again.
    answer_gate: Arc<tokio::sync::RwLock<()>>,
    /// The hold on [`Self::answer_gate`] while such an answer is on its way.
    answering: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
    /// Threads whose transcript detail this connection receives (ADR-114).
    thread_watch: Arc<thread_watch::ThreadWatch>,
    /// Only clients that requested recovery counts understand their frame.
    watch_damage: watch::Sender<bool>,
    /// This connection as harness setup tells clients apart: a sign-in's
    /// prompt goes only to the connection that started it (ADR-116).
    setup_client: Arc<crate::harness_setup::SetupClient>,
    /// The preview tunnels this connection opened and the thread whose
    /// dev servers it follows (ADR-158).
    local_servers: Arc<crate::local_servers::ConnectionServers>,
    /// This connection's id for hosting agents' browser tabs (ADR-148).
    browser_connection: u64,
    /// The device screens this connection watches (ADR-153).
    devices: Arc<crate::devices::ConnectionDevices>,
    /// The request being answered asked for a thread page or the thread
    /// list, so its reply goes out as [`Outbound::Bulk`] (ADR-211).
    bulk_reply: bool,
}

impl Connection {
    /// The device id used for ownership and audit.
    ///
    /// A remote session's `Hello` is a claim. The identity comes from the key
    /// the Noise handshake authenticated: the registry's connect id for that
    /// key, or the key itself when the pairing has no connect id (a direct
    /// LAN/tailnet pairing). A loopback session keeps its `Hello` identity.
    fn device_id(&self) -> Option<DeviceId> {
        if self.origin.is_remote() {
            self.origin
                .device_id
                .clone()
                .or_else(|| self.origin.device_key.map(hex::encode))
                .map(DeviceId::new)
        } else {
            self.device.as_ref().map(|device| device.device_id.clone())
        }
    }

    /// Who may touch this session's blob uploads.
    ///
    /// A remote session is bound to the Noise key its handshake authenticated,
    /// never to a `Hello` claim or a connection; the same device can resume
    /// after reconnecting, but another device cannot. Loopback is the machine's
    /// owner.
    fn upload_owner(&self) -> Result<UploadOwner, ProtoError> {
        if !self.origin.is_remote() {
            return Ok(UploadOwner::Local);
        }
        self.origin
            .device_key
            .map(UploadOwner::Device)
            .ok_or_else(|| {
                ProtoError::new(
                    ProtoErrorCode::Unauthorized,
                    "this session has no authenticated device key",
                    "Pair the device again",
                )
            })
    }

    /// The transport frame bound for this session, when it has one.
    ///
    /// The plain WebSocket is loopback-only and has no frame bound of its own,
    /// so a large listing or editor read is delivered whole. The Noise
    /// transport closes a session whose frame is over its limit, so fs
    /// responses on a secure session are kept inside one frame.
    fn frame_limit(&self) -> Option<usize> {
        self.origin.is_remote().then_some(MAX_RESPONSE_BYTES)
    }

    /// Records one remote action, if this session came from another device.
    fn audit(
        &self,
        action: &str,
        target_type: Option<&str>,
        target_id: Option<&str>,
        metadata: serde_json::Value,
    ) {
        record_audit(
            &self.state,
            &self.origin,
            action,
            target_type,
            target_id,
            metadata,
        );
    }
}

/// What one send under a client message id produced, or the refusal the
/// client saw (ADR-093).
pub type MessageSendOutcome = Result<ResponseBody, ProtoError>;

/// Sends a client's message under the id the client chose for it (ADR-093).
///
/// The send is idempotent per thread and id, the way `create_thread` is by its
/// start id (ADR-062):
///
/// - A send still running is joined: a resend waits for its outcome.
/// - A send that finished within the registry's window answers again with its
///   outcome (the acceptance, or the same refusal).
/// - Past that window, or after a daemon restart, the thread itself is read:
///   the message is journaled under an item id derived from the client's id,
///   so a message the thread holds is answered as accepted and never appended
///   twice.
///
/// The send itself runs in its own task, so a request whose connection drops
/// never cancels the send a resend is going to join. A transient internal
/// failure is not remembered: it changed nothing, so a resend tries again.
async fn send_message_for_client(
    state: &AppState,
    thread_id: rein_protocol::ThreadId,
    text: String,
    attachments: Vec<rein_protocol::AttachmentId>,
    mode: crate::threads::SendMode,
    turn_id: Option<rein_protocol::TurnId>,
    client_message_id: String,
) -> Result<ResponseBody, ProtoError> {
    if !crate::thread_starts::valid_start_id(&client_message_id) {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidRequest,
            format!(
                "client_message_id must be 1 to {} printable characters with no spaces",
                crate::thread_starts::START_ID_MAX_LEN
            ),
            "Send a UUID as the message id",
        ));
    }
    let key = format!("{}\u{1f}{client_message_id}", thread_id.as_str());
    // The thread's record (its kept receipt first) is read for every send, and
    // the answer is handed to the registry as `known`. The registry still
    // answers from its own entry when it has one, so a send that is running
    // now is joined and its half-written state is never taken for an answer;
    // and an entry that expires between this read and `run` cannot let the
    // send run again, because the receipt read here already answers it.
    let known = match state
        .manager
        .client_message_receipt(&thread_id, &client_message_id)
        .await
    {
        Ok(Some(accepted)) => Some(Ok(message_accepted(accepted))),
        Ok(None) => None,
        Err(error) => Some(Err(error.into_proto())),
    };
    let manager = Arc::clone(&state.manager);
    let task_id = client_message_id.clone();
    let outcome = state
        .message_sends
        .run(
            &key,
            || known,
            move || async move {
                manager
                    .send_client_message(&thread_id, text, attachments, mode, turn_id, &task_id)
                    .await
                    .map(message_accepted)
                    .map_err(crate::threads::ManagerError::into_proto)
            },
        )
        .await
        .ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                "the send stopped before it finished",
                "Send the message again",
            )
        })?;
    if matches!(&outcome, Err(error) if error.code == ProtoErrorCode::Internal) {
        state.message_sends.forget_finished(&key);
    }
    outcome
}

/// The answer to an accepted send.
fn message_accepted(accepted: crate::threads::AcceptedMessage) -> ResponseBody {
    ResponseBody::MessageAccepted {
        thread_id: accepted.thread_id,
        turn_id: accepted.turn_id,
        seq: accepted.seq,
        queued_message_id: accepted.queued_message_id,
        unrecorded: accepted.unrecorded,
        steer_pending: accepted.steer_pending,
    }
}

/// The pull request a new thread starts on (ADR-266).
struct StartOn {
    account_id: Option<String>,
    repo: rein_protocol::ForgeRepoRef,
    number: u32,
    head_sha: String,
}

/// Creates a thread for a client's `create_thread`, on its own or inside a
/// `start_on_pull_request`.
///
/// With a start id the create is idempotent (ADR-062): it runs once, in its
/// own task, and every request with that id gets its outcome. Without one it
/// runs here, as it always did.
async fn create_thread_for_client(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let (request, on) = match request {
        ClientRequest::StartOnPullRequest {
            account_id,
            repo,
            number,
            head_sha,
            thread,
        } => (
            *thread,
            Some(StartOn {
                account_id,
                repo,
                number,
                head_sha,
            }),
        ),
        other => (other, None),
    };
    let ClientRequest::CreateThread {
        host,
        harness,
        agent_id,
        workspace_path,
        model,
        prompt,
        attachments,
        runtime_mode,
        reasoning_effort,
        fast,
        worktree,
        start_from_origin,
        chat,
        start_id,
        group,
    } = request
    else {
        return Err(ProtoError::plain(
            ProtoErrorCode::InvalidRequest,
            "not a create_thread request",
        ));
    };
    let request = crate::threads::NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host,
        harness,
        agent_id,
        workspace_path,
        model,
        prompt,
        attachments,
        runtime_mode,
        reasoning_effort,
        fast,
        worktree,
        start_from_origin,
        chat,
        start_id: start_id.clone(),
    };
    let Some(start_id) = start_id else {
        return create_thread_recorded(state, origin, request, group, on)
            .await
            .map(|created| ResponseBody::ThreadCreated {
                thread_id: created.thread_id,
                turn_id: created.turn_id,
                summary: created.summary,
            });
    };
    if !crate::thread_starts::valid_start_id(&start_id) {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidRequest,
            format!(
                "start_id must be 1 to {} printable characters with no spaces",
                crate::thread_starts::START_ID_MAX_LEN
            ),
            "Send a UUID as the start id",
        ));
    }
    let manager = Arc::clone(&state.manager);
    let task_state = state.clone();
    let task_origin = origin.clone();
    let permission = current_permission();
    let outcome = state
        .thread_starts
        .run(
            &start_id,
            || {
                manager.thread_for_start(&start_id).map(|thread_id| {
                    Ok(crate::thread_starts::StartedThread {
                        thread_id,
                        turn_id: None,
                        summary: None,
                    })
                })
            },
            move || async move {
                checked_task(
                    permission,
                    create_thread_recorded(&task_state, &task_origin, request, group, on),
                )
                .await
                .map(|created| crate::thread_starts::StartedThread {
                    thread_id: created.thread_id,
                    turn_id: Some(created.turn_id),
                    summary: Some(created.summary),
                })
            },
        )
        .await
        .ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                "the thread start stopped before it finished",
                "Start the thread again",
            )
        })?;
    let started = outcome?;
    let thread_id = started.thread_id;
    // A start this daemon ran answers with what its create returned; a client
    // keeps any newer summary it already has. Only a start found through the
    // journal (after a restart or once its outcome was dropped) is read again.
    let (turn_id, summary) = match (started.turn_id, started.summary) {
        (Some(turn_id), Some(summary)) => (turn_id, summary),
        _ => {
            let gone = || {
                ProtoError::new(
                    ProtoErrorCode::NotFound,
                    format!("the thread this start created ({thread_id}) has since been deleted"),
                    "Start a new thread",
                )
            };
            let summary = state
                .manager
                .lookup_thread(&thread_id)
                .await
                .map_err(|error| error.into_proto())?
                .ok_or_else(gone)?;
            let turn_id = state
                .manager
                .first_turn_id(&thread_id)
                .await
                .ok_or_else(gone)?;
            (turn_id, summary)
        }
    };
    if summary.side_chat_of.is_some() {
        return Err(ProtoError::new(
            ProtoErrorCode::Conflict,
            "This start id belongs to a side question",
            "Choose a new start id",
        ));
    }
    Ok(ResponseBody::ThreadCreated {
        thread_id,
        turn_id,
        summary,
    })
}

/// Creates the thread and does what a new thread needs on this daemon: its
/// folder becomes an IDE root, a new worktree is tracked, and it is audited.
/// One that starts on a pull request is linked to it.
async fn create_thread_recorded(
    state: &AppState,
    origin: &SessionOrigin,
    request: crate::threads::NewThread,
    group: Option<rein_protocol::ThreadGroup>,
    on: Option<StartOn>,
) -> Result<crate::threads::CreatedThread, ProtoError> {
    if let Some(group) = &group {
        group
            .check()
            .map_err(|message| ProtoError::new(ProtoErrorCode::InvalidRequest, message, ""))?;
    }
    let requested_worktree = on.is_some()
        || request
            .worktree
            .as_ref()
            .is_some_and(rein_protocol::WorktreeRequest::is_requested);
    check_effect()?;
    let mut created = match &on {
        Some(on) => create_thread_on_pull_request(state, request, on).await?,
        None => state
            .manager
            .create_thread(request)
            .await
            .map_err(crate::threads::ManagerError::into_proto)?,
    };
    // **New thread in group** (ADR-145): the thread joins once it exists. A
    // join that fails leaves an ordinary thread, which is still the thread
    // the person asked for, so the start answers with it.
    if let Some(group) = group {
        match state
            .manager
            .join_new_thread_group(&created.thread_id, group)
            .await
        {
            Ok(Some(summary)) => created.summary = summary,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(thread = %created.thread_id, %error, "a new thread could not join its group");
            }
        }
    }
    // A thread's workspace becomes an authorised IDE root. This is the only
    // way a workspace is added at runtime, so IDE mode cannot reach a path the
    // user never opened. Authorise the folder the thread actually uses: an ACP
    // agent with a fixed directory replaces the one sent.
    let workspace_path = created.summary.workspace_path.clone();
    if let Err(error) = state.fs.allow_root(&workspace_path) {
        tracing::warn!(%workspace_path, %error, "IDE root not authorised");
    }
    // A thread worktree outlives its thread, so it is also persisted: deleting
    // the thread must leave a row Settings can still clear.
    if requested_worktree {
        state
            .worktrees
            .register_thread_worktree(&created.thread_id, &created.summary.workspace_path)
            .await;
        // So are its checkouts of the project's other folders (ADR-278).
        for checkout in state.manager.folder_checkouts(&created.thread_id) {
            if let Err(error) = state.fs.allow_root(&checkout) {
                tracing::warn!(%checkout, %error, "IDE root not authorised");
            }
            state
                .worktrees
                .register_thread_worktree(&created.thread_id, &checkout)
                .await;
        }
    }
    record_audit(
        state,
        origin,
        "thread.created",
        Some("thread"),
        Some(created.thread_id.as_ref()),
        match &on {
            Some(on) => json!({
                "workspace": workspace_path,
                "pull_request": format!("{}#{}", on.repo.full_name(), on.number),
                "head": on.head_sha,
            }),
            None => json!({"workspace": workspace_path}),
        },
    );
    Ok(created)
}

/// Creates the thread in a new worktree at a pull request's head, tells the
/// agent about the pull request after the person's words, and links the two.
async fn create_thread_on_pull_request(
    state: &AppState,
    mut request: crate::threads::NewThread,
    on: &StartOn,
) -> Result<crate::threads::CreatedThread, ProtoError> {
    let start = state
        .forge
        .prepare_pr_start(
            &crate::threads::expand_home(&request.workspace_path),
            on.account_id.as_deref(),
            &on.repo,
            on.number,
            &on.head_sha,
        )
        .await
        .map_err(crate::forge::ForgeServiceError::into_proto)?;
    request.prompt = if request.prompt.trim().is_empty() {
        start.context
    } else {
        format!("{}\n\n{}", request.prompt.trim_end(), start.context)
    };
    check_effect()?;
    let created = state
        .manager
        .create_thread_on_pull_request(request, start.base)
        .await
        .map_err(crate::threads::ManagerError::into_proto)?;
    if let Err(error) = state
        .pr_links
        .link_known(&created.thread_id, &start.account_id, &on.repo, on.number)
        .await
    {
        tracing::warn!(%error, "could not link the pull request a thread started on");
    }
    Ok(created)
}

/// Records one remote action, when this daemon keeps an audit trail.
pub(crate) fn record_audit(
    state: &AppState,
    origin: &SessionOrigin,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<&str>,
    metadata: serde_json::Value,
) {
    if let Some(audit) = &state.remote {
        audit.record(origin, action, target_type, target_id, metadata);
    }
}

/// `bulk` is the paired session's sender, through which bulk frames may be
/// compressed before sealing (ADR-211) and downloads wait for room in the
/// session's window; a plain WebSocket has none.
async fn handle_socket<S, E>(
    socket: S,
    state: AppState,
    origin: SessionOrigin,
    bulk: Option<rein_transport::server::SessionSender>,
) where
    S: Sink<Message, Error = E> + Stream<Item = Result<Message, E>> + Unpin + Send + 'static,
    E: std::fmt::Debug + Send + 'static,
{
    let _open = crate::telemetry::connection_opened();
    let (sink, mut stream) = socket.split();
    let (tx, rx) = mpsc::channel::<Outbound>(OUTBOUND_CAPACITY);
    let (tunnel_tx, tunnel_rx) = mpsc::channel::<Outbound>(TUNNEL_QUEUE_CAPACITY);
    let overflowed = Arc::new(AtomicBool::new(false));
    let notify = Arc::new(Notify::new());
    let last_seq = Arc::new(AtomicU64::new(0));
    let topics = Arc::new(RwLock::new(vec![Topic::All]));
    let ready = Arc::new(AtomicBool::new(false));
    // A plain socket's own backpressure paces the downloads on it. A paired
    // session takes every frame at once, so there they need their own lane.
    let (page_queue, paired) = match bulk {
        Some(sender) => {
            let (queue, downloads) = mpsc::channel(DOWNLOAD_QUEUE_CAPACITY);
            let queue = DownloadQueue::Paired {
                sender: sender.clone(),
                queue,
            };
            (queue, Some(PairedLane { sender, downloads }))
        }
        None => (DownloadQueue::Plain(tunnel_tx.clone()), None),
    };

    let writer = tokio::spawn(writer_loop(
        sink,
        rx,
        tunnel_rx,
        Arc::clone(&overflowed),
        Arc::clone(&notify),
        origin.is_remote(),
        paired,
    ));

    let viewer_id = state.terminals.next_viewer_id();
    // Holds `admin` while this device does, so a sign-in it starts can tell
    // when it lost it.
    let setup_client = handlers::harness_setup::setup_client(&state.devices, &origin);
    let state_browser_connection = state.browser_agent.connection_id();
    let connection = Connection {
        state,
        hello_done: false,
        pairing_cards: HashMap::new(),
        topics,
        ready,
        last_seq,
        device: None,
        viewer_id,
        paste_budget: Arc::new(Semaphore::new(crate::terminal::session::INPUT_QUEUE_BYTES)),
        tx: tx.clone(),
        origin,
        watches: HashMap::new(),
        reads: reads::Work::default(),
        git_view: Default::default(),
        searches: HashMap::new(),
        downloads: tokio::task::JoinSet::new(),
        blob_sends: tokio::task::JoinSet::new(),
        blob_turns: Arc::new(Semaphore::new(MAX_BLOB_SENDS)),
        page_queue,
        chunks: HashMap::new(),
        overflowed: Arc::clone(&overflowed),
        notify: Arc::clone(&notify),
        replay_gate: Arc::new(tokio::sync::RwLock::new(())),
        answer_gate: Arc::default(),
        answering: None,
        thread_watch: Arc::default(),
        watch_damage: watch::channel(false).0,
        setup_client,
        local_servers: Arc::new(crate::local_servers::ConnectionServers::with_tunnel_queue(
            tx.clone(),
            tunnel_tx,
        )),
        browser_connection: state_browser_connection,
        devices: Arc::new(crate::devices::ConnectionDevices::new(tx.clone())),
        bulk_reply: false,
    };
    let watch = Arc::clone(&connection.thread_watch);
    let journal_forward = tokio::spawn(forward::forward_loop(
        connection.state.manager.subscribe_shared(),
        forward::ForwardContext::for_connection(&connection),
        forward::ForwardConfig::JOURNAL,
        // Another thread's transcript detail becomes a watermark once the
        // client names the threads it follows (ADR-114).
        move |event, _last| Some(watch.frame(event.seq, &event.event)),
    ));
    let service_forwards = handlers::spawn_forwarders(&connection);

    // Requests run to completion in order, on their own lane: a handler owns
    // steps that must not be abandoned half-way (a turn marked active before
    // its journal append, a thread created before its session starts). Work
    // that must outlive the socket — a guest submission, Send or Dismiss —
    // spawns its own task, so closing the peer never cancels it. This loop
    // only reads: a `ping` is answered here, ahead of whatever request the
    // lane is running, so a slow request never makes a live link look dead
    // (ADR-204). Everything else goes to the lane in the order it arrived.
    let pings = PingLane {
        state: connection.state.clone(),
        origin: connection.origin.clone(),
        hello: Arc::new(AtomicBool::new(false)),
        frame_limit: connection.frame_limit(),
    };
    let (lane_tx, lane_rx) = mpsc::channel(ORDERED_LANE_CAPACITY);
    let mut next_input = 0_u64;
    let mut ping_sender = connection.page_queue.paired();
    let session = connection.reads.generation.clone();
    let mut lane = tokio::spawn(ordered_lane(connection, lane_rx, Arc::clone(&pings.hello)));
    let mut finished = None;
    loop {
        tokio::select! {
            _ = tx.closed() => break,
            // The lane stops once a reply can no longer be written.
            joined = &mut lane => {
                finished = Some(joined);
                break;
            }
            message = stream.next() => {
                let Some(Ok(message)) = message else {
                    break;
                };
                // SecureSocket yields exactly one message per application frame.
                // Count even the pings answered here, before the ordered lane.
                let index = next_input;
                next_input += 1;
                let pong = match &message {
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Text(text) => pings.answer(text),
                    Message::Binary(_) => None,
                };
                let sent = match pong {
                    Some(reply) => {
                        if let Some(sender) = &mut ping_sender {
                            sender.refresh_engine(index);
                        }
                        tx.send(ReplySender::message(ping_sender.clone(), reply, false))
                            .await
                            .is_ok()
                    }
                    None => lane_tx.send((index, message)).await.is_ok(),
                };
                if !sent {
                    break;
                }
            }
        }
    }
    // The lane may still be in a handler. End queued work before waiting
    // for it. Dispatched writes keep their grant and finish independently.
    session.send_replace(true);
    drop(lane_tx);
    let joined = match finished {
        Some(joined) => joined,
        None => lane.await,
    };
    let mut connection = match joined {
        Ok(connection) => connection,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => {
            journal_forward.abort();
            for handle in service_forwards {
                handle.abort();
            }
            return;
        }
    };

    journal_forward.abort();
    for handle in service_forwards {
        handle.abort();
    }
    // Before the writer is awaited: a tunnel open still checking or dialling
    // holds a sender of the writer's queue, so only this stops it (ADR-158).
    connection.local_servers.close();
    // A host that went away fails the calls waiting on it, and its tabs
    // are gone (ADR-148).
    connection
        .state
        .browser_agent
        .forget(connection.browser_connection);
    // The tabs of the computer's own browser stay; only the stills end.
    connection
        .state
        .server_browser
        .forget(connection.browser_connection);
    connection
        .state
        .app_appearance
        .forget(connection.browser_connection);
    // Ends this connection's device watches, and with the last watcher a
    // device's capture loop (ADR-153).
    connection.devices.close();
    // Detaching a socket never kills a terminal; it only removes this
    // connection's viewers so the PTY keeps running for the next attach.
    connection
        .state
        .terminals
        .detach_viewer(connection.viewer_id);
    connection.stop_watches();
    // A sign-in this connection started hands its prompt to the other
    // admin connections, so another open page can finish it.
    connection
        .state
        .harness_setup
        .client_left(&connection.setup_client);
    drop(connection);
    drop(tx);
    let _ = writer.await;
}

/// Frames a connection's reader may hold for the ordered lane before it
/// stops reading. A ping is answered only while the reader is reading, so
/// this is how many requests can wait behind a slow one before pings wait
/// too.
const ORDERED_LANE_CAPACITY: usize = 64;

/// The longest frame read as a possible ping. A ping frame is a few dozen
/// bytes; anything longer is left to the lane without being parsed twice.
const PING_FRAME_MAX: usize = 128;

/// Runs a connection's requests one at a time, in the order they arrived,
/// and hands the connection back when its reader is done or a reply can no
/// longer be written.
async fn ordered_lane(
    mut connection: Connection,
    mut frames: mpsc::Receiver<(u64, Message)>,
    hello: Arc<AtomicBool>,
) -> Connection {
    while let Some((index, message)) = frames.recv().await {
        // The old client's hello and subsequent requests may already be
        // queued here. Only a frame from the replacement renews the sender.
        if let DownloadQueue::Paired { sender, .. } = &mut connection.page_queue
            && sender.refresh_engine(index)
        {
            // Only a replacement loses these stream listeners. A path
            // switch keeps the existing viewers and their flow control.
            // The new client watches its workspaces again once it is ready,
            // and cannot cancel a search whose id it never heard.
            connection.watch_damage.send_replace(false);
            connection.stop_watches();
            connection.reads.cancel();
            connection.git_view.clear();
            connection.state.forge.forget_reads(connection.viewer_id);
            connection.downloads = tokio::task::JoinSet::new();
            connection.blob_sends = tokio::task::JoinSet::new();
            connection.chunks.clear();
            connection.local_servers.end_watches();
            connection.local_servers.tunnels.end_streams();
            connection.devices.close();
            // The old desktop can no longer answer browser calls. The new
            // client offers its own tabs after ready (agentHost.ts). This
            // does not touch the daemon's own browser or its tabs.
            connection
                .state
                .browser_agent
                .unhost(connection.browser_connection);
            connection
                .state
                .server_browser
                .end_watches(connection.browser_connection);
            connection
                .state
                .terminals
                .detach_viewer(connection.viewer_id);
        }
        let reply = match message {
            Message::Text(text) => match connection.handle_text(&text).await {
                Some(reply) => Some(connection.reply_outbound(reply)),
                None => {
                    connection.bulk_reply = false;
                    None
                }
            },
            Message::Binary(bytes) => connection.handle_binary(&bytes),
            _ => None,
        };
        // Before the hello's answer is written: a ping sent after it is read
        // by a reader that already knows.
        if connection.hello_done {
            hello.store(true, Ordering::Release);
        }
        if let Some(reply) = reply
            && connection.send(reply).await.is_err()
        {
            break;
        }
        connection.answering = None;
    }
    connection
}

/// Answers `ping` from a connection's reader, ahead of its ordered lane
/// (ADR-204).
struct PingLane {
    state: AppState,
    origin: SessionOrigin,
    /// Set once the lane completed this connection's hello.
    hello: Arc<AtomicBool>,
    frame_limit: Option<usize>,
}

impl PingLane {
    /// The reply to `text` when it is a ping this connection may send now.
    ///
    /// Anything else, including a ping before the hello or from a device
    /// without the scope, goes to the lane, which answers it in order as
    /// before.
    fn answer(&self, text: &str) -> Option<String> {
        if text.len() > PING_FRAME_MAX
            || !text.contains("\"ping\"")
            || !self.hello.load(Ordering::Acquire)
        {
            return None;
        }
        let frame: ClientFrame = serde_json::from_str(text).ok()?;
        if !matches!(frame.body, ClientRequest::Ping) {
            return None;
        }
        crate::remote::authorize_scopes(&self.state.devices, &self.origin, &frame.body).ok()?;
        Some(response_frame(
            frame.id,
            ResponseBody::Ack,
            self.frame_limit,
        ))
    }
}

impl Connection {
    /// Aborts every filesystem watcher, search and download task owned by this
    /// connection.
    ///
    /// Watcher tasks hold a sender clone, so they would otherwise outlive the
    /// socket and keep pushing into a queue nobody reads; a search would walk
    /// the rest of its workspace for nobody.
    fn stop_watches(&mut self) {
        self.watches.clear();
        for (_, handle) in self.searches.drain() {
            handle.abort();
        }
        self.downloads.abort_all();
        self.blob_sends.abort_all();
    }

    /// Answers `GetBlob` in the order it was asked, then leaves its bytes to a
    /// task on the queue behind live output (as ADR-256 does for files): on
    /// the main queue one large image would hold back replies and events until
    /// the connection overflows.
    async fn start_blob(
        &mut self,
        id: u64,
        blob: &rein_protocol::AttachmentId,
        range: Option<rein_protocol::BlobRange>,
        thumbnail: bool,
    ) -> Result<(), ProtoError> {
        while self.blob_sends.try_join_next().is_some() {}
        if self.blob_sends.len() >= MAX_WAITING_BLOBS {
            return Err(ProtoError::new(
                ProtoErrorCode::RateLimited,
                "too many attachments are loading over this connection",
                "Wait for some to finish, then try again",
            ));
        }
        let (download, source) = self
            .state
            .blobs
            .open_download(blob, range, thumbnail)
            .await
            .map_err(BlobError::into_proto)?;
        let (stream_id, size) = (download.stream_id, download.size);
        let text = response_frame(id, ResponseBody::Blob { download }, self.frame_limit());
        let (written, announced) = oneshot::channel();
        // A closed queue means the connection is ending: nobody to answer.
        let sent = self.send(self.page_queue.announcement(text, written)).await;
        if sent.is_ok() && size > 0 {
            self.blob_sends.spawn(send_blob(
                announced,
                Arc::clone(&self.blob_turns),
                source,
                stream_id,
                size,
                self.page_queue.clone(),
            ));
        }
        Ok(())
    }

    /// Returns an error when the request names a host this daemon does not run.
    fn local_host_error(&self, host: &rein_protocol::HostId) -> Option<ProtoError> {
        if self.state.hosts.local_id() == *host {
            None
        } else {
            Some(ProtoError::new(
                ProtoErrorCode::Unsupported,
                "that host is not this daemon",
                "Open the IDE on the host that owns the workspace",
            ))
        }
    }
    async fn handle_text(&mut self, text: &str) -> Option<String> {
        if let Some(chunk) = parse_chunk_frame(text) {
            let id = chunk.id;
            return match self.accept_chunk(chunk) {
                Ok(Some(assembled)) => self.handle_frame(&assembled).await,
                Ok(None) => None,
                Err(error) => {
                    let mut timer = crate::telemetry::RequestTimer::start();
                    let reply = refused(&mut timer, id, error);
                    timer.finish(true);
                    Some(reply)
                }
            };
        }
        self.handle_frame(text).await
    }

    /// Adds one piece of a chunked client frame, and returns the joined frame
    /// text once its last piece arrives.
    fn accept_chunk(&mut self, frame: ChunkFrame) -> Result<Option<String>, ProtoError> {
        let part = frame.chunk;
        if part.index as usize >= MAX_CHUNKS {
            self.chunks.remove(&frame.id);
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "a chunked frame had too many pieces",
                "Send fewer, larger chunks",
            ));
        }
        if !self.chunks.contains_key(&frame.id) && self.chunks.len() >= MAX_PENDING_CHUNKS {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "too many chunked frames are waiting on this connection",
                "Finish one request before starting another",
            ));
        }
        let entry = self.chunks.entry(frame.id).or_default();
        if part.index != entry.next {
            self.chunks.remove(&frame.id);
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "chunked frame pieces arrived out of order",
                "Send the pieces in order on one connection",
            ));
        }
        if entry.text.len().saturating_add(part.data.len()) > MAX_CHUNKED_FRAME_BYTES {
            self.chunks.remove(&frame.id);
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "a chunked frame was larger than this daemon accepts",
                "Send a smaller request",
            ));
        }
        entry.text.push_str(&part.data);
        entry.next += 1;
        if !part.last {
            return Ok(None);
        }
        let assembled = self.chunks.remove(&frame.id).map(|entry| entry.text);
        Ok(assembled)
    }

    // Install the cancellation handle on the ordered lane before starting
    // recursive setup. Neither late success nor failure can replace a newer watch.
    fn start_watch(&mut self, id: u64, size: usize, body: ClientRequest) -> Option<String> {
        let gate = match reads::Gate::new(self, &body) {
            Ok(gate) => gate,
            Err(error) => return Some(error_frame(id, error)),
        };
        let saved = match self.reads.after_saves(id, size, &body, &gate) {
            Ok(saved) => saved,
            Err(frame) => return Some(frame),
        };
        let ClientRequest::FsWatch {
            host,
            workspace,
            paths,
            batch,
        } = body
        else {
            unreachable!()
        };
        if let Some(error) = self.local_host_error(&host) {
            return Some(error_frame(id, error));
        }
        self.watches.retain(|_, watch| !watch.is_closed());
        if self.watches.len() >= 32 && !self.watches.contains_key(&workspace) {
            return Some(reads::busy(id));
        }
        let (keep, mut cancelled) = oneshot::channel();
        self.watches.insert(workspace.clone(), keep);
        let fs = self.state.fs.clone();
        let tx = self.tx.clone();
        let seq = self.last_seq.load(Ordering::Relaxed);
        let limit = self.frame_limit();
        tokio::spawn(async move {
            let permits = saved.await;
            let setup = async {
                gate.ready().await?;
                fs_block(fs.clone(), move |fs| {
                    // A cancelled spawn_blocking keeps its permit until it exits.
                    let _permits = permits;
                    fs.watch(&workspace)
                })
                .await
            };
            let watched = tokio::select! {
                biased;
                _=&mut cancelled => Err(ProtoError::plain(ProtoErrorCode::Conflict,"the watch was cancelled during setup")),
                result=setup=>result,
            };
            let (root, lease) = match watched {
                Ok(value) => value,
                Err(error) => {
                    let _ = gate.answer(id, error_frame(id, error)).await;
                    return;
                }
            };
            let event_workspace = root.display().to_string();
            let mut rx = fs.subscribe();
            let reply = response_frame(
                id,
                ResponseBody::FsWatching {
                    workspace: event_workspace.clone(),
                    paths: paths.clone(),
                },
                limit,
            );
            if gate.answer(id, reply).await.is_err() {
                return;
            }
            let permission = gate.stream_permission();
            drop(gate);
            let filter = paths;
            let _lease = lease;
            let forward = while_authorized(permission, async move {
                let accept = |change: &crate::fs::FsChange| {
                    change.workspace == root
                        && (filter.is_empty()
                            || filter.iter().any(|path| {
                                change.path == *path || change.path.starts_with(&format!("{path}/"))
                            }))
                };
                if batch {
                    // One event per ~100 ms, each path once, and a
                    // rescan when changes were lost (ADR-209).
                    while let Some(changes) = crate::fs::watcher::next_batch(
                        &mut rx,
                        accept,
                        crate::fs::watcher::BATCH_WINDOW,
                    )
                    .await
                    {
                        let frame = ServerFrame::Event {
                            seq,
                            event: Event::FsChangedBatch {
                                workspace: event_workspace.clone(),
                                changes: changes.changes,
                                rescan: changes.rescan,
                                at: chrono::Utc::now(),
                            },
                        };
                        let Ok(text) = serde_json::to_string(&frame) else {
                            continue;
                        };
                        if tx.send(Outbound::Text(text).for_watch()).await.is_err() {
                            break;
                        }
                    }
                    return;
                }
                loop {
                    let change = match rx.recv().await {
                        Ok(change) => change,
                        // Events are hints: a burst that overran the
                        // channel loses some, never the watch. (An
                        // older client cannot be told; a batched
                        // watch gets a rescan.)
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    if !accept(&change) {
                        continue;
                    }
                    let frame = ServerFrame::Event {
                        seq,
                        event: Event::FsChanged {
                            workspace: event_workspace.clone(),
                            path: change.path,
                            change: change.change,
                            at: chrono::Utc::now(),
                        },
                    };
                    let Ok(text) = serde_json::to_string(&frame) else {
                        continue;
                    };
                    if tx.send(Outbound::Text(text).for_watch()).await.is_err() {
                        break;
                    }
                }
            });
            tokio::select! {
                biased;
                _=cancelled=>{},
                _=forward=>{},
            }
        });
        None
    }

    async fn handle_frame(&mut self, text: &str) -> Option<String> {
        let mut timer = crate::telemetry::RequestTimer::start();
        // Keep the full request dispatcher out of every caller's future,
        // including connections that handle both ordinary and chunked frames.
        let reply = Box::pin(self.answer_frame(text, &mut timer)).await;
        timer.finish(reply.is_some());
        reply
    }

    async fn answer_frame(
        &mut self,
        text: &str,
        timer: &mut crate::telemetry::RequestTimer,
    ) -> Option<String> {
        let frame: ClientFrame = match serde_json::from_str(text) {
            Ok(frame) => frame,
            Err(error) => {
                return Some(refused(
                    timer,
                    0,
                    ProtoError::new(
                        ProtoErrorCode::InvalidRequest,
                        format!("frame is not valid client JSON: {error}"),
                        "Send a ClientFrame with an integer id and a tagged body",
                    ),
                ));
            }
        };
        let id = frame.id;
        let reply_id = id;
        let body = frame.body;
        timer.name(&body);
        // A thread page and the thread list are the bulk the daemon composes;
        // their replies may be compressed on a paired session (ADR-211).
        self.bulk_reply = matches!(
            body,
            ClientRequest::GetThread { .. } | ClientRequest::ListThreads { .. }
        );
        self.answering = None;
        if matches!(body, ClientRequest::Hello { .. } | ClientRequest::ListHosts)
            || (matches!(body, ClientRequest::ListThreads { .. }) && *self.watch_damage.borrow())
        {
            self.answering = Some(Arc::clone(&self.answer_gate).write_owned().await);
        }

        if !self.hello_done && !matches!(&body, ClientRequest::Hello { .. }) {
            return Some(refused(
                timer,
                id,
                ProtoError::new(
                    ProtoErrorCode::Unauthorized,
                    "the connection has not completed the Hello handshake",
                    "Send Hello with the device identity before other requests",
                ),
            ));
        }

        if let Err(error) =
            crate::remote::authorize_scopes(&self.state.devices, &self.origin, &body)
        {
            tracing::warn!(
                origin = %self.origin.label(),
                needs = body.required_scope().as_str(),
                "refused a request outside the device's scopes"
            );
            self.audit(
                "scope.denied",
                None,
                None,
                serde_json::json!({"needs": body.required_scope().as_str()}),
            );
            return Some(refused(timer, id, error));
        }

        let _request = self.state.track_request(&body);
        // An action the client may send again after a dropped connection
        // runs once for its id (ADR-210).
        if let ClientRequest::Once { action_id, request } = body {
            return Some(self.handle_once(id, action_id, *request, timer).await);
        }

        if let Some(error) =
            handlers::skills::defers_reply(&body).and_then(|host| self.local_host_error(host))
        {
            return Some(refused(timer, id, error));
        }
        if matches!(body, ClientRequest::FsWatch { .. }) {
            return self.start_watch(id, text.len(), body);
        }
        if reads::deferred(&body) {
            return self.after_saves(id, text.len(), body);
        }

        // Watch registration and input queue insertion are synchronous to
        // preserve arrival order. Each item carries the initiating grant.
        if handlers::local_servers::defers_reply(&body)
            || handlers::devices::defers_reply(&body)
            || handlers::server_browser::defers_reply(&body)
        {
            let gate = match reads::Gate::new(self, &body) {
                Ok(gate) => gate,
                Err(error) => return Some(refused(timer, id, error)),
            };
            let permission = match &body {
                ClientRequest::Devices {
                    request: rein_protocol::DevicesRequest::Watch { .. },
                }
                | ClientRequest::ServerBrowser {
                    request: rein_protocol::ServerBrowserRequest::Watch { .. },
                } => gate.stream_permission(),
                _ => gate.permission(),
            };
            REQUEST_PERMISSION.sync_scope(permission, || {
                // A dev-server watch waits for a scan, and a tunnel for a dial
                // (ADR-158); answer them from their own task.
                if handlers::local_servers::defers_reply(&body) {
                    handlers::local_servers::spawn_deferred(
                        id,
                        body,
                        handlers::local_servers::Deferred {
                            service: Arc::clone(&self.state.local_servers),
                            devices: Arc::clone(&self.state.devices),
                            origin: self.origin.clone(),
                            servers: Arc::clone(&self.local_servers),
                            replies: self.replies(),
                            frame_limit: self.frame_limit(),
                            audit: {
                                let state = self.state.clone();
                                let origin = self.origin.clone();
                                Arc::new(move |action: &str, metadata: serde_json::Value| {
                                    record_audit(&state, &origin, action, None, None, metadata);
                                })
                            },
                        },
                    );
                }
                // Device tools can take seconds (ADR-153); answer from their own task.
                else if handlers::devices::defers_reply(&body) {
                    handlers::devices::spawn_deferred(
                        id,
                        body,
                        handlers::devices::Deferred {
                            state: self.state.clone(),
                            origin: self.origin.clone(),
                            watches: Arc::clone(&self.devices),
                            replies: self.replies(),
                            frame_limit: self.frame_limit(),
                        },
                    );
                }
                // A browser takes seconds to start and a page to answer (ADR-283).
                // Inputs join their tab's queue here, in the order they came.
                else {
                    handlers::server_browser::spawn_deferred(
                        id,
                        body,
                        handlers::server_browser::Deferred {
                            state: self.state.clone(),
                            origin: self.origin.clone(),
                            connection: self.browser_connection,
                            replies: self.replies(),
                            frame_limit: self.frame_limit(),
                        },
                    );
                }
            });
            return None;
        }

        if let Some(job) = reads::Job::of(&body) {
            if let Some(error) = job.host().and_then(|host| self.local_host_error(host)) {
                return Some(refused(timer, id, error));
            }
            return self.start_read(id, job.kind, body, text.len());
        }

        // A file's bytes take as long as the link needs; they go out from
        // their own task, behind everything else (ADR-256).
        if let ClientRequest::FsDownload {
            ref host,
            ref workspace,
            ref path,
        } = body
        {
            let gate = match reads::Gate::new(self, &body) {
                Ok(gate) => gate,
                Err(e) => return Some(error_frame(id, e)),
            };
            if let Some(error) = self.local_host_error(host) {
                return Some(error_frame(id, error));
            }
            while self.downloads.try_join_next().is_some() {}
            if self.downloads.len() >= MAX_DOWNLOADS {
                return Some(error_frame(
                    id,
                    ProtoError::new(
                        ProtoErrorCode::RateLimited,
                        "too many files are downloading over this connection",
                        "Wait for one to finish, then try again",
                    ),
                ));
            }
            self.downloads.spawn(send_download(
                id,
                Arc::clone(&self.state.fs),
                workspace.clone(),
                path.clone(),
                self.state.blobs.next_stream_id(),
                self.tx.clone(),
                self.page_queue.clone(),
                self.reads.turn(false),
                gate,
            ));
            return None;
        }

        let result: Result<ResponseBody, ProtoError> = match handlers::Service::of(&body) {
            Some(service) => service.handle(self, body).await,
            None => match body {
                ClientRequest::Hello {
                    protocol_version,
                    device,
                } => {
                    if protocol_version != PROTOCOL_VERSION {
                        Err(ProtoError::new(
                            ProtoErrorCode::Unsupported,
                            format!(
                                "protocol version {protocol_version} is not supported (daemon speaks {PROTOCOL_VERSION})"
                            ),
                            "Update the client or the daemon so both speak the same protocol major",
                        ))
                    } else {
                        // Before anything marks this connection ready: it waits.
                        let daemon_timezone = crate::schedules::daemon_timezone_name().await;
                        self.watch_damage.send_replace(false);
                        self.hello_done = true;
                        self.ready.store(true, Ordering::Relaxed);
                        self.device = Some(device.clone());
                        *self
                            .topics
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = vec![Topic::All];
                        Ok(ResponseBody::Hello {
                            protocol_version: PROTOCOL_VERSION,
                            server_version: crate::version().to_owned(),
                            device_id: device.device_id,
                            daemon_machine_id: self
                                .state
                                .remote
                                .as_ref()
                                .and_then(|remote| remote.machine_id()),
                            local_host: self.state.hosts.local_id(),
                            hosts: self.state.hosts.client_summaries(),
                            daemon_timezone,
                            thread_lifecycle: rein_protocol::THREAD_LIFECYCLE,
                            account_limits: true,
                            usage_prices: true,
                            usage_hidden_models: true,
                            memory: true,
                            instructions: true,
                            workflows: true,
                            usage_model_merges: true,
                            journal_id: self.state.manager.journal_id().await,
                            self_update: Some(
                                self.state.host_updates.self_update(
                                    crate::remote::authorize_scope(
                                        &self.state.devices,
                                        &self.origin,
                                        rein_protocol::PairScope::Admin,
                                    )
                                    .is_ok(),
                                ),
                            ),
                            client_message_ids: true,
                            thread_recovery_counts: crate::remote::may_recover_threads(
                                &self.state.devices,
                                &self.origin,
                            ),
                            resume_boot_ids: true,
                            side_chat_start_ids: true,
                            issue_create_expectations: true,
                            queue_message_revisions: true,
                            turn_runtime_modes: true,
                            connect_sign_in: !self.origin.is_remote(),
                            thread_extras: true,
                            project_config: true,
                            prompt_enhancement: true,
                            continue_after_restart: Some(
                                self.state
                                    .manager
                                    .thread_lifecycle_settings()
                                    .await
                                    .continue_after_restart,
                            ),
                            thread_search: true,
                            thread_recovery: crate::remote::may_recover_threads(
                                &self.state.devices,
                                &self.origin,
                            )
                            .then_some(true),
                            damaged_thread_count: crate::remote::may_recover_threads(
                                &self.state.devices,
                                &self.origin,
                            )
                            .then(|| self.state.manager.damaged_count()),
                            always_on: self.state.uptime.always_on(),
                            thread_watch: true,
                            daemon_boot_id: Some(self.state.manager.boot_id().to_owned()),
                            local_servers: true,
                            home_widgets: true,
                            local_speech: true,
                            local_speech_partials: true,
                            local_speech_guard: true,
                            speech_epochs: true,
                            speech_destinations: true,
                            project_folders: true,
                            voice_words: true,
                            browser_agent: true,
                            server_browser: true,
                            app_appearance: true,
                            managed_policy: crate::managed_policy::summary(
                                &self.state.managed_policy,
                            ),
                            devices: Some(self.state.device_hub.settings().enabled),
                            host_load: Some(crate::host_load::HostLoadService::told(
                                self.state.host_load.current(),
                            )),
                            thread_groups: Some(self.state.manager.thread_groups_enabled().await),
                            ungroup_members: Some(true),
                            thread_moves: if crate::remote::account_or_admin(
                                &self.state.devices,
                                &self.origin,
                            ) {
                                Some(self.state.manager.thread_moves_enabled().await)
                            } else {
                                None
                            },
                            computer_name: Some(self.state.hosts.computer_name()),
                            machine_appearance: true,
                            appearance: self.state.machine_appearance.get(),
                            secrets: true,
                            guarded_delete: true,
                            guarded_revert: true,
                            fs_search_cancel: true,
                            fs_find_files: true,
                            fs_download: true,
                            journal_space: true,
                            schedule_filters: true,
                            schedule_revision: true,
                            restart_questions: true,
                            project_override_fields: true,
                            ping: true,
                            daemon_now: Some(chrono::Utc::now()),
                            mcp_edits: true,
                            thread_tail: true,
                            terminal_paste: true,
                            terminal_paste_ack: true,
                            workspace_updates: true,
                            diff_etags: Some(true),
                            search_details: true,
                            long_push: true,
                            pinned_writes: Some(true),
                            staged_selections: Some(true),
                            idempotent_actions: true,
                            subagent_launch: true,
                            pr_actions: true,
                        })
                    }
                }
                ClientRequest::PairingConfirmations => {
                    let confirmations = self.state.devices.pending_confirmations();
                    for card in &confirmations {
                        if let Some(first) = self.pairing_cards.get_mut(&card.device_id) {
                            if *first != card.confirmation_id {
                                *first = None;
                            }
                        } else if self.pairing_cards.len() < 256 {
                            // Bound the legacy cache without ever forgetting ambiguity.
                            // Explicit IDs need no cache entry.
                            self.pairing_cards
                                .insert(card.device_id.clone(), card.confirmation_id.clone());
                        }
                    }
                    Ok(ResponseBody::PairingConfirmations { confirmations })
                }
                ClientRequest::ConfirmPairing {
                    device_id,
                    confirm,
                    confirmation_id,
                } => {
                    let before = self
                        .state
                        .devices
                        .grants_before(self.state.devices.key_for_device(device_id.as_str()));
                    let expected = match confirmation_id.as_deref() {
                        Some(id) => Some(id),
                        None => match self.pairing_cards.get(device_id.as_str()) {
                            Some(Some(first)) => Some(first.as_str()),
                            Some(None) => {
                                return Some(refused(
                                    timer,
                                    id,
                                    ProtoError::new(
                                        ProtoErrorCode::Conflict,
                                        "The pairing key for this device has changed",
                                        "Reconnect or update the app and compare the digits again",
                                    ),
                                ));
                            }
                            None => None,
                        },
                    };
                    let (decided, persisted) = match self.state.devices.decide_pending(
                        device_id.as_str(),
                        confirm,
                        expected,
                    ) {
                        Ok(result) => result,
                        Err(error) => return Some(refused(timer, id, error)),
                    };
                    let result = match decided {
                        Some((key, true)) => {
                            if let Some(service) = &self.state.secure {
                                service.allow(key);
                            }
                            self.audit(
                                "pairing.confirmed",
                                Some("device"),
                                Some(device_id.as_str()),
                                json!({"key": hex::encode(key)}),
                            );
                            Ok(ResponseBody::Ack)
                        }
                        Some((key, false)) => {
                            if let Some(service) = &self.state.secure {
                                crate::remote::settle_grants(service, &self.state.devices, before);
                            }
                            self.audit(
                                "pairing.rejected",
                                Some("device"),
                                Some(device_id.as_str()),
                                json!({"key": hex::encode(key)}),
                            );
                            Ok(ResponseBody::Ack)
                        }
                        None => Err(ProtoError::new(
                            ProtoErrorCode::NotFound,
                            format!("no pending pairing for {device_id}"),
                            "Refresh Settings → Devices; the pairing may already be decided",
                        )),
                    };
                    match persisted {
                        Ok(()) => result,
                        Err(error) => Err(ProtoError::new(
                            ProtoErrorCode::Internal,
                            format!("the pairing decision could not be saved: {error}"),
                            "Free disk space or fix the data directory, then try again. A device that could not be revoked stays blocked in memory.",
                        )),
                    }
                }
                // Normally answered by the reader (`PingLane`); one sent
                // before the hello finished lands here, in order.
                ClientRequest::Ping => Ok(ResponseBody::Ack),
                ClientRequest::ListHosts => Ok(ResponseBody::Hosts {
                    hosts: self.state.hosts.client_summaries(),
                }),
                ClientRequest::ListThreads { filter } => {
                    // The head first: every event at or below it is in the
                    // summaries read after, so a client can keep the rows it
                    // holds from a later event (ADR-204).
                    let head_seq = self.state.manager.journal_head().await.ok();
                    let (threads, damaged) = self
                        .state
                        .manager
                        .list_threads_snapshot(&filter, None)
                        .await;
                    Ok(ResponseBody::Threads {
                        threads,
                        damaged_thread_count: crate::remote::may_recover_threads(
                            &self.state.devices,
                            &self.origin,
                        )
                        .then_some(damaged),
                        head_seq,
                    })
                }
                ClientRequest::ListDamagedThreads => self
                    .state
                    .manager
                    .damaged_threads(&self.state.schedules)
                    .await
                    .map(|threads| ResponseBody::DamagedThreads { threads })
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::ExportDamagedThread {
                    thread_id,
                    after_seq,
                } => self
                    .state
                    .manager
                    .export_damaged_thread(&thread_id, after_seq.unwrap_or_default())
                    .await
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::RetryDamagedThread { thread_id } => self
                    .state
                    .manager
                    .retry_damaged_thread(&thread_id)
                    .await
                    .map(|()| ResponseBody::Ack)
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::SearchThreads {
                    query,
                    before_seq,
                    limit,
                } => match self
                    .state
                    .manager
                    .search_threads(&query, before_seq, limit)
                    .await
                {
                    Ok(page) => Ok(ResponseBody::ThreadSearch {
                        hits: page.hits,
                        next_before_seq: page.next_before_seq,
                    }),
                    Err(error) => Err(ProtoError::new(
                        ProtoErrorCode::Internal,
                        format!("the journal could not be searched: {error}"),
                        "Try again; if it keeps failing, check the daemon log",
                    )),
                },
                ClientRequest::GetThread {
                    thread_id,
                    since_seq,
                    skip_summaries,
                    tail_turns,
                    before_seq,
                } => {
                    // A paired transport refuses a frame over 512 KiB and
                    // closes the session. A long replay therefore comes in
                    // pages the client asks for again; the journal query stops
                    // at one page, so each ask reads only that page. A single
                    // event that is itself larger is carried whole in its own
                    // page and split into wire chunks on the way out.
                    let page = if tail_turns.is_some() || before_seq.is_some() {
                        // A tail-first read (ADR-229), paged the same way.
                        self.state
                            .manager
                            .get_thread_window(
                                &thread_id,
                                since_seq,
                                before_seq,
                                tail_turns,
                                self.frame_limit()
                                    .map(|_| (THREAD_PAGE_EVENTS, THREAD_PAGE_BYTES)),
                                skip_summaries,
                            )
                            .await
                    } else if self.frame_limit().is_some() {
                        self.state
                            .manager
                            .get_thread_page(
                                &thread_id,
                                since_seq,
                                THREAD_PAGE_EVENTS,
                                THREAD_PAGE_BYTES,
                                skip_summaries,
                            )
                            .await
                    } else if skip_summaries {
                        self.state
                            .manager
                            .get_thread_transcript(&thread_id, since_seq)
                            .await
                    } else {
                        self.state.manager.get_thread(&thread_id, since_seq).await
                    };
                    thread_response(page)
                }
                ClientRequest::ForkThread { thread_id, turn_id } => {
                    match self.state.manager.fork_thread(&thread_id, &turn_id).await {
                        Ok(forked) => {
                            // A fork runs in its source's workspace, which is
                            // normally already an authorised IDE root; authorise
                            // it again so a fork made against a restored source is
                            // reachable from IDE mode too.
                            if let Err(error) =
                                self.state.fs.allow_root(&forked.summary.workspace_path)
                            {
                                tracing::warn!(
                                    workspace_path = %forked.summary.workspace_path,
                                    %error,
                                    "IDE root not authorised"
                                );
                            }
                            self.audit(
                                "thread.forked",
                                Some("thread"),
                                Some(forked.thread_id.as_ref()),
                                json!({
                                    "source_thread": thread_id.as_str(),
                                    "source_turn": turn_id.as_str(),
                                }),
                            );
                            Ok(ResponseBody::ThreadForked {
                                thread_id: forked.thread_id,
                                summary: forked.summary,
                            })
                        }
                        Err(error) => Err(error.into_proto()),
                    }
                }
                ClientRequest::SendMessage {
                    thread_id,
                    text,
                    attachments,
                    steer,
                    turn_id,
                    client_message_id: Some(client_message_id),
                } => {
                    send_message_for_client(
                        &self.state,
                        thread_id,
                        text,
                        attachments,
                        if steer {
                            crate::threads::SendMode::Steer
                        } else {
                            crate::threads::SendMode::Queue
                        },
                        turn_id,
                        client_message_id,
                    )
                    .await
                }
                ClientRequest::SendMessage {
                    thread_id,
                    text,
                    attachments,
                    steer,
                    turn_id,
                    client_message_id: None,
                } => self
                    .state
                    .manager
                    .send_message_with(
                        &thread_id,
                        text,
                        attachments,
                        if steer {
                            crate::threads::SendMode::Steer
                        } else {
                            crate::threads::SendMode::Queue
                        },
                        turn_id,
                    )
                    .await
                    .map(message_accepted)
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::CompactThread { thread_id, focus } => {
                    let result = self
                        .state
                        .manager
                        .compact_thread(&thread_id, focus.as_deref())
                        .await;
                    result
                        .map(|owner| ResponseBody::CompactStarted { thread_id, owner })
                        .map_err(crate::threads::ManagerError::into_proto)
                }
                ClientRequest::RewindThread {
                    thread_id,
                    before_item_id,
                    restore_files,
                } => {
                    let result = self
                        .state
                        .manager
                        .rewind_thread(&thread_id, &before_item_id, restore_files)
                        .await;
                    if let Ok(prompt) = &result {
                        self.audit(
                            "thread.rewound",
                            Some("thread"),
                            Some(thread_id.as_ref()),
                            json!({
                                "before_item_id": before_item_id,
                                "files_restored": prompt.files_restored,
                                "method": prompt.method,
                            }),
                        );
                    }
                    result
                        .map(|prompt| ResponseBody::Rewound { prompt })
                        .map_err(crate::threads::ManagerError::into_proto)
                }
                ClientRequest::RewindPlan {
                    thread_id,
                    before_item_id,
                } => self
                    .state
                    .manager
                    .rewind_plan(&thread_id, &before_item_id)
                    .await
                    .map(|plan| ResponseBody::RewindPlan { plan })
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::GetGitSettings => Ok(ResponseBody::GitSettings {
                    settings: self.state.git_settings.get(),
                }),
                ClientRequest::SetGitForkPrsEnabled { enabled } => {
                    match self.state.git_settings.authorize_fork_prs(enabled) {
                        Err(refusal) => Err(refusal),
                        Ok(()) => match self.state.git_settings.set_fork_prs(enabled) {
                            Ok(settings) => Ok(ResponseBody::GitSettings { settings }),
                            Err(error) => Err(ProtoError::plain(
                                ProtoErrorCode::Internal,
                                format!("could not save the fork pull request switch: {error}"),
                            )),
                        },
                    }
                }
                ClientRequest::GetRewindSettings => Ok(ResponseBody::RewindSettings {
                    settings: self.state.rewind_settings.get(),
                }),
                ClientRequest::GetCompactionSettings => Ok(ResponseBody::CompactionSettings {
                    settings: self.state.manager.compaction_settings(),
                }),
                ClientRequest::SetCompactionCheckpoints { enabled } => {
                    match self.state.manager.set_compaction_checkpoints(enabled) {
                        Ok(settings) => Ok(ResponseBody::CompactionSettings { settings }),
                        Err(error) => Err(ProtoError::plain(
                            ProtoErrorCode::Internal,
                            format!("could not save the compaction checkpoints switch: {error}"),
                        )),
                    }
                }
                ClientRequest::SetRewindSettingsEnabled { enabled } => {
                    match self.state.rewind_settings.set_files_enabled(enabled) {
                        Ok(settings) => {
                            // The thread manager enforces the switch at the
                            // moment of the request and advertises it in every
                            // summary.
                            self.state
                                .manager
                                .set_file_rewind_enabled(settings.files_enabled);
                            Ok(ResponseBody::RewindSettings { settings })
                        }
                        Err(error) => Err(ProtoError::plain(
                            ProtoErrorCode::Internal,
                            format!("could not save the rewind switch: {error}"),
                        )),
                    }
                }
                ClientRequest::GetThreadQueue { thread_id, offset } => self
                    .state
                    .manager
                    .thread_queue(&thread_id, offset)
                    .await
                    .map(|page| ResponseBody::ThreadQueue {
                        thread_id: page.thread_id,
                        next_offset: offset.saturating_add(page.queued.len() as u32),
                        queued: page.queued,
                        total: page.total,
                        revision: page.revision,
                    })
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::QueueMessage {
                    expected_revision,
                    thread_id,
                    message_id,
                    action,
                } => {
                    let audit_action = match &action {
                        rein_protocol::QueueAction::Edit { .. } => "thread.queue.edited",
                        rein_protocol::QueueAction::Remove => "thread.queue.removed",
                        rein_protocol::QueueAction::Move { .. } => "thread.queue.moved",
                        rein_protocol::QueueAction::SendNow { .. } => "thread.queue.sent_now",
                        rein_protocol::QueueAction::Steer { .. } => "thread.queue.steered",
                    };
                    let result = self
                        .state
                        .manager
                        .queue_message_at(&thread_id, &message_id, action, expected_revision)
                        .await;
                    if result.is_ok() {
                        self.audit(
                            audit_action,
                            Some("thread"),
                            Some(thread_id.as_str()),
                            json!({}),
                        );
                    }
                    result
                        .map(|update| ResponseBody::QueueUpdated {
                            thread_id: update.thread_id,
                            queued: update.queued,
                            total: update.total,
                            revision: update.revision,
                            seq: update.seq,
                            steer_declined: update.steer_declined,
                        })
                        .map_err(crate::threads::ManagerError::into_proto)
                }
                // Also run on their own for a `once` copy (ADR-210).
                request @ (ClientRequest::Interrupt { .. }
                | ClientRequest::RespondApproval { .. }
                | ClientRequest::SetThreadTab { .. }
                | ClientRequest::SetThreadRuntimeMode { .. }
                | ClientRequest::SetThreadModel { .. }
                | ClientRequest::SetThreadReasoningEffort { .. }
                | ClientRequest::SetThreadFast { .. }) => self.thread_action(request).await,
                ClientRequest::SwitchThreadHarness {
                    thread_id,
                    harness,
                    agent_id,
                    model,
                } => self
                    .state
                    .manager
                    .switch_thread_harness(
                        &thread_id,
                        crate::provider_switch::SwitchRequest {
                            harness,
                            agent_id,
                            model,
                        },
                    )
                    .await
                    .map(|outcome| ResponseBody::ThreadSwitched {
                        summary: outcome.summary,
                        dropped: outcome.dropped,
                    })
                    .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::Snooze {
                    thread_id,
                    until,
                    placement,
                } => match (until, placement) {
                    (Some(_), Some(_)) => Err(crate::threads::ManagerError::InvalidRequest(
                        "a placement only goes with a wake (until: null)".into(),
                    )),
                    (None, Some(placement)) => {
                        handlers::thread_lifecycle::arrange_into_active(
                            &self.state.manager,
                            &thread_id,
                            placement,
                            false,
                            None,
                        )
                        .await
                    }
                    (until, None) => self.state.manager.snooze(&thread_id, until).await,
                }
                .map(|_| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
                ClientRequest::Subscribe {
                    watch_damaged_threads,
                    since_boot_id,
                    topics,
                    since_seq,
                    accepts_snapshot,
                    thread_ids,
                } => {
                    let watch = watch_damaged_threads == Some(true)
                        && topics
                            .iter()
                            .any(|topic| matches!(topic, Topic::Threads | Topic::All));
                    *self
                        .topics
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = topics;
                    // Applied before the replay, so the replay and the live
                    // stream after it leave out the same rows (ADR-114).
                    if let Some(thread_ids) = thread_ids {
                        self.thread_watch.set(thread_ids);
                    }
                    let result = self
                        .subscribe(since_seq, accepts_snapshot, since_boot_id.as_deref())
                        .await;
                    if result.is_ok() {
                        self.watch_damage.send_replace(watch);
                    }
                    result
                }
                ClientRequest::WatchThreads { thread_ids } => {
                    self.thread_watch.set(thread_ids);
                    Ok(ResponseBody::Ack)
                }
                ClientRequest::TerminalOpen {
                    thread_id,
                    host,
                    cwd,
                    shell,
                    args,
                    cols,
                    rows,
                } => match self.require_device() {
                    Ok(device) => {
                        let opened = self
                            .state
                            .terminals
                            .open(
                                OpenSpec {
                                    thread_id,
                                    host,
                                    cwd,
                                    shell,
                                    args,
                                    env: Vec::new(),
                                    cols,
                                    rows,
                                },
                                &device,
                            )
                            .await;
                        if let Ok(terminal) = &opened {
                            self.audit(
                            "terminal.opened",
                            Some("terminal"),
                            Some(terminal.terminal_id.as_ref()),
                            json!({"thread_id": terminal.thread_id.as_ref().map(|id| id.as_ref())}),
                        );
                        }
                        opened
                            .map(|terminal| ResponseBody::TerminalOpened { terminal })
                            .map_err(crate::terminal::TerminalError::into_proto)
                    }
                    Err(error) => Err(error),
                },
                ClientRequest::TerminalAttach {
                    terminal_id,
                    cols,
                    rows,
                    reply_positions_v2,
                    snapshot_parts,
                } => {
                    let terminals = Arc::clone(&self.state.terminals);
                    let viewer_id = self.viewer_id;
                    let limit = self.frame_limit();
                    let mut viewer = Viewer::for_connection(
                        self.tx.clone(),
                        limit,
                        snapshot_parts.unwrap_or(false),
                    );
                    let devices = Arc::clone(&self.state.devices);
                    let origin = self.origin.clone();
                    viewer.paste_budget = Arc::clone(&self.paste_budget);
                    viewer.input_allowed = Box::new(move || {
                        crate::remote::authorize_scope(&devices, &origin, PairScope::Terminal)
                            .is_ok()
                    });
                    match tokio::task::spawn_blocking(move || {
                        terminals.attach(
                            &terminal_id,
                            viewer_id,
                            viewer,
                            cols,
                            rows,
                            reply_positions_v2,
                        )
                    })
                    .await
                    {
                        Ok(Ok(mut attached)) => {
                            let reply = response_frame(id, attached.response(), limit);
                            let announcement = self.replies().reply(reply);
                            if announcement.announce_stream(&self.tx).await {
                                attached.start(viewer_id).await;
                            } else {
                                attached
                                    .session
                                    .remove_viewer_if(viewer_id, &attached.viewer);
                            }
                            return None;
                        }
                        Ok(Err(error)) => Err(error.into_proto()),
                        Err(_) => Err(ProtoError::new(
                            ProtoErrorCode::Internal,
                            "Could not capture the terminal screen",
                            "Attach again",
                        )),
                    }
                }
                ClientRequest::TerminalList { thread_id } => Ok(ResponseBody::Terminals {
                    terminals: self.state.terminals.list(thread_id.as_ref()),
                }),
                ClientRequest::TerminalResize {
                    terminal_id,
                    cols,
                    rows,
                } => self
                    .state
                    .terminals
                    .resize(&terminal_id, self.viewer_id, cols, rows)
                    .map(|()| ResponseBody::Ack)
                    .map_err(crate::terminal::TerminalError::into_proto),
                ClientRequest::TerminalAck {
                    terminal_id,
                    up_to_chunk,
                } => self
                    .state
                    .terminals
                    .ack(&terminal_id, self.viewer_id, up_to_chunk)
                    .map(|()| ResponseBody::Ack)
                    .map_err(crate::terminal::TerminalError::into_proto),
                ClientRequest::TerminalClose { terminal_id } => {
                    match self.state.terminals.start_close(&terminal_id) {
                        // Answered once the shell ended, from its own task: a
                        // shell that ignores its hangup takes over two
                        // seconds, and everything else this client sends
                        // must not wait for it.
                        Ok(closing) => {
                            let tx = self.replies();
                            let limit = self.frame_limit();
                            tokio::spawn(async move {
                                let _ = closing.await;
                                let reply = response_frame(id, ResponseBody::Ack, limit);
                                let _ = tx.send(reply).await;
                            });
                            return None;
                        }
                        Err(error) => Err(error.into_proto()),
                    }
                }
                ClientRequest::TerminalDetach { terminal_id } => self
                    .state
                    .terminals
                    .detach(&terminal_id, self.viewer_id)
                    .map(|()| ResponseBody::Ack)
                    .map_err(crate::terminal::TerminalError::into_proto),
                // ------------------------------------------------------------------
                // IDE mode: workspace-scoped filesystem, search, watch and git.
                // Every path is resolved daemon-side; the client never sends an
                // absolute target.
                // ------------------------------------------------------------------
                ClientRequest::FsSearch {
                    host,
                    workspace,
                    query,
                    regex,
                    case_sensitive,
                    glob,
                    max_results,
                } => {
                    if let Some(error) = self.local_host_error(&host) {
                        return Some(refused(timer, id, error));
                    }
                    let request = ClientRequest::FsSearch {
                        host,
                        workspace,
                        query,
                        regex,
                        case_sensitive,
                        glob,
                        max_results,
                    };
                    let gate = match reads::Gate::new(self, &request) {
                        Ok(gate) => gate,
                        Err(e) => return Some(error_frame(id, e)),
                    };
                    let saved = match self.reads.after_saves(id, text.len(), &request, &gate) {
                        Ok(saved) => saved,
                        Err(frame) => return Some(frame),
                    };
                    let fs = Arc::clone(&self.state.fs);
                    let search_id = fs.next_search_id();
                    let response_id = search_id.clone();
                    let tx = self.replies();
                    let seq = self.last_seq.load(Ordering::Relaxed);
                    let limit = self.frame_limit();
                    self.searches.retain(|_, handle| !handle.is_finished());
                    if self.searches.len() >= 32 {
                        return Some(reads::busy(id));
                    }
                    let forwarder = tokio::spawn(async move {
                        static STARTS: Semaphore = Semaphore::const_new(8);
                        let deadline = tokio::time::Instant::now() + reads::READ_WAIT;
                        let Ok(_permits) = tokio::time::timeout_at(deadline, saved).await else {
                            let _ = gate
                                .answer(id, error_frame(id, reads::read_timeout()))
                                .await;
                            return;
                        };
                        if let Err(error) = gate.ready().await {
                            let _ = tx.send(error_frame(id, error)).await;
                            return;
                        }
                        let sid = response_id.clone();
                        let start = reads::bounded_read(&STARTS, move || {
                            let ClientRequest::FsSearch {
                                workspace,
                                query,
                                regex,
                                case_sensitive,
                                glob,
                                max_results,
                                ..
                            } = request
                            else {
                                unreachable!()
                            };
                            fs.search_named(
                                sid,
                                &workspace,
                                &query,
                                regex,
                                case_sensitive,
                                glob.as_deref(),
                                max_results,
                            )
                            .map_err(FsError::into_proto)
                        });
                        let result = tokio::time::timeout_at(
                            deadline,
                            checked_task(gate.permission(), start),
                        )
                        .await
                        .unwrap_or_else(|_| Err(reads::read_timeout()));
                        let rx = match result {
                            Ok((_, rx)) => rx,
                            Err(error) => {
                                let _ = gate.answer(id, error_frame(id, error)).await;
                                return;
                            }
                        };
                        if gate
                            .answer(
                                id,
                                response_frame(
                                    id,
                                    ResponseBody::FsSearchStarted {
                                        search_id: response_id.clone(),
                                    },
                                    limit,
                                ),
                            )
                            .await
                            .is_ok()
                        {
                            forward_search(response_id, rx, tx.tx, seq, Some(gate)).await;
                        }
                    });
                    self.searches.insert(search_id, forwarder);
                    return None;
                }
                ClientRequest::FsSearchCancel { search_id } => {
                    if let Some(handle) = self.searches.remove(&search_id) {
                        handle.abort();
                    }
                    Ok(ResponseBody::Ack)
                }
                ClientRequest::FsWatch { .. } => unreachable!("registered before dispatch"),
                ClientRequest::FsUnwatch { workspace } => {
                    self.watches.remove(&workspace);
                    Ok(ResponseBody::Ack)
                }
                ClientRequest::BeginUpload {
                    name,
                    size,
                    mime_hint,
                } => match self.upload_owner() {
                    Ok(owner) => self
                        .state
                        .blobs
                        .begin_upload(owner, &name, size, mime_hint)
                        .map(|upload| ResponseBody::UploadStarted { upload })
                        .map_err(BlobError::into_proto),
                    Err(error) => Err(error),
                },
                ClientRequest::CommitUpload { upload_id, blake3 } => {
                    let committed = match self.upload_owner() {
                        Ok(owner) => {
                            self.state
                                .blobs
                                .commit_upload(owner, &upload_id, &blake3)
                                .await
                        }
                        Err(error) => return Some(refused(timer, reply_id, error)),
                    };
                    committed
                        .map(|blob| ResponseBody::UploadCommitted { blob })
                        .map_err(BlobError::into_proto)
                }
                ClientRequest::AbortUpload { upload_id } => match self.upload_owner() {
                    Ok(owner) => self
                        .state
                        .blobs
                        .abort_upload(owner, &upload_id)
                        .map(|()| ResponseBody::Ack)
                        .map_err(BlobError::into_proto),
                    Err(error) => Err(error),
                },
                ClientRequest::QueryUpload { upload_id } => match self.upload_owner() {
                    Ok(owner) => self
                        .state
                        .blobs
                        .query_upload(owner, &upload_id)
                        .map(|upload| ResponseBody::UploadStatus { upload })
                        .map_err(BlobError::into_proto),
                    Err(error) => Err(error),
                },
                ClientRequest::GetBlob {
                    id,
                    range,
                    thumbnail,
                } => match self.start_blob(reply_id, &id, range, thumbnail).await {
                    Ok(()) => return None,
                    Err(error) => Err(error),
                },
                ClientRequest::ResolveMessageImage { thread_id, path } => self
                    .state
                    .message_images
                    .resolve(&thread_id, &path)
                    .await
                    .map(|image| ResponseBody::MessageImage { image }),
                other => Err(not_implemented(&other)),
            },
        };

        timer.outcome(&result);
        Some(match result {
            Ok(body) => response_frame(id, body, self.frame_limit()),
            Err(error) => error_frame(id, error),
        })
    }

    /// Thread actions answered on the connection's loop: a Stop, an
    /// approval answer and the thread's settings. A `once` copy runs them
    /// through here too (ADR-210).
    async fn thread_action(&self, request: ClientRequest) -> Result<ResponseBody, ProtoError> {
        match request {
            ClientRequest::Interrupt { thread_id, turn_id } => self
                .state
                .manager
                .interrupt_observed(&thread_id, turn_id.as_ref())
                .await
                .map(|()| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            ClientRequest::RespondApproval {
                thread_id,
                approval_id,
                decision,
                option_id,
            } => self
                .state
                .manager
                .respond_approval(
                    &thread_id,
                    &approval_id,
                    decision,
                    option_id,
                    self.device_id(),
                )
                .await
                .map(|()| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            ClientRequest::SetThreadTab {
                thread_id,
                tab,
                pinned,
            } => {
                // Settling fires the manager's settle hooks, which end the
                // guest link (ADR-044) and stop pull-request watches.
                self.state
                    .manager
                    .set_thread_tab(&thread_id, tab, pinned)
                    .await
                    .map(|_| ResponseBody::Ack)
                    .map_err(crate::threads::ManagerError::into_proto)
            }
            ClientRequest::SetThreadRuntimeMode { thread_id, mode } => self
                .state
                .manager
                .set_thread_runtime_mode(&thread_id, mode)
                .await
                .map(|_| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            ClientRequest::SetThreadModel { thread_id, model } => self
                .state
                .manager
                .set_thread_model(&thread_id, model)
                .await
                .map(|_| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            ClientRequest::SetThreadReasoningEffort { thread_id, effort } => self
                .state
                .manager
                .set_thread_reasoning_effort(&thread_id, effort)
                .await
                .map(|_| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            ClientRequest::SetThreadFast { thread_id, fast } => self
                .state
                .manager
                .set_thread_fast(&thread_id, fast)
                .await
                .map(|_| ResponseBody::Ack)
                .map_err(crate::threads::ManagerError::into_proto),
            other => Err(not_implemented(&other)),
        }
    }

    /// Runs a client action sent wrapped in `once` at most once for its id
    /// (ADR-210): the first copy runs, and every later copy, on this socket or
    /// another, gets that copy's answer without running it again.
    async fn handle_once(
        &self,
        id: u64,
        action_id: String,
        request: ClientRequest,
        timer: &mut crate::telemetry::RequestTimer,
    ) -> String {
        if !runs_once(&request) {
            return refused(
                timer,
                id,
                ProtoError::new(
                    ProtoErrorCode::InvalidRequest,
                    "only a thread action, a Stop or an approval answer can be sent once",
                    "Send the request without `once`",
                ),
            );
        }
        let device = self
            .device_id()
            .map(|device| device.as_str().to_owned())
            .unwrap_or_default();
        let key = format!("{device}/{action_id}");
        let fingerprint = serde_json::to_string(&request).unwrap_or_default();
        let running = loop {
            match self
                .state
                .manager
                .claim_action(key.clone(), fingerprint.clone())
            {
                crate::threads::action_ledger::Claim::Run(running) => break running,
                crate::threads::action_ledger::Claim::Done(outcome) => {
                    timer.outcome(&*outcome);
                    return outcome_frame(id, *outcome, self.frame_limit());
                }
                crate::threads::action_ledger::Claim::Wait(mut first) => {
                    // Closed when the first copy finished or was cut off.
                    let _ = first.changed().await;
                }
                crate::threads::action_ledger::Claim::Mismatch => {
                    return refused(
                        timer,
                        id,
                        ProtoError::new(
                            ProtoErrorCode::InvalidRequest,
                            "that action id was already used for another request",
                            "Send each action with its own id",
                        ),
                    );
                }
            }
        };
        if let Err(error) =
            crate::remote::authorize_scopes(&self.state.devices, &self.origin, &request)
        {
            return refused(timer, id, error);
        }
        let outcome = match handlers::Service::of(&request) {
            Some(service) => service.handle(self, request).await,
            None => self.thread_action(request).await,
        };
        timer.outcome(&outcome);
        running.finish(&outcome);
        outcome_frame(id, outcome, self.frame_limit())
    }

    fn require_device(&self) -> Result<DeviceInfo, ProtoError> {
        let mut device = self.device.clone().ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::Unauthorized,
                "the connection has not completed the Hello handshake",
                "Send Hello with the device identity before opening a terminal",
            )
        })?;
        if self.origin.is_remote() {
            // Never let a remote client name the device that owns its
            // terminals or writes: use the registry/verified key instead.
            device.device_id = self.device_id().ok_or_else(|| {
                ProtoError::new(
                    ProtoErrorCode::Unauthorized,
                    "this session has no verified device identity",
                    "Pair the device again so the daemon can record its key",
                )
            })?;
        }
        Ok(device)
    }

    /// Handles one client-to-daemon binary frame.
    ///
    /// PTY input is the only binary frame a client sends today. It is applied
    /// directly and errors are reported as events because the frame carries no
    /// request id to answer.
    fn handle_binary(&mut self, bytes: &[u8]) -> Option<Outbound> {
        let seq = self.last_seq.load(Ordering::Relaxed);
        if !self.hello_done {
            return Some(Outbound::Text(binary_error_frame(
                seq,
                ProtoError::new(
                    ProtoErrorCode::Unauthorized,
                    "the connection has not completed the Hello handshake",
                    "Send Hello with the device identity before binary frames",
                ),
            )));
        }
        let frame = match BinaryFrame::decode(bytes) {
            Ok(frame) => frame,
            Err(error) => {
                return Some(Outbound::Text(binary_error_frame(
                    seq,
                    ProtoError::new(
                        ProtoErrorCode::InvalidRequest,
                        format!("malformed binary frame: {error}"),
                        format!(
                            "The binary header is {BINARY_HEADER_LEN} bytes; see the protocol docs"
                        ),
                    ),
                )));
            }
        };
        match frame.kind {
            // A viewer typing into a PTY.
            BinaryKind::PtyInput => {
                // Only a new app requests this result. The response goes to
                // this connection alone and echoes the exact final flag word.
                let confirm = frame.seq >> 4 != 0 && matches!(frame.seq & 15, 10 | 12);
                let result = |ok: bool| {
                    Outbound::Binary(
                        BinaryFrame {
                            kind: BinaryKind::PtyPasteResult,
                            stream_id: frame.stream_id,
                            seq: frame.seq,
                            payload: vec![u8::from(ok)],
                        }
                        .encode(),
                    )
                };
                // Stream ids are small sequential integers, so possession of
                // one proves nothing: the same scope a TerminalAttach needs,
                // and a viewer this very connection attached, are required.
                if let Err(error) = crate::remote::authorize_scope(
                    &self.state.devices,
                    &self.origin,
                    PairScope::Terminal,
                ) {
                    if confirm {
                        return Some(result(false));
                    }
                    return Some(Outbound::Text(binary_error_frame(seq, error)));
                }
                // `seq` is a flag word for input: bit 0 marks xterm's own
                // answer to a terminal query, bits 1-32 name the output chunk
                // that carried the query's first byte and bits 33-52 name the
                // query's index among the queries that start there. An old
                // client sends only bit 0; an old daemon ignored `seq`
                // altogether and wrote the frame as ordinary input, which
                // still works.
                let reply = if frame.seq & rein_protocol::PTY_INPUT_REPLY == 0 {
                    QueryReply::input(frame.seq)
                } else {
                    match rein_protocol::pty_input_reply_position(frame.seq) {
                        Some(position) => QueryReply::At {
                            position,
                            ordinal: rein_protocol::pty_input_reply_ordinal(frame.seq),
                        },
                        None => QueryReply::Unpositioned,
                    }
                };
                match self.state.terminals.input_by_stream(
                    frame.stream_id,
                    self.viewer_id,
                    &frame.payload,
                    reply,
                ) {
                    accepted if confirm => Some(result(accepted.is_ok())),
                    Ok(()) => None,
                    Err(error) => Some(Outbound::Text(binary_error_frame(seq, error.into_proto()))),
                }
            }
            // An attachment uploader sending the next chunk. Acknowledge on the
            // same stream so the sender can advance without a round trip.
            BinaryKind::BlobChunk => {
                if let Err(error) = crate::remote::authorize_scope(
                    &self.state.devices,
                    &self.origin,
                    PairScope::Approve,
                ) {
                    return Some(Outbound::Text(binary_error_frame(seq, error)));
                }
                let owner = match self.upload_owner() {
                    Ok(owner) => owner,
                    Err(error) => return Some(Outbound::Text(binary_error_frame(seq, error))),
                };
                match self.state.blobs.append_chunk(
                    owner,
                    frame.stream_id,
                    frame.seq,
                    &frame.payload,
                ) {
                    Ok(_) => Some(Outbound::Binary(
                        BinaryFrame::new(BinaryKind::Ack, frame.stream_id, frame.seq).encode(),
                    )),
                    Err(error) => Some(Outbound::Text(binary_error_frame(seq, error.into_proto()))),
                }
            }
            // Preview tunnel bytes and credit (ADR-158). Stream ids are this
            // connection's own, so a frame can only reach a tunnel it opened;
            // the scope is checked again because the device's grant can
            // change while the tunnel is open.
            BinaryKind::TunnelData | BinaryKind::TunnelAck => {
                if let Err(error) = crate::remote::authorize_scope(
                    &self.state.devices,
                    &self.origin,
                    PairScope::Terminal,
                ) {
                    self.local_servers.tunnels.close(frame.stream_id);
                    return Some(Outbound::Text(binary_error_frame(seq, error)));
                }
                if frame.kind == BinaryKind::TunnelAck {
                    self.local_servers.tunnels.ack(frame.stream_id, frame.seq);
                    return None;
                }
                match self
                    .local_servers
                    .tunnels
                    .data(frame.stream_id, frame.payload)
                {
                    Ok(()) => None,
                    Err(error) => Some(Outbound::Text(binary_error_frame(seq, error))),
                }
            }
            // A client says it drew a device still (ADR-153): an empty
            // `device_frame` whose seq is the newest still it drew. Stream ids
            // are this connection's own.
            BinaryKind::DeviceFrame if frame.payload.is_empty() => {
                self.devices.ack(frame.stream_id, frame.seq);
                None
            }
            // The same for a tab of the computer's own browser (ADR-283).
            BinaryKind::BrowserFrame if frame.payload.is_empty() => {
                self.state
                    .server_browser
                    .drew(self.browser_connection, frame.stream_id, frame.seq);
                None
            }
            other => Some(Outbound::Text(binary_error_frame(
                seq,
                ProtoError::new(
                    ProtoErrorCode::InvalidRequest,
                    format!("binary {other:?} frames are not accepted from clients"),
                    "Clients send only pty_input, blob_chunk, tunnel_data, tunnel_ack and an empty device_frame or browser_frame; output is daemon-to-client",
                ),
            ))),
        }
    }

    async fn send(&self, message: Outbound) -> Result<(), mpsc::error::SendError<Outbound>> {
        self.tx.send(message).await
    }

    /// Capture the requester before handing work to a background task.
    fn replies(&self) -> ReplySender {
        ReplySender {
            tx: self.tx.clone(),
            paired: self.page_queue.paired(),
        }
    }

    fn reply_outbound(&mut self, reply: String) -> Outbound {
        let bulk = std::mem::take(&mut self.bulk_reply);
        ReplySender::message(self.page_queue.paired(), reply, bulk)
    }

    /// Serves `Subscribe`: replays the journal after `since_seq`, then goes
    /// live (ADR-003, ADR-094).
    ///
    /// The head is read under the manager's append lock, which is released
    /// at once: a long replay never stalls a turn that wants to append. The
    /// rows at or below that head never change, so they stream in pages
    /// afterwards. This connection's journal forwarder waits on the replay
    /// gate meanwhile, so every live event (above the head) still reaches the
    /// wire after the replay. A gap longer than the replay cap is not sent to
    /// a client that can reload instead: it hears `snapshot_required`.
    ///
    /// A connection that named the threads it follows (ADR-114) is replayed
    /// only what its live stream carries, and only those rows count toward
    /// the cap: another thread's tokens neither ride along nor force a
    /// reload. `replay_through` still names the head, so the client's cursor
    /// moves past what was left out.
    async fn subscribe(
        &self,
        since_seq: Option<u64>,
        accepts_snapshot: bool,
        since_boot_id: Option<&str>,
    ) -> Result<ResponseBody, ProtoError> {
        self.subscribe_within(
            since_seq,
            accepts_snapshot,
            ReplayLimits::DEFAULT,
            since_boot_id,
        )
        .await
    }

    /// [`Connection::subscribe`] with explicit replay caps.
    async fn subscribe_within(
        &self,
        since_seq: Option<u64>,
        accepts_snapshot: bool,
        limits: ReplayLimits,
        since_boot_id: Option<&str>,
    ) -> Result<ResponseBody, ProtoError> {
        let manager = &self.state.manager;
        // Previous boots' boundaries are immutable. Read before taking the
        // append lane, and never let a regrown head validate a replaced gap.
        let replaced = match (since_seq, since_boot_id) {
            (Some(seq), Some(boot)) if boot != manager.boot_id() => manager
                .subscription_journal()
                .boot_end(boot)
                .await
                .map_err(|error| {
                    crate::threads::ManagerError::Internal(error.to_string()).into_proto()
                })?
                .is_none_or(|end| seq > end),
            _ => false,
        };
        if replaced && !accepts_snapshot {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                "The saved history no longer matches this computer",
                "Reload the thread list and open threads",
            ));
        }
        // Queue behind a replay on this connection before reserving a
        // reader. Never wait for either while excluding appends.
        let gate = if since_seq.is_some() {
            Some(self.replay_gate.write().await)
        } else {
            None
        };
        let journal_error = |error: crate::journal::JournalError| {
            crate::threads::ManagerError::Internal(error.to_string()).into_proto()
        };
        let read = manager
            .subscription_journal()
            .reserve_head()
            .await
            .map_err(journal_error)?;
        let guard = manager.lock_append().await;
        let head = read.await.map_err(journal_error)?;
        let Some(since) = since_seq else {
            // Keep the lane until live so an append cannot fall between
            // the head and ready. The reader is already free.
            let replay_through = head;
            #[cfg(test)]
            if let Some(pause) = &limits.pause {
                pause.head_fixed.notify_one();
                pause.resume.notified().await;
            }
            // A live event above the head may already have been forwarded;
            // the cursor only ever moves forward.
            self.last_seq.fetch_max(replay_through, Ordering::Relaxed);
            self.ready.store(true, Ordering::Relaxed);
            drop(guard);
            return Ok(ResponseBody::Subscribed {
                replay_through,
                snapshot_required: false,
            });
        };

        drop(guard);
        #[cfg(test)]
        if let Some(pause) = &limits.pause {
            pause.head_fixed.notify_one();
            pause.resume.notified().await;
        }

        // The set the connection follows now: `Subscribe` applied its own
        // before this, and the live forwarder reads the same one.
        let followed_set = self.thread_watch.followed();
        let followed = followed_set
            .as_deref()
            .map(|threads| crate::journal::FollowedThreads {
                threads,
                max_scanned: limits.scanned,
            });

        let mut snapshot_required = false;
        if replaced || since > head {
            // A cursor past the head belongs to another journal (or one that
            // was wiped): there is nothing to replay, and the client must not
            // keep a cursor this journal never issued.
            snapshot_required = accepts_snapshot;
        } else if accepts_snapshot && since < head {
            // The count stops one past the cap: a long gap is never scanned whole.
            let gap = manager
                .global_gap(since, head, limits.events, followed)
                .await
                .map_err(crate::threads::ManagerError::into_proto)?;
            snapshot_required =
                gap.cut_short || gap.events > limits.events || gap.bytes > limits.bytes;
        }

        if !snapshot_required {
            let mut after = since;
            'pages: while after < head {
                let page = manager
                    .replay_global_page(after, head, limits.page, followed)
                    .await
                    .map_err(crate::threads::ManagerError::into_proto)?;
                let Some(last) = page.last() else {
                    break;
                };
                after = last.seq;
                for event in page {
                    let frame = ServerFrame::Event {
                        seq: event.seq,
                        event: event.event,
                    };
                    // A replayed event is bulk the daemon composed, not a
                    // live delta (ADR-211).
                    if let Ok(text) = serde_json::to_string(&frame)
                        && self.send(Outbound::Bulk(text)).await.is_err()
                    {
                        break 'pages;
                    }
                }
            }
        }

        self.last_seq.fetch_max(head, Ordering::Relaxed);
        self.ready.store(true, Ordering::Relaxed);
        drop(gate);
        Ok(ResponseBody::Subscribed {
            replay_through: head,
            snapshot_required,
        })
    }
}

/// How much of a gap a subscribe replays (ADR-094).
#[derive(Clone, Debug)]
struct ReplayLimits {
    /// The longest gap, in events, replayed to a client that can reload
    /// instead. Beyond it the client reloads its list and open threads, which
    /// costs one bounded read each instead of every event since it left.
    events: u64,
    /// The most stored event text replayed to such a client.
    bytes: u64,
    /// The most journal rows read to size a filtered gap (ADR-114). Rows a
    /// connection does not follow are not counted but still cost a read, so
    /// a longer stretch asks for a reload like an over-long gap.
    scanned: u64,
    /// Events read from the journal per replay page.
    page: usize,
    /// Stops a replay right after it fixed its head, until resumed (tests).
    #[cfg(test)]
    pause: Option<Arc<ReplayPause>>,
}

/// A replay held between fixing its head and streaming (tests).
#[cfg(test)]
#[derive(Debug, Default)]
struct ReplayPause {
    head_fixed: Notify,
    resume: Notify,
}

impl ReplayLimits {
    const DEFAULT: Self = Self {
        events: 2_000,
        bytes: 8 * 1024 * 1024,
        scanned: 50_000,
        page: 256,
        #[cfg(test)]
        pause: None,
    };
}

/// Main-queue frames the writer sends for each preview tunnel frame while
/// both have frames waiting (ADR-205): thread events, terminal output and
/// replies go first, and page bytes still move during a busy turn.
const MAIN_FRAMES_PER_TUNNEL_FRAME: u32 = 4;

/// Preview tunnel frames one connection may have waiting for its writer
/// (ADR-205). Tunnel pumps wait on this budget, never on the main queue, so
/// page bytes can neither delay a thread's events by more than a few frames
/// nor fill the queue the journal forwarder overflows on.
pub const TUNNEL_QUEUE_CAPACITY: usize = 32;

/// Download pieces queued for a paired session's writer, besides the one that
/// waits for room in the session's window. The files are read no faster than
/// the client takes them, so more would only use memory.
const DOWNLOAD_QUEUE_CAPACITY: usize = 1;

/// Bind a paired reader to the engine that asked for the download. Carry
/// that binding through the queue, including across a takeover between reads.
type DownloadPiece = (SessionSender, Vec<u8>, Option<Permission>);

#[derive(Clone)]
enum DownloadQueue {
    Plain(mpsc::Sender<Outbound>),
    Paired {
        sender: SessionSender,
        queue: mpsc::Sender<DownloadPiece>,
    },
}

impl DownloadQueue {
    fn paired(&self) -> Option<SessionSender> {
        match self {
            Self::Plain(_) => None,
            Self::Paired { sender, .. } => Some(sender.clone()),
        }
    }

    fn announcement(&self, text: String, written: oneshot::Sender<()>) -> Outbound {
        Outbound::Reply {
            permission: None,
            text,
            paired: self.paired().map(Box::new),
            bulk: false,
            written: Some(written),
        }
    }

    async fn send(&self, bytes: Vec<u8>) -> Result<(), ()> {
        self.send_checked(bytes, None).await
    }

    async fn send_checked(&self, bytes: Vec<u8>, gate: Option<&reads::Gate>) -> Result<(), ()> {
        let check = || gate.map(|g| g.check()).transpose().map_err(|_| ());
        match self {
            Self::Plain(queue) => {
                let room = queue.reserve().await.map_err(|_| ())?;
                check()?;
                room.send(Outbound::Binary(bytes));
            }
            Self::Paired { sender, queue } => {
                sender.check_engine().map_err(|_| ())?;
                let room = queue.reserve().await.map_err(|_| ())?;
                sender.check_engine().map_err(|_| ())?;
                check()?;
                room.send((
                    sender.clone(),
                    bytes,
                    gate.and_then(reads::Gate::permission),
                ));
            }
        }
        Ok(())
    }
}

/// A deferred reply belongs to the engine that requested it, even if a
/// replacement reuses the same request id before the work completes.
#[derive(Clone)]
struct ReplySender {
    tx: mpsc::Sender<Outbound>,
    paired: Option<SessionSender>,
}

impl ReplySender {
    fn message(paired: Option<SessionSender>, text: String, bulk: bool) -> Outbound {
        match paired {
            Some(sender) => Outbound::Reply {
                permission: None,
                text,
                paired: Some(Box::new(sender)),
                bulk,
                written: None,
            },
            None if bulk => Outbound::Bulk(text),
            None => Outbound::Text(text),
        }
    }

    fn reply(&self, text: String) -> Outbound {
        Self::message(self.paired.clone(), text, false).guarded(current_permission())
    }

    async fn send(&self, text: String) -> Result<(), mpsc::error::SendError<Outbound>> {
        self.tx.send(self.reply(text)).await
    }
}

/// What only a paired session's writer has.
struct PairedLane {
    /// The session, for bulk frames (ADR-211) and downloads.
    sender: SessionSender,
    /// Pieces of files and attachments. Apart from the tunnel queue, so a
    /// piece that waits for the client never holds back a preview's bytes.
    downloads: mpsc::Receiver<DownloadPiece>,
}

/// How a paired session's next download piece went.
struct DownloadTurn {
    /// The queue, handed back for the next turn.
    downloads: mpsc::Receiver<DownloadPiece>,
    /// `None` when nothing will be queued any more.
    sent: Option<Result<(), SecureError>>,
}

/// Takes the next download piece and waits until the session's window has room
/// for it. Kept across the writer's turns, it holds the connection's only
/// waiting piece; dropped, it withdraws that piece.
async fn next_download(mut downloads: mpsc::Receiver<DownloadPiece>) -> DownloadTurn {
    let sent = match downloads.recv().await {
        Some((sender, bytes, permission)) => {
            if permission.is_some_and(|p| p.check().is_err()) {
                Some(Err(SecureError::Replaced))
            } else {
                Some(sender.send_download(AppFrame::binary(bytes)).await)
            }
        }
        None => None,
    };
    DownloadTurn { downloads, sent }
}

/// The next step of the two queues behind the main one, whichever is ready;
/// `download_first` settles it when both are. A closed queue is skipped, and
/// with both closed this never resolves. Cancel-safe: a download that waits
/// stays in `download`.
async fn next_behind<F>(
    tunnel: &mut mpsc::Receiver<Outbound>,
    tunnel_open: bool,
    mut download: Pin<&mut F>,
    download_open: bool,
    download_first: bool,
) -> Source
where
    F: Future<Output = Option<DownloadTurn>>,
{
    if download_first {
        tokio::select! {
            biased;
            turn = &mut download, if download_open => Source::Download(turn),
            message = tunnel.recv(), if tunnel_open => Source::Tunnel(message),
            else => std::future::pending().await,
        }
    } else {
        tokio::select! {
            biased;
            message = tunnel.recv(), if tunnel_open => Source::Tunnel(message),
            turn = &mut download, if download_open => Source::Download(turn),
            else => std::future::pending().await,
        }
    }
}

/// Sends one queued message. `Err` means the client stopped reading.
///
/// `bulk` is the paired session's sender: an [`Outbound::Bulk`] frame goes
/// through it, so the transport may compress it before sealing (ADR-211).
/// It shares the session's one queue with the sink, so order is kept.
async fn write_outbound<S>(
    sink: &mut futures::stream::SplitSink<S, Message>,
    message: Outbound,
    chunked: bool,
    bulk: Option<&rein_transport::server::SessionSender>,
) -> Result<(), ()>
where
    S: Sink<Message> + Unpin + Send + 'static,
{
    // A paired transport closes on a frame over its limit. Split only there;
    // the plain loopback path keeps delivering its listings and reads whole.
    let split = |text: String| {
        if chunked {
            chunked_frames(&text, WIRE_CHUNK_BYTES)
        } else {
            vec![text]
        }
    };
    let message = match (message, bulk) {
        (Outbound::Bulk(text), Some(bulk)) => {
            for frame in split(text) {
                if bulk
                    .send_bulk(rein_transport::AppFrame::text(frame))
                    .is_err()
                {
                    return Err(());
                }
            }
            return Ok(());
        }
        (message, _) => message,
    };
    match message {
        Outbound::Text(text) | Outbound::Bulk(text) => {
            for frame in split(text) {
                let sent =
                    tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Text(frame.into())))
                        .await;
                if !matches!(sent, Ok(Ok(()))) {
                    return Err(());
                }
            }
            Ok(())
        }
        Outbound::Screen(_, grant) if grant.check().is_err() => Ok(()),
        Outbound::Screen(bytes, _) | Outbound::Binary(bytes) => {
            tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Binary(bytes.into())))
                .await
                .map_err(|_| ())?
                .map_err(|_| ())
        }
        Outbound::TunnelAck(ack) => tokio::time::timeout(
            WRITE_TIMEOUT,
            sink.send(Message::Binary(ack.frame().into())),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ()),
        Outbound::Reply {
            text,
            paired,
            bulk,
            written,
            permission,
        } => {
            let revoked = || permission.as_ref().is_some_and(|p| p.check().is_err());
            if revoked() {
                return Ok(());
            }
            for frame in split(text) {
                if revoked() {
                    return Ok(());
                }
                if let Some(sender) = &paired {
                    match sender.send_reply(frame, bulk) {
                        Ok(()) => {}
                        Err(SecureError::Replaced) => return Ok(()),
                        Err(_) => return Err(()),
                    }
                } else {
                    tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Text(frame.into())))
                        .await
                        .map_err(|_| ())?
                        .map_err(|_| ())?;
                }
            }
            if let Some(written) = written {
                let _ = written.send(());
            }
            Ok(())
        }
    }
}

/// Which queue a message came from.
enum Source {
    Main(Option<Outbound>),
    Tunnel(Option<Outbound>),
    /// A paired session's download piece was admitted or refused.
    Download(Option<DownloadTurn>),
    Overflowed,
}

/// Writes a connection's queues to its client: `rx` first, and behind it the
/// preview tunnels and, on a `paired` session, the downloads, by turns.
///
/// A download piece that waits for the client to take earlier ones is only
/// polled next to everything else, so live output, replies, page bytes, an
/// overflow and the close all go on meanwhile.
async fn writer_loop<S>(
    mut sink: futures::stream::SplitSink<S, Message>,
    mut rx: mpsc::Receiver<Outbound>,
    mut tunnel: mpsc::Receiver<Outbound>,
    overflowed: Arc<AtomicBool>,
    notify: Arc<Notify>,
    chunked: bool,
    paired: Option<PairedLane>,
) where
    S: Sink<Message> + Unpin + Send + 'static,
{
    let (bulk, downloads) = paired
        .map(|paired| (paired.sender, paired.downloads))
        .unzip();
    let bulk = bulk.as_ref();
    let mut tunnel_open = true;
    let mut download_open = downloads.is_some();
    // The one download piece this connection may have waiting for room.
    let mut download = std::pin::pin!(OptionFuture::from(downloads.map(next_download)));
    // Whether a download piece goes before a tunnel frame when both are ready:
    // neither may keep the other waiting.
    let mut download_first = false;
    // Main frames sent since the last frame from behind them, while tunnel
    // frames wait or a download may.
    let mut main_streak: u32 = 0;
    loop {
        // A frame that has waited behind enough main frames goes now.
        let turn = if overflowed.load(Ordering::Acquire) {
            Some(Source::Overflowed)
        } else if (tunnel_open || download_open) && main_streak >= MAIN_FRAMES_PER_TUNNEL_FRAME {
            // One look, without waiting: the select below polls again with
            // this task's waker before the loop ever sleeps.
            let ready = futures::FutureExt::now_or_never(next_behind(
                &mut tunnel,
                tunnel_open,
                download.as_mut(),
                download_open,
                download_first,
            ));
            if ready.is_none() {
                main_streak = 0;
            }
            ready
        } else {
            None
        };
        let source = match turn {
            Some(source) => source,
            None => tokio::select! {
                biased;
                _ = notify.notified() => Source::Overflowed,
                message = rx.recv() => Source::Main(message),
                source = next_behind(
                    &mut tunnel,
                    tunnel_open,
                    download.as_mut(),
                    download_open,
                    download_first,
                ) => source,
            },
        };
        let message = match source {
            Source::Overflowed => {
                let hint = resume_hint();
                for frame in chunked_frames(&hint, WIRE_CHUNK_BYTES) {
                    let _ =
                        tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Text(frame.into())))
                            .await;
                }
                break;
            }
            Source::Main(None) => {
                // The connection is ending: what the tunnel queue already holds still
                // goes, then nothing more. A paired session's download still
                // waiting is dropped: nobody is left to read it.
                while let Ok(message) = tunnel.try_recv() {
                    if write_outbound(&mut sink, message, chunked, bulk)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                break;
            }
            Source::Main(Some(message)) => {
                if download_open || !tunnel.is_empty() {
                    main_streak = main_streak.saturating_add(1);
                }
                message
            }
            Source::Tunnel(None) => {
                tunnel_open = false;
                continue;
            }
            Source::Tunnel(Some(message)) => {
                main_streak = 0;
                download_first = true;
                message
            }
            Source::Download(turn) => {
                let next = turn.and_then(|turn| turn.sent.map(|sent| (turn.downloads, sent)));
                let Some((downloads, sent)) = next else {
                    download_open = false;
                    continue;
                };
                match sent {
                    Ok(()) => {}
                    // The reader belonged to the client that was replaced.
                    Err(SecureError::Replaced) => {
                        tracing::debug!("dropped a download piece of a replaced client");
                    }
                    // How every session ends while its client downloads.
                    Err(SecureError::Closed) => break,
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "a download could not be sent; closing the connection"
                        );
                        break;
                    }
                }
                main_streak = 0;
                download_first = false;
                download.set(Some(next_download(downloads)).into());
                continue;
            }
        };
        if write_outbound(&mut sink, message, chunked, bulk)
            .await
            .is_err()
        {
            tracing::warn!("client write failed or timed out; closing the connection");
            break;
        }
    }
    // Withdraws a piece that still waits. With the queues gone too, whoever
    // waits for room in one stops now, also while a client that no longer
    // reads holds up the close.
    download.set(None.into());
    drop((rx, tunnel));
    let _ = tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Close(None))).await;
}

/// The forwarder's cursor can include frames still in the queue. Giving
/// this advisory a journal position could skip those frames on reconnect.
fn resume_hint() -> String {
    let frame = ServerFrame::Event {
        seq: 0,
        event: Event::Error {
            thread_id: None,
            message: "this client fell behind the live event stream".into(),
            hint: Some("Reconnect and replay from the last sequence you received".into()),
            retryable: true,
        },
    };
    serde_json::to_string(&frame).unwrap_or_else(|_| {
        r#"{"kind":"event","seq":0,"event":{"type":"error","thread_id":null,"message":"fell behind","hint":null,"retryable":true}}"#
            .to_owned()
    })
}

/// Sends a search's batches to the client. The last one always says `done`,
/// also when the search ended without one (its worker failed), or the client
/// would wait for results forever.
async fn forward_search(
    search_id: String,
    mut batches: mpsc::Receiver<rein_protocol::FsSearchBatch>,
    tx: mpsc::Sender<Outbound>,
    seq: u64,
    gate: Option<reads::Gate>,
) {
    use crate::fs::search::BATCH;
    use std::time::Duration;
    let mut done = false;
    let mut pending = None;
    while !done {
        let mut batch = if let Some(next) = pending.take() {
            next
        } else {
            let received = tokio::time::timeout(Duration::from_secs(60), batches.recv()).await;
            let stalled = received.is_err();
            received
                .ok()
                .flatten()
                .unwrap_or_else(|| rein_protocol::FsSearchBatch {
                    search_id: search_id.clone(),
                    results: Vec::new(),
                    done: true,
                    truncated: stalled,
                })
        };
        // Never reset the flush deadline when another small file arrives.
        // A stalled walk must not strand verified hits until the idle timeout.
        let until = tokio::time::Instant::now() + Duration::from_secs(1);
        while !batch.done && batch.results.len() < BATCH {
            let Ok(Some(next)) = tokio::time::timeout_at(until, batches.recv()).await else {
                break;
            };
            if batch.results.len() + next.results.len() > BATCH {
                pending = Some(next);
                break;
            }
            batch.results.extend(next.results);
            batch.truncated |= next.truncated;
            batch.done = next.done;
        }
        done = batch.done;
        let frame = ServerFrame::Event {
            seq,
            event: Event::FsSearchBatch {
                search_id: batch.search_id,
                results: batch.results,
                done: batch.done,
                truncated: batch.truncated,
            },
        };
        let Ok(text) = serde_json::to_string(&frame) else {
            continue;
        };
        let Ok(room) = tx.reserve().await else { return };
        if gate.as_ref().is_some_and(|g| g.check().is_err()) {
            return;
        }
        room.send(match &gate {
            Some(gate) => gate.reply(text),
            None => Outbound::Text(text),
        });
    }
}

/// Fit a download frame in one transport record. A full 64 KiB payload
/// would need a second record for just 73 bytes.
const FILE_CHUNK_BYTES: usize = rein_transport::MAX_FRAGMENT_BYTES - BINARY_HEADER_LEN;

/// Files one connection may download at a time. Each keeps a file open for as
/// long as the client takes to read it.
const MAX_DOWNLOADS: usize = 8;

/// Answers `FsDownload` on `tx`, then sends the file's bytes on `queue` once
/// that answer is written.
#[allow(clippy::too_many_arguments)]
async fn send_download(
    id: u64,
    fs: Arc<FsService>,
    workspace: String,
    path: String,
    stream_id: u32,
    tx: mpsc::Sender<Outbound>,
    queue: DownloadQueue,
    turn: reads::Turn,
    gate: reads::Gate,
) {
    let turn = turn.enter(workspace.clone()).await;
    if let Err(error) = gate.ready().await {
        let _ = tx
            .send(ReplySender::message(
                queue.paired(),
                error_frame(id, error),
                false,
            ))
            .await;
        return;
    }
    let opened = fs_block(fs, move |fs| fs.open_download(&workspace, &path)).await;
    drop(turn);
    let download = match opened {
        Ok(download) => download,
        Err(error) => {
            let reply = ReplySender::message(queue.paired(), error_frame(id, error), false);
            let _ = tx.send(reply).await;
            return;
        }
    };
    let reply = ResponseBody::FsDownload {
        name: download.name.clone(),
        size: download.size,
        stream_id,
    };
    // One name and two numbers: no frame limit applies.
    let text = response_frame(id, reply, None);
    let (written, announced) = oneshot::channel();
    let Ok(room) = tx.reserve().await else { return };
    if let Err(error) = gate.ready().await {
        room.send(ReplySender::message(
            queue.paired(),
            error_frame(id, error),
            false,
        ));
        return;
    }
    room.send(queue.announcement(text, written).guarded(gate.permission()));
    if announced.await.is_err() || gate.check().is_err() {
        return;
    }
    send_chunks(
        stream_id,
        download.size,
        download,
        |file, len| file.next_chunk(len),
        &queue,
        Some(&gate),
    )
    .await;
}

/// Attachment blobs one connection reads and sends at a time. The others wait
/// for a turn: a chat full of thumbnails asks for all of them at once.
const MAX_BLOB_SENDS: usize = 8;

/// Attachment blobs one connection may have sending and waiting together.
/// Only bounds what a client that never stops asking makes the daemon hold.
const MAX_WAITING_BLOBS: usize = 512;

/// Sends the bytes of a blob on `queue`, once its reply was `announced` and it
/// has one of the connection's `turns`.
async fn send_blob(
    announced: oneshot::Receiver<()>,
    turns: Arc<Semaphore>,
    source: BlobSource,
    stream_id: u32,
    size: u64,
    queue: DownloadQueue,
) {
    // The reply was never written: the connection is ending.
    if announced.await.is_err() {
        return;
    }
    let Ok(_turn) = turns.acquire_owned().await else {
        return;
    };
    let reader = match tokio::task::spawn_blocking(move || source.open()).await {
        Ok(Ok(reader)) => reader,
        failed => {
            if let Ok(Err(error)) = failed {
                tracing::warn!(%error, "an attachment could not be opened for its download");
            }
            let _ = queue.send(blob_chunk(stream_id, 0, Vec::new())).await;
            return;
        }
    };
    send_chunks(
        stream_id,
        size,
        reader,
        BlobReader::next_chunk,
        &queue,
        None,
    )
    .await;
}

/// One piece of a download; an empty one says that the rest will not come.
fn blob_chunk(stream_id: u32, seq: u64, payload: Vec<u8>) -> Vec<u8> {
    let chunk = BinaryFrame {
        kind: BinaryKind::BlobChunk,
        stream_id,
        seq,
        payload,
    };
    chunk.encode()
}

/// Sends `size` bytes on `queue` as `next` reads them from `source`, one piece
/// in memory at a time: a client that reads slowly holds back only the reads.
async fn send_chunks<S, E>(
    stream_id: u32,
    size: u64,
    mut source: S,
    next: fn(&mut S, usize) -> Result<Vec<u8>, E>,
    queue: &DownloadQueue,
    gate: Option<&reads::Gate>,
) where
    S: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let mut left = size;
    let mut seq = 0;
    while left > 0 {
        let read = tokio::task::spawn_blocking(move || {
            let chunk = next(&mut source, FILE_CHUNK_BYTES);
            (source, chunk)
        })
        .await;
        let chunk = match read {
            Ok((rest, Ok(chunk))) => {
                source = rest;
                chunk
            }
            stopped => {
                if let Ok((_, Err(error))) = stopped {
                    tracing::warn!(%error, "a download stopped early");
                }
                let _ = queue.send(blob_chunk(stream_id, seq, Vec::new())).await;
                return;
            }
        };
        left = left.saturating_sub(chunk.len() as u64);
        if queue
            .send_checked(blob_chunk(stream_id, seq, chunk), gate)
            .await
            .is_err()
        {
            return;
        }
        seq += 1;
    }
}

fn thread_response(
    page: Result<crate::threads::ThreadSnapshot, crate::threads::ManagerError>,
) -> Result<ResponseBody, ProtoError> {
    page.map(|snapshot| ResponseBody::Thread {
        summary: snapshot.summary,
        events: snapshot
            .events
            .into_iter()
            .map(|event| SeqEvent {
                seq: event.seq,
                event: event.event,
            })
            .collect(),
        next_seq: snapshot.next_seq,
        more: snapshot.more,
        earlier: snapshot.earlier,
    })
    .map_err(crate::threads::ManagerError::into_proto)
}

/// The host was checked before dispatch.
async fn git_backed_fs(
    fs: Arc<FsService>,
    body: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match body {
        ClientRequest::FsFindFiles {
            workspace,
            query,
            limit,
            progressive,
            ..
        } => fs
            .find_page(workspace, query, limit, progressive.unwrap_or_default())
            .await
            .map(|(found, scanning)| ResponseBody::FsFiles {
                scanning: progressive.map(|_| scanning),
                paths: found.paths,
                truncated: found.truncated,
            })
            .map_err(FsError::into_proto),
        ClientRequest::FsDiff {
            workspace,
            path,
            against,
            ..
        } => review_block(fs, move |fs| fs.diff(&workspace, &path, &against))
            .await
            .map(|diff| ResponseBody::FsDiff { diff }),
        ClientRequest::FsDiffFiles {
            workspace, against, ..
        } => review_block(fs, move |fs| fs.diff_files(&workspace, &against))
            .await
            .map(|files| ResponseBody::FsDiffFiles { files }),
        ClientRequest::FsDiffCommits {
            workspace, base, ..
        } => review_block(fs, move |fs| fs.diff_commits(&workspace, base.as_deref()))
            .await
            .map(|commits| ResponseBody::FsDiffCommits { commits }),
        ClientRequest::FsBranches {
            workspace,
            query,
            limit,
            cursor,
            ..
        } => fs
            .branch_page(workspace, query, limit, cursor)
            .await
            .map_err(FsError::into_proto)
            .map(|branches| ResponseBody::FsBranches { branches }),
        other => Err(not_implemented(&other)),
    }
}

async fn review_block<T: Send + 'static>(
    fs: Arc<FsService>,
    work: impl FnOnce(&FsService) -> Result<T, FsError> + Send + 'static,
) -> Result<T, ProtoError> {
    let read = crate::git_actions::reads::admitted(false, move || work(&fs)).await;
    tokio::task::spawn_blocking(checked_worker(read))
        .await
        .map_err(|error| {
            ProtoError::plain(
                ProtoErrorCode::Internal,
                format!("Git review task failed: {error}"),
            )
        })?
        .map_err(FsError::into_proto)
}

/// Runs one blocking filesystem operation off the async runtime.
async fn fs_block<T, F>(fs: Arc<FsService>, work: F) -> Result<T, ProtoError>
where
    T: Send + 'static,
    F: FnOnce(&FsService) -> Result<T, FsError> + Send + 'static,
{
    tokio::task::spawn_blocking(checked_worker(move || work(&fs)))
        .await
        .map_err(|error| {
            ProtoError::plain(
                ProtoErrorCode::Internal,
                format!("filesystem task failed: {error}"),
            )
        })?
        .map_err(FsError::into_proto)
}

/// Bytes of thread events sent in one page on a framed session.
///
/// The transport's frame is 512 KiB; the summary, the response envelope and
/// the deliberate headroom stay well inside the rest.
const THREAD_PAGE_BYTES: usize = 256 * 1024;

/// Most events a framed page carries.
///
/// A hard cap for pathological tiny events; the byte budget normally stops the
/// page first, so ordinary threads page exactly where they did before.
const THREAD_PAGE_EVENTS: usize = 4096;

/// Bytes of one serialized frame sent as a chunk on a framed session.
///
/// A chunk's `data` is JSON-escaped into the chunk frame, which can double its
/// size at worst, so 192 KiB stays under half of the transport's 512 KiB limit.
const WIRE_CHUNK_BYTES: usize = 192 * 1024;

/// Pieces in one chunked client frame.
const MAX_CHUNKS: usize = 128;

/// Largest client frame accepted when joined from chunks.
const MAX_CHUNKED_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Client requests that may be mid-chunk on one connection.
const MAX_PENDING_CHUNKS: usize = 4;

/// A piece of a client frame too large for one transport frame.
///
/// This is a wire envelope around the exact bytes of the original
/// [`rein_protocol::ClientFrame`], not a protocol request, so an older daemon
/// and every typed client stay unchanged.
#[derive(Debug, serde::Deserialize)]
struct ChunkFrame {
    id: u64,
    chunk: ChunkPart,
}

#[derive(Debug, serde::Deserialize)]
struct ChunkPart {
    index: u32,
    last: bool,
    data: String,
}

/// A frame being joined from chunks on one connection.
#[derive(Default)]
struct ChunkAssembly {
    /// Next expected piece.
    next: u32,
    /// Pieces joined so far.
    text: String,
}

/// Reads one chunk envelope, or `None` for an ordinary client frame.
fn parse_chunk_frame(text: &str) -> Option<ChunkFrame> {
    // The `chunk` key is what makes this an envelope; a normal ClientFrame
    // always carries a tagged `body` instead.
    if !text.contains("\"chunk\"") {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// Splits one serialized frame into the pieces a framed transport may carry.
///
/// The receiver joins the pieces and parses the original frame, so no text is
/// lost or altered. A frame that already fits is returned unchanged, and every
/// piece is a complete JSON frame of its own.
fn chunked_frames(text: &str, limit: usize) -> Vec<String> {
    let size = text.len();
    if size <= limit {
        return vec![text.to_owned()];
    }
    let chunks = size.div_ceil(limit);
    let mut frames = Vec::with_capacity(chunks);
    let mut start = 0;
    let mut index = 0;
    while start < size {
        let mut end = (start + limit).min(size);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        // A one-character chunk is still bounded by the chunk budget; keeping
        // it separate stops a loop that never advances on a tiny limit.
        if end == start {
            end = text[start..]
                .char_indices()
                .nth(1)
                .map(|(offset, _)| start + offset)
                .unwrap_or(size);
        }
        let frame = serde_json::json!({
            "kind": "chunk",
            "index": index,
            "last": end == size,
            "data": &text[start..end],
        })
        .to_string();
        frames.push(frame);
        start = end;
        index += 1;
    }
    frames
}

fn response_frame(id: u64, body: ResponseBody, frame_limit: Option<usize>) -> String {
    // Only a secure session has a frame limit, and only an fs response can
    // carry a payload large enough to hit it. The read path already omits a
    // payload it knows will not fit; this is the last guard for a body built
    // or grown past that bound. A plain loopback WebSocket enforces nothing:
    // its thread listings and 2 MiB editor reads are delivered whole.
    let body = match (frame_limit, body) {
        (Some(limit), ResponseBody::FsFile { file }) if !file_fits_frame(&file, limit) => {
            ResponseBody::FsFile {
                file: omit_file_payload(file),
            }
        }
        (_, body) => body,
    };
    // The response is serialized exactly once, when it is sent.
    serde_json::to_string(&ServerFrame::Response {
        id,
        result: Ok(body),
    })
    .unwrap_or_default()
}

/// The frame for a `once` copy's answer (ADR-210).
fn outcome_frame(
    id: u64,
    outcome: Result<ResponseBody, ProtoError>,
    limit: Option<usize>,
) -> String {
    match outcome {
        Ok(body) => response_frame(id, body, limit),
        Err(error) => error_frame(id, error),
    }
}

/// Whether a client may send `request` wrapped in `once` (ADR-210): the
/// thread actions that set a state, a Stop and an approval answer. Each runs
/// on the connection's loop and answers there, so its answer can be kept for
/// a later copy.
fn runs_once(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Interrupt { .. }
            | ClientRequest::RespondApproval { .. }
            | ClientRequest::PinThread { .. }
            | ClientRequest::UnpinThread { .. }
            | ClientRequest::SettleThread { .. }
            | ClientRequest::UnsettleThread { .. }
            | ClientRequest::ArchiveThread { .. }
            | ClientRequest::UnarchiveThread { .. }
            | ClientRequest::MarkThreadUnread { .. }
            | ClientRequest::SetThreadTab { .. }
            | ClientRequest::RenameThread { .. }
            | ClientRequest::SetThreadRuntimeMode { .. }
            | ClientRequest::SetThreadModel { .. }
            | ClientRequest::SetThreadReasoningEffort { .. }
            | ClientRequest::SetThreadFast { .. }
            | ClientRequest::SetThreadAutoSettle { .. }
            | ClientRequest::SetThreadContinueAfterRestart { .. }
    )
}

/// The error frame for a request answered early, with the error's class noted
/// in the request's telemetry.
fn refused(timer: &mut crate::telemetry::RequestTimer, id: u64, error: ProtoError) -> String {
    timer.refused(&error);
    error_frame(id, error)
}

fn error_frame(id: u64, error: ProtoError) -> String {
    serde_json::to_string(&ServerFrame::Response {
        id,
        result: Err(error),
    })
    .unwrap_or_default()
}

fn binary_error_frame(seq: u64, error: ProtoError) -> String {
    serde_json::to_string(&ServerFrame::Event {
        seq,
        event: Event::Error {
            thread_id: None,
            message: error.message,
            hint: error.hint,
            retryable: false,
        },
    })
    .unwrap_or_default()
}

/// Names a request that this phase intentionally does not implement.
///
/// These are part of the wire contract but no code path serves them yet, so
/// they report [`ProtoErrorCode::NotImplemented`] rather than `Unsupported`
/// (which is reserved for unknown protocol versions and capabilities).
fn not_implemented(request: &ClientRequest) -> ProtoError {
    ProtoError::not_implemented(request_name(request))
}

fn request_name(request: &ClientRequest) -> &'static str {
    match request {
        ClientRequest::FsList { .. } => "fs_list",
        ClientRequest::FsRead { .. } => "fs_read",
        ClientRequest::FsWrite { .. } => "fs_write",
        ClientRequest::McpList => "mcp_list",
        ClientRequest::McpUpsert { .. } => "mcp_upsert",
        ClientRequest::McpRemove { .. } => "mcp_remove",
        ClientRequest::SkillsList { .. } => "skills_list",
        ClientRequest::SkillsSetEnabled { .. } => "skills_set_enabled",
        ClientRequest::UsageQuery { .. } => "usage_query",
        ClientRequest::ForgeListAccounts => "forge_list_accounts",
        ClientRequest::ForgeAddAccount { .. } => "forge_add_account",
        ClientRequest::ForgeRemoveAccount { .. } => "forge_remove_account",
        ClientRequest::ForgeDetectRepo { .. } => "forge_detect_repo",
        ClientRequest::ForgeListPrs { .. } => "forge_list_prs",
        ClientRequest::ForgeRepoInfo { .. } => "forge_repo_info",
        ClientRequest::ForgeGetPr { .. } => "forge_get_pr",
        ClientRequest::ForgeGetPrDiff { .. } => "forge_get_pr_diff",
        ClientRequest::ForgeListPrComments { .. } => "forge_list_pr_comments",
        ClientRequest::ForgeListChecks { .. } => "forge_list_checks",
        ClientRequest::ForgeListPrCommits { .. } => "forge_list_pr_commits",
        ClientRequest::ForgeRerunChecks { .. } => "forge_rerun_checks",
        ClientRequest::ForgeGetPrLifecycle { .. } => "forge_get_pr_lifecycle",
        ClientRequest::ForgeApplyPrLifecycle { .. } => "forge_apply_pr_lifecycle",
        ClientRequest::ForgeGetPrReviewTools { .. } => "forge_get_pr_review_tools",
        ClientRequest::ForgeListPrChoices { .. } => "forge_list_pr_choices",
        ClientRequest::ForgeWritePr { .. } => "forge_write_pr",
        ClientRequest::ForgeListPrArtifacts { .. } => "forge_list_pr_artifacts",
        ClientRequest::ForgeOpenPrArtifact { .. } => "forge_open_pr_artifact",
        ClientRequest::ForgeReadPrArtifact { .. } => "forge_read_pr_artifact",
        ClientRequest::ForgeGetPrStack { .. } => "forge_get_pr_stack",
        ClientRequest::ForgeRestackPrs { .. } => "forge_restack_prs",
        ClientRequest::ForgeMergePrStack { .. } => "forge_merge_pr_stack",
        ClientRequest::ForgePrActions { .. } => "forge_pr_actions",
        ClientRequest::ForgeActOnPr { .. } => "forge_act_on_pr",
        ClientRequest::StartOnPullRequest { .. } => "start_on_pull_request",
        ClientRequest::ListFailoverOptions { .. } => "list_failover_options",
        ClientRequest::FailOver { .. } => "fail_over",
        ClientRequest::ForgeReply { .. } => "forge_reply",
        ClientRequest::ForgeComment { .. } => "forge_comment",
        ClientRequest::ForgeOpenPr { .. } => "forge_open_pr",
        ClientRequest::GitStatus { .. } => "git_status",
        ClientRequest::GitCommit { .. } => "git_commit",
        ClientRequest::GitPush { .. } => "git_push",
        ClientRequest::GitFetch { .. } => "git_fetch",
        ClientRequest::GitPull { .. } => "git_pull",
        ClientRequest::GitCreateBranch { .. } => "git_create_branch",
        ClientRequest::RestoreWorktree { .. } => "restore_worktree",
        ClientRequest::SetUpWorktree { .. } => "set_up_worktree",
        ClientRequest::GenerateGitCommitMessage { .. } => "generate_git_commit_message",
        ClientRequest::GeneratePullRequestText { .. } => "generate_pull_request_text",
        ClientRequest::ForgeHandPrToAgent { .. } => "forge_hand_pr_to_agent",
        ClientRequest::GetNetworkAccess => "get_network_access",
        ClientRequest::SetNetworkAccess { .. } => "set_network_access",
        ClientRequest::CreateDirectPairing { .. } => "create_direct_pairing",
        ClientRequest::CancelDirectPairing => "cancel_direct_pairing",
        _ => "request",
    }
}

/// Serves the router on one listener until `shutdown` resolves.
pub async fn serve_listener(
    listener: TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    // `ConnectInfo` is what lets `/ws` reject non-loopback peers and force
    // them onto the Noise transport.
    let app = app.layer(axum::middleware::map_request(with_peer_address));
    serve(
        listener,
        app.into_make_service_with_connect_info::<ConnectionEnds>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Wraps a listener address for diagnostics.
pub fn bound_addr(listener: &TcpListener) -> Option<SocketAddr> {
    listener.local_addr().ok()
}

/// Spawns one axum server per listener and waits for a shutdown signal.
///
/// Each listener carries its own router, because which routes a socket serves
/// depends on the kind of listener it is (see [`ListenerKind`]).
pub(crate) async fn serve_all(
    listeners: Vec<(TcpListener, Router)>,
    shutdown: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    let (tx, rx) = watch::channel(false);
    let mut handles: Vec<JoinHandle<std::io::Result<()>>> = Vec::new();
    for (listener, app) in listeners {
        let mut rx = rx.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(listener, app, async move {
                let _ = rx.changed().await;
            })
            .await
        }));
    }

    shutdown.await;
    let _ = tx.send(true);
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "listener stopped with an error"),
            Err(error) => tracing::warn!(%error, "listener task failed"),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use tests::disconnected_forge_write;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loopback_bind_serves_oauth_and_mcp() {
        let loopback: std::net::SocketAddr = "127.0.0.1:47800".parse().expect("addr");
        let wildcard: std::net::SocketAddr = "0.0.0.0:47800".parse().expect("addr");
        let lan: std::net::SocketAddr = "192.168.1.20:47800".parse().expect("addr");
        assert!(matches!(
            ListenerKind::for_bind(loopback),
            ListenerKind::Loopback
        ));
        assert!(matches!(
            ListenerKind::for_bind(wildcard),
            ListenerKind::ExtraBind
        ));
        assert!(matches!(
            ListenerKind::for_bind(lan),
            ListenerKind::ExtraBind
        ));
    }

    #[test]
    fn webhook_routes_are_exposed_only_on_operator_chosen_listeners() {
        assert!(ListenerKind::Loopback.serves_webhooks());
        assert!(ListenerKind::ExtraBind.serves_webhooks());
        assert!(!ListenerKind::Tailnet.serves_webhooks());
        assert!(!ListenerKind::NetworkAccess.serves_webhooks());
    }

    #[test]
    fn direct_guest_routes_need_an_address_this_machine_can_reach_as_loopback() {
        assert!(serves_direct_guest("127.0.0.1:47800".parse().unwrap()));
        assert!(serves_direct_guest("[::1]:47800".parse().unwrap()));
        // The wildcard bind answers a loopback connection on the same socket;
        // the handlers' peer check keeps a LAN peer out.
        assert!(serves_direct_guest("0.0.0.0:47800".parse().unwrap()));
        assert!(serves_direct_guest("[::]:47800".parse().unwrap()));
        // Every address in 127.0.0.0/8 is loopback, not just 127.0.0.1.
        assert!(serves_direct_guest("127.0.0.2:47800".parse().unwrap()));
        // An IPv4-mapped bind names the IPv4 loopback it really is.
        assert!(serves_direct_guest(
            "[::ffff:127.0.0.1]:47800".parse().unwrap()
        ));
        assert!(serves_direct_guest(
            "[::ffff:127.0.0.2]:47800".parse().unwrap()
        ));
        // A concrete network address is not a place a bearer token may live.
        assert!(!serves_direct_guest("192.168.1.9:47800".parse().unwrap()));
        assert!(!serves_direct_guest("100.64.1.5:47800".parse().unwrap()));
    }

    #[test]
    fn a_direct_link_names_the_loopback_form_of_its_listener() {
        assert_eq!(
            direct_guest_base("127.0.0.1:47800".parse().unwrap()).as_deref(),
            Some("http://127.0.0.1:47800/guest")
        );
        // A concrete loopback bind names the address it really bound.
        assert_eq!(
            direct_guest_base("127.0.0.2:47800".parse().unwrap()).as_deref(),
            Some("http://127.0.0.2:47800/guest")
        );
        // An IPv4-mapped bind names the IPv4 loopback address, which is where
        // the socket answers; `[::1]` would have no listener.
        assert_eq!(
            direct_guest_base("[::ffff:127.0.0.1]:47800".parse().unwrap()).as_deref(),
            Some("http://127.0.0.1:47800/guest")
        );
        assert_eq!(
            direct_guest_base("[::ffff:127.0.0.2]:47800".parse().unwrap()).as_deref(),
            Some("http://127.0.0.2:47800/guest")
        );
        // The wildcard bind answers this machine on loopback, so the link uses
        // the address that actually reaches it.
        assert_eq!(
            direct_guest_base("0.0.0.0:47800".parse().unwrap()).as_deref(),
            Some("http://127.0.0.1:47800/guest")
        );
        assert_eq!(
            direct_guest_base("[::1]:47800".parse().unwrap()).as_deref(),
            Some("http://[::1]:47800/guest")
        );
        assert_eq!(
            direct_guest_base("[::]:47800".parse().unwrap()).as_deref(),
            Some("http://[::1]:47800/guest")
        );
        // A concrete network listener serves no direct guest route, so it must
        // not hand out a URL that cannot answer.
        assert_eq!(
            direct_guest_base("192.168.1.9:47800".parse().unwrap()),
            None
        );
    }

    #[test]
    fn an_ipv4_mapped_peer_is_this_machine() {
        assert!(peer_is_loopback("127.0.0.1:52000".parse().unwrap()));
        assert!(peer_is_loopback("[::1]:52000".parse().unwrap()));
        assert!(peer_is_loopback(
            "[::ffff:127.0.0.1]:52000".parse().unwrap()
        ));
        assert!(!peer_is_loopback("192.168.1.9:52000".parse().unwrap()));
        assert!(!peer_is_loopback(
            "[::ffff:192.168.1.9]:52000".parse().unwrap()
        ));
    }

    #[test]
    fn resume_hint_never_advances_the_clients_cursor() {
        let hint = resume_hint();
        assert!(hint.contains("last sequence you received"));
        let frame: ServerFrame = serde_json::from_str(&hint).unwrap();
        assert!(matches!(frame, ServerFrame::Event { seq: 0, .. }));
    }

    #[test]
    fn later_phase_requests_are_named() {
        let request = ClientRequest::McpList;
        assert_eq!(request_name(&request), "mcp_list");
        let error = not_implemented(&request);
        assert_eq!(error.code, ProtoErrorCode::NotImplemented);
        assert!(error.message.contains("not implemented"));
        assert!(error.hint.unwrap().contains("mcp_list"));
    }

    fn thread_summary_with_title(title: String) -> rein_protocol::ThreadSummary {
        use rein_protocol::{AgentState, HarnessKind, HostId, ThreadId, ThreadSummary, ThreadTab};

        ThreadSummary {
            computer_move: None,
            lifecycle: Default::default(),
            thread_id: ThreadId::new("th_large"),
            parent_thread_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            imported_from: None,
            agent_id: None,
            title,
            workspace_path: "/tmp/work".into(),
            project_path: None,
            forked_from: None,
            branch: None,
            model: "test-model".into(),
            reported_model: None,
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            reasoning_efforts: Vec::new(),
            reasoning_efforts_reported: false,
            models: Vec::new(),
            fast: false,
            fast_models: None,
            fast_available: None,
            tab: ThreadTab::Working,
            placed_by_user: false,
            pinned: false,
            snoozed_until: None,
            last_activity: chrono::Utc::now(),
            agent_state: AgentState::Done,
            usage: rein_protocol::Usage::default(),
            ttft_ms: None,
            context_window: None,
            context_tokens: None,
            context_fill_percent: None,
            needs_attention: false,
            pending_guest_requests: 0,
            unread: false,
            resume_at: None,
            limit: None,
            rewind: Default::default(),
            file_rewind: false,
            queued_count: 0,
            queue_revision: 0,
            active_turn_id: None,
            turn_runtime_mode: None,
            provider_retry: None,
            steer: true,
            turn_controls: None,
            chat: false,
            start_id: None,
            waits: Vec::new(),
            title_generating: false,
            suggested_prompt: None,
            goal: None,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            pull_request: None,
            restart_interrupted: None,
            continue_after_restart: true,
            group: None,
        }
    }

    #[test]
    fn an_oversized_frame_is_split_into_reassemblable_chunks() {
        // Quotes escape to two bytes each, and the emoji straddles the byte
        // budget, so the split must respect character boundaries.
        let text = format!("{}{}", "\"".repeat(300 * 1024), "🙂".repeat(1000));
        let frames = chunked_frames(&text, WIRE_CHUNK_BYTES);
        assert!(frames.len() > 1);
        let mut joined = String::new();
        for (index, frame) in frames.iter().enumerate() {
            assert!(
                frame.len() <= WIRE_CHUNK_BYTES * 2 + 256,
                "chunk {} is {} bytes",
                index,
                frame.len()
            );
            let value: serde_json::Value = serde_json::from_str(frame).expect("chunk JSON");
            assert_eq!(value["kind"], "chunk");
            assert_eq!(value["index"], index);
            assert_eq!(value["last"], index + 1 == frames.len());
            joined.push_str(value["data"].as_str().expect("chunk data"));
        }
        assert_eq!(joined, text, "joining the chunks restores the frame");

        // A frame that already fits is not wrapped.
        assert_eq!(chunked_frames("small", WIRE_CHUNK_BYTES), vec!["small"]);
    }

    #[test]
    fn a_large_thread_listing_is_delivered_whole_on_the_plain_path() {
        use rein_protocol::ResponseBody;

        // The plain WebSocket is loopback-only and has no frame bound, so a
        // listing over the secure frame size must not be refused or truncated.
        let summary = thread_summary_with_title("t".repeat(600 * 1024));
        let frame = response_frame(
            7,
            ResponseBody::Threads {
                threads: vec![summary],
                head_seq: None,
                damaged_thread_count: None,
            },
            None,
        );
        assert!(
            frame.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES,
            "the listing is meant to exceed one secure frame"
        );
        let decoded: ServerFrame = serde_json::from_str(&frame).expect("valid frame");
        match decoded {
            ServerFrame::Response {
                id: 7,
                result: Ok(ResponseBody::Threads { threads, .. }),
            } => assert_eq!(threads[0].title.len(), 600 * 1024),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn an_oversized_file_response_is_omitted_on_a_secure_session() {
        use rein_protocol::{FsFileContent, FsOmitted, ResponseBody};

        // A response built outside the read path (or one that escaped the
        // service's own bound) must still never reach the secure transport
        // oversized: `FrameTooLarge` closes the whole paired session.
        let file = FsFileContent {
            path: "report.html".into(),
            content: Some("\"".repeat(400 * 1024)),
            etag: Some("etag".into()),
            encoding: "utf-8".into(),
            size_bytes: 400 * 1024,
            binary: false,
            truncated: false,
            bytes_base64: None,
            bytes_omitted: None,
            content_omitted: None,
            modified_at: None,
            hint: None,
        };
        let frame = response_frame(7, ResponseBody::FsFile { file }, Some(MAX_RESPONSE_BYTES));
        assert!(
            frame.len() <= MAX_RESPONSE_BYTES,
            "{} bytes is over the {} byte response bound",
            frame.len(),
            MAX_RESPONSE_BYTES
        );
        let decoded: ServerFrame = serde_json::from_str(&frame).expect("valid frame");
        match decoded {
            ServerFrame::Response {
                id: 7,
                result: Ok(ResponseBody::FsFile { file }),
            } => {
                assert_eq!(file.content_omitted, Some(FsOmitted::TooLarge));
                assert!(file.content.is_none());
                assert!(file.truncated);
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn a_large_file_response_is_not_omitted_on_the_plain_path() {
        use rein_protocol::{FsFileContent, ResponseBody};

        // A 1 MiB editor read is inside the documented 2 MiB limit. With no
        // transport frame bound there is nothing to omit it for.
        let content = "a".repeat(1024 * 1024);
        let file = FsFileContent {
            path: "notes.txt".into(),
            content: Some(content.clone()),
            etag: Some("etag".into()),
            encoding: "utf-8".into(),
            size_bytes: content.len() as u64,
            binary: false,
            truncated: false,
            bytes_base64: None,
            bytes_omitted: None,
            content_omitted: None,
            modified_at: None,
            hint: None,
        };
        let frame = response_frame(7, ResponseBody::FsFile { file }, None);
        assert!(frame.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES);
        let decoded: ServerFrame = serde_json::from_str(&frame).expect("valid frame");
        match decoded {
            ServerFrame::Response {
                id: 7,
                result: Ok(ResponseBody::FsFile { file }),
            } => {
                assert!(file.content_omitted.is_none());
                assert_eq!(file.content.as_deref(), Some(content.as_str()));
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    /// A Noise session's send side behind the writer: every message the
    /// writer sends is admitted (or refused) exactly as the paired transport
    /// would, and its size is kept.
    struct PairedSink {
        session: Arc<std::sync::Mutex<rein_transport::SessionLayer>>,
        admitted: Arc<std::sync::Mutex<Vec<Result<String, String>>>>,
    }

    impl Sink<Message> for PairedSink {
        type Error = std::io::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            if let Message::Text(text) = item {
                let admitted = self
                    .session
                    .lock()
                    .expect("session")
                    .enqueue(rein_transport::AppFrame::text(text.as_str()), 0)
                    .map(|()| text.as_str().to_owned())
                    .map_err(|error| error.to_string());
                self.admitted.lock().expect("admitted").push(admitted);
            }
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl futures::Stream for PairedSink {
        type Item = Result<Message, std::io::Error>;

        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Ready(None)
        }
    }

    /// A sink that records what the writer sends, in order.
    #[derive(Clone, Default)]
    struct RecordingSink {
        sent: Arc<std::sync::Mutex<Vec<Message>>>,
    }

    impl Sink<Message> for RecordingSink {
        type Error = std::io::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.sent.lock().expect("sent").push(item);
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl futures::Stream for RecordingSink {
        type Item = Result<Message, std::io::Error>;

        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Ready(None)
        }
    }

    #[tokio::test]
    async fn the_writer_sends_main_frames_first_and_lets_one_tunnel_frame_by_per_four() {
        let recording = RecordingSink::default();
        let (sink, _stream) = futures::StreamExt::split(recording.clone());
        let (tx, rx) = mpsc::channel(64);
        let (tunnel_tx, tunnel_rx) = mpsc::channel(TUNNEL_QUEUE_CAPACITY);
        for index in 0..10 {
            tx.send(Outbound::Text(format!("m{index}")))
                .await
                .expect("main");
        }
        for index in 0..4u8 {
            tunnel_tx
                .send(Outbound::Binary(vec![index]))
                .await
                .expect("tunnel queue");
        }
        drop((tx, tunnel_tx));
        writer_loop(
            sink,
            rx,
            tunnel_rx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            false,
            None,
        )
        .await;
        let order: Vec<String> = recording
            .sent
            .lock()
            .expect("sent")
            .iter()
            .filter_map(|message| match message {
                Message::Text(text) => Some(text.as_str().to_owned()),
                Message::Binary(bytes) => Some(format!("t{}", bytes[0])),
                _ => None,
            })
            .collect();
        assert_eq!(
            order,
            [
                "m0", "m1", "m2", "m3", "t0", "m4", "m5", "m6", "m7", "t1", "m8", "m9", "t2", "t3"
            ]
        );
    }

    #[tokio::test]
    async fn bytes_that_wait_for_their_reply_never_overtake_it() {
        let recording = RecordingSink::default();
        let (sink, _stream) = futures::StreamExt::split(recording.clone());
        let (tx, rx) = mpsc::channel(64);
        let (tunnel_tx, tunnel_rx) = mpsc::channel(TUNNEL_QUEUE_CAPACITY);
        // Enough main frames that a waiting tunnel frame would get its turn.
        for index in 0..10 {
            tx.send(Outbound::Text(format!("m{index}")))
                .await
                .expect("main");
        }
        let (written, announced) = oneshot::channel();
        tx.send(Outbound::Reply {
            permission: None,
            text: "reply".into(),
            paired: None,
            bulk: false,
            written: Some(written),
        })
        .await
        .expect("main");
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            tunnel_rx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            false,
            None,
        ));
        announced.await.expect("the reply was written");
        tunnel_tx
            .send(Outbound::Binary(vec![1]))
            .await
            .expect("tunnel queue");
        drop((tx, tunnel_tx));
        writer.await.expect("the writer ends");
        let sent = recording.sent.lock().expect("sent");
        let reply = sent
            .iter()
            .position(|message| matches!(message, Message::Text(text) if text.as_str() == "reply"));
        let bytes = sent
            .iter()
            .position(|message| matches!(message, Message::Binary(_)));
        assert_eq!((reply, bytes), (Some(10), Some(11)));
    }

    /// A socket whose client stopped reading: no write on it ever finishes.
    struct StuckSink;

    impl Sink<Message> for StuckSink {
        type Error = std::io::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Pending
        }

        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Pending
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Pending
        }
    }

    impl futures::Stream for StuckSink {
        type Item = Result<Message, std::io::Error>;

        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Pending
        }
    }

    /// Whoever waits for room in a queue is let go as soon as the writer gives
    /// up, and the close itself is not waited for without end.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_stopped_reading_holds_neither_the_queues_nor_the_writer() {
        let (sink, _stream) = futures::StreamExt::split(StuckSink);
        let (tx, rx) = mpsc::channel(1);
        let (tunnel_tx, tunnel_rx) = mpsc::channel(1);
        tx.send(Outbound::Text("stuck".into())).await.expect("main");
        let started = tokio::time::Instant::now();
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            tunnel_rx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            false,
            None,
        ));
        tx.closed().await;
        tunnel_tx.closed().await;
        assert!(started.elapsed() < WRITE_TIMEOUT * 2);
        tokio::time::timeout(WRITE_TIMEOUT * 2, writer)
            .await
            .expect("the close is bounded")
            .expect("the writer ends");
    }

    /// One end of an in-memory packet link for a paired session.
    struct MemLink {
        tx: mpsc::UnboundedSender<Vec<u8>>,
        rx: mpsc::UnboundedReceiver<Vec<u8>>,
    }

    #[async_trait::async_trait]
    impl rein_transport::server::Link for MemLink {
        async fn send_packet(
            &mut self,
            packet: Vec<u8>,
        ) -> Result<(), rein_transport::server::LinkError> {
            self.tx
                .send(packet)
                .map_err(|_| rein_transport::server::LinkError::Closed)
        }

        async fn recv_packet(
            &mut self,
        ) -> Result<Option<Vec<u8>>, rein_transport::server::LinkError> {
            Ok(self.rx.recv().await)
        }
    }

    /// A paired session between the daemon and a current client engine, over
    /// an in-memory link.
    struct PairedSession {
        _service: Arc<SecureService>,
        config: rein_transport::engine::EngineConfig,
        engine: rein_transport::engine::TransportEngine,
        path: rein_transport::engine::PathId,
        link: MemLink,
        sender: SessionSender,
        frames: mpsc::Receiver<AppFrame>,
    }

    /// Connects a new client engine to `service`.
    async fn dial(
        service: &Arc<SecureService>,
        config: rein_transport::engine::EngineConfig,
    ) -> (
        rein_transport::engine::TransportEngine,
        rein_transport::engine::PathId,
        MemLink,
        AcceptOutcome,
    ) {
        use rein_transport::engine::{Effect, PathSpec, TransportEngine};

        let (a_tx, b_rx) = mpsc::unbounded_channel();
        let (b_tx, a_rx) = mpsc::unbounded_channel();
        let mut link = MemLink { tx: a_tx, rx: a_rx };
        let server_link = MemLink { tx: b_tx, rx: b_rx };
        let accept = tokio::spawn({
            let service = Arc::clone(service);
            async move { service.accept(Box::new(server_link)).await }
        });
        let mut engine = TransportEngine::new(config).expect("engine");
        let path = engine.add_path(PathSpec {
            kind: rein_protocol::TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let sends = |effects: Vec<Effect>| -> Vec<Vec<u8>> {
            effects
                .into_iter()
                .filter_map(|effect| match effect {
                    Effect::Send { packet, .. } => Some(packet),
                    _ => None,
                })
                .collect()
        };
        for packet in sends(engine.on_path_open(path, 10).expect("open")) {
            link.tx.send(packet).expect("send");
        }
        let msg2 = link.rx.recv().await.expect("message 2");
        for packet in sends(engine.on_packet(path, &msg2, 20).expect("message 2")) {
            link.tx.send(packet).expect("send");
        }
        let outcome = accept.await.expect("join").expect("accepted");
        (engine, path, link, outcome)
    }

    async fn paired_session() -> PairedSession {
        use rein_transport::keys::DeviceIdentity;
        use rein_transport::server::SecureOptions;

        let device = DeviceIdentity::generate().expect("device");
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().expect("daemon"),
        )));
        service.allow(device.public().noise_public);
        let config = rein_transport::engine::EngineConfig::new(
            [41u8; rein_transport::wire::SESSION_ID_LEN],
            device,
            service.public_identity().noise_public,
        );
        let (engine, path, link, outcome) = dial(&service, config.clone()).await;
        let AcceptOutcome::New(handle) = outcome else {
            panic!("a new session");
        };
        let (sender, frames) = handle.into_parts();
        assert!(sender.peer_inflates(), "a current engine inflates");
        PairedSession {
            _service: service,
            config,
            engine,
            path,
            link,
            sender,
            frames,
        }
    }

    /// The client end of a paired session whose writer has downloads to send.
    struct DownloadingClient {
        engine: rein_transport::engine::TransportEngine,
        path: rein_transport::engine::PathId,
        link: MemLink,
        started: Instant,
        /// Delay encrypted replies in order so that the peer sees no nonce gaps.
        held: Vec<Vec<u8>>,
        /// The first byte of each download piece, in the order they came.
        pieces: Vec<u8>,
        /// Every other frame.
        others: Vec<AppFrame>,
    }

    impl DownloadingClient {
        /// Reads until `done`. Without `answer` nothing goes back to the
        /// daemon, so it hears of no frame that arrived.
        async fn read_until(&mut self, answer: bool, done: impl Fn(&Self) -> bool) {
            use rein_transport::engine::Effect;

            within("the client's frames", async {
                if answer {
                    for packet in self.held.drain(..) {
                        self.link.tx.send(packet).expect("release reply");
                    }
                }
                while !done(self) {
                    let packet =
                        tokio::time::timeout(Duration::from_millis(5), self.link.rx.recv()).await;
                    let now = 40 + self.started.elapsed().as_millis() as u64;
                    let effects = match packet {
                        Ok(Some(packet)) => self
                            .engine
                            .on_packet(self.path, &packet, now)
                            .expect("packet"),
                        Ok(None) => panic!("the daemon closed the link"),
                        Err(_) => self.engine.tick(now),
                    };
                    for effect in effects {
                        match effect {
                            Effect::Send { packet, .. } if answer => {
                                self.link.tx.send(packet).expect("send");
                            }
                            Effect::Send { packet, .. } => self.held.push(packet),
                            Effect::Frame(frame) if frame.payload.len() == FILE_CHUNK_BYTES => {
                                self.pieces.push(frame.payload[0]);
                            }
                            Effect::Frame(frame) => self.others.push(frame),
                            _ => {}
                        }
                    }
                }
            })
            .await;
        }
    }

    /// Pieces the download in the tests below has: several times what may
    /// wait for the client's acknowledgements.
    const TEST_PIECES: u8 = 64;

    /// A running writer with a long download queued, and its client.
    struct DownloadRun {
        client: DownloadingClient,
        main: mpsc::Sender<Outbound>,
        tunnel: mpsc::Sender<Outbound>,
        /// Queues the pieces; true once all of them were taken.
        feeder: JoinHandle<bool>,
        writer: JoinHandle<()>,
        _service: Arc<SecureService>,
    }

    async fn download_run() -> DownloadRun {
        let session = paired_session().await;
        let (sink, _stream) = futures::StreamExt::split(SecureSocket {
            sender: session.sender.clone(),
            frames: session.frames,
        });
        let (main, rx) = mpsc::channel(4);
        let (tunnel, tunnel_rx) = mpsc::channel(4);
        let (queue, downloads) = mpsc::channel(DOWNLOAD_QUEUE_CAPACITY);
        let queue = DownloadQueue::Paired {
            sender: session.sender.clone(),
            queue,
        };
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            tunnel_rx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            true,
            Some(PairedLane {
                sender: session.sender,
                downloads,
            }),
        ));
        let feeder = tokio::spawn(async move {
            for piece in 0..TEST_PIECES {
                let bytes = vec![piece; FILE_CHUNK_BYTES];
                if queue.send(bytes).await.is_err() {
                    return false;
                }
            }
            true
        });
        DownloadRun {
            client: DownloadingClient {
                engine: session.engine,
                path: session.path,
                link: session.link,
                started: Instant::now(),
                held: Vec::new(),
                pieces: Vec::new(),
                others: Vec::new(),
            },
            main,
            tunnel,
            feeder,
            writer,
            _service: session._service,
        }
    }

    /// A download waits for the client's acknowledgements, and what else the
    /// connection has to say does not wait with it.
    #[tokio::test]
    async fn a_waiting_download_holds_back_neither_live_output_nor_a_preview() {
        let mut run = download_run().await;
        run.client
            .read_until(false, |client| client.pieces.len() >= 4)
            .await;
        for index in 0..10 {
            run.main
                .send(Outbound::Text(format!("live {index}")))
                .await
                .expect("the writer takes it");
        }
        run.tunnel
            .send(Outbound::Binary(b"page".to_vec()))
            .await
            .expect("the writer takes it");
        run.client
            .read_until(false, |client| client.others.len() == 11)
            .await;
        let live: Vec<_> = run
            .client
            .others
            .iter()
            .filter_map(|frame| frame.as_text())
            .collect();
        let sent: Vec<_> = (0..10).map(|index| format!("live {index}")).collect();
        assert_eq!(live, sent);
        assert!(run.client.others.contains(&AppFrame::binary(*b"page")));
        assert!(
            run.client.pieces.len() * FILE_CHUNK_BYTES
                <= rein_transport::session::DOWNLOAD_WINDOW_BYTES,
            "no more than the window went out unacknowledged"
        );
        assert!(!run.feeder.is_finished(), "the file is not read ahead");

        // Once the client answers, the rest comes, whole and in order.
        run.client
            .read_until(true, |client| {
                client.pieces.len() == usize::from(TEST_PIECES)
            })
            .await;
        assert_eq!(run.client.pieces, (0..TEST_PIECES).collect::<Vec<_>>());
        assert!(within("the feeder", run.feeder).await.expect("feeder"));
        drop((run.main, run.tunnel));
        within("the writer", run.writer).await.expect("writer");
    }

    /// A close does not wait for a client that takes nothing more.
    #[tokio::test]
    async fn a_waiting_download_ends_with_its_connection() {
        let mut run = download_run().await;
        run.client
            .read_until(false, |client| client.pieces.len() >= 4)
            .await;
        drop((run.main, run.tunnel));
        within("the writer", run.writer).await.expect("writer");
        let finished = within("the feeder", run.feeder).await.expect("feeder");
        assert!(!finished, "the pieces nobody reads were given up");
    }

    /// Another client engine takes the session over, as a reloaded app does.
    async fn take_over(
        session: &PairedSession,
    ) -> (
        rein_transport::engine::TransportEngine,
        rein_transport::engine::PathId,
        MemLink,
    ) {
        let mut config = session.config.clone();
        config.resume = session.engine.ticket();
        let (engine, path, link, outcome) = dial(&session._service, config).await;
        assert!(matches!(outcome, AcceptOutcome::Resumed { .. }));
        // The daemon answers first, and hands the session over once the new
        // engine's proof arrives, in a task of its own.
        within("the takeover", async {
            while session.sender.check_engine().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(matches!(
            session.sender.check_engine(),
            Err(SecureError::Replaced)
        ));
        (engine, path, link)
    }

    /// Request ids start again in a reloaded client, so a reply its
    /// predecessor asked for could answer one of its own requests.
    #[tokio::test]
    async fn queued_and_deferred_replies_never_reach_a_replacement_client() {
        use rein_transport::engine::Effect;

        let session = paired_session().await;
        let (tx, rx) = mpsc::channel(4);
        let deferred = ReplySender {
            tx: tx.clone(),
            paired: Some(session.sender.clone()),
        };
        let (mut engine, path, mut link) = take_over(&session).await;
        let mut current = session.sender.clone();
        assert!(current.refresh_engine(0), "another client took over");

        let (sink, _stream) = futures::StreamExt::split(SecureSocket {
            sender: session.sender.clone(),
            frames: session.frames,
        });
        let (queue, downloads) = mpsc::channel(DOWNLOAD_QUEUE_CAPACITY);
        let queue_of = |sender: SessionSender| DownloadQueue::Paired {
            sender,
            queue: queue.clone(),
        };
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            mpsc::channel(1).1,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            true,
            Some(PairedLane {
                sender: session.sender.clone(),
                downloads,
            }),
        ));
        // This background request finished after the next engine connected.
        deferred.send("late error".into()).await.expect("queue");
        let watch = deferred.reply("old watch".into());
        assert!(!within("old watch", watch.announce_stream(&tx)).await);
        drop(deferred);
        let (written, stale) = oneshot::channel();
        tx.send(queue_of(session.sender).announcement("old".into(), written))
            .await
            .expect("queue");
        let (written, announced) = oneshot::channel();
        tx.send(queue_of(current).announcement("new".into(), written))
            .await
            .expect("queue");
        assert!(within("the old reply", stale).await.is_err());
        assert!(within("the new reply", announced).await.is_ok());

        let first = within("the client's first frame", async {
            loop {
                let packet = link.rx.recv().await.expect("link open");
                for effect in engine.on_packet(path, &packet, 40).expect("packet") {
                    if let Effect::Frame(frame) = effect {
                        return frame;
                    }
                }
            }
        })
        .await;
        assert_eq!(first, AppFrame::text("new"));
        drop(tx);
        within("the writer", writer).await.expect("writer");
    }

    /// A request the old client left in the lane does not renew the downloads
    /// for the new one; the new one's first frame does, and ends the old ones
    /// with the old client's workspace watches and searches.
    #[tokio::test]
    async fn only_a_frame_of_the_new_client_renews_the_downloads() {
        use rein_transport::engine::Effect;

        async fn run_ping(connection: Connection, index: u64) -> Connection {
            let ping = serde_json::to_string(&ClientFrame {
                id: 1,
                body: ClientRequest::Ping,
            })
            .expect("frame");
            let (tx, rx) = mpsc::channel(1);
            tx.send((index, Message::Text(ping.into())))
                .await
                .expect("lane");
            drop(tx);
            within("the lane", ordered_lane(connection, rx, Arc::default())).await
        }

        let mut session = paired_session().await;
        let sent = session
            .engine
            .send(AppFrame::text("old"), 30)
            .expect("send");
        for effect in sent {
            if let Effect::Send { packet, .. } = effect {
                session.link.tx.send(packet).expect("link open");
            }
        }
        let old = within("the old client's frame", session.frames.recv()).await;
        assert_eq!(old, Some(AppFrame::text("old")));
        let _next = take_over(&session).await;

        let (_data, state, _thread_id) = replay_fixture().await;
        let (mut connection, _main) = replay_connection(&state, 4);
        connection.page_queue = DownloadQueue::Paired {
            sender: session.sender.clone(),
            queue: mpsc::channel(1).0,
        };
        connection.downloads.spawn(std::future::pending());
        connection.blob_sends.spawn(std::future::pending());
        let (watching, watch_ended) = oneshot::channel::<()>();
        connection.watches.insert("workspace".into(), watching);
        let (searching, search_ended) = oneshot::channel::<()>();
        let search = tokio::spawn(async move {
            let _searching = searching;
            std::future::pending::<()>().await;
        });
        connection.searches.insert("search".into(), search);

        let connection = run_ping(connection, 0).await;
        assert_eq!(connection.downloads.len(), 1);
        assert!(!connection.watches["workspace"].is_closed());
        assert!(!connection.searches["search"].is_finished());
        let old = connection.page_queue.paired().expect("a paired queue");
        assert!(matches!(old.check_engine(), Err(SecureError::Replaced)));

        let connection = run_ping(connection, 1).await;
        assert!(connection.downloads.is_empty() && connection.blob_sends.is_empty());
        assert!(connection.watches.is_empty() && connection.searches.is_empty());
        assert!(within("the old watch", watch_ended).await.is_err());
        assert!(within("the old search", search_ended).await.is_err());
        let DownloadQueue::Paired { sender, .. } = &connection.page_queue else {
            panic!("a paired queue");
        };
        assert!(sender.check_engine().is_ok());
        assert!(matches!(old.check_engine(), Err(SecureError::Replaced)));
    }

    #[tokio::test]
    async fn a_bulk_page_goes_out_compressed_and_in_order_between_text_frames() {
        use rein_transport::engine::Effect;

        let PairedSession {
            _service,
            mut engine,
            path,
            link: mut client_link,
            sender,
            frames,
            ..
        } = paired_session().await;

        // A thread page between two plain frames, through the real writer.
        let mut page = String::from(r#"{"id":2,"result":{"events":["#);
        let mut seq = 0u64;
        while page.len() < 96 * 1024 {
            page.push_str(&format!(
                r#"{{"seq":{seq},"event":{{"type":"item_completed","thread_id":"thr_01JX","item":{{"kind":"message","text":"step {seq}: read the file and ran the tests"}}}}}},"#
            ));
            seq += 1;
        }
        page.push_str("]}}");
        let (sink, _stream) = futures::StreamExt::split(SecureSocket {
            sender: sender.clone(),
            frames,
        });
        let (tx, rx) = mpsc::channel(4);
        // The writer runs until the client has read everything: when it
        // ends it closes the session.
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            mpsc::channel(1).1,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            true,
            Some(PairedLane {
                sender: sender.clone(),
                downloads: mpsc::channel(1).1,
            }),
        ));
        tx.send(Outbound::Text("before".into()))
            .await
            .expect("queue");
        tx.send(ReplySender::message(
            Some(sender.clone()),
            page.clone(),
            true,
        ))
        .await
        .expect("queue");
        tx.send(Outbound::Text("after".into()))
            .await
            .expect("queue");

        // The client reads all three in order, and the page cost a fraction
        // of its size on the wire: it was deflated before it was sealed.
        let mut wire = 0;
        let mut delivered = Vec::new();
        while delivered.len() < 3 {
            let packet = tokio::time::timeout(Duration::from_secs(10), client_link.rx.recv())
                .await
                .expect("a packet in time")
                .expect("link open");
            wire += packet.len();
            for effect in engine.on_packet(path, &packet, 40).expect("packet") {
                if let Effect::Frame(frame) = effect {
                    delivered.push(frame);
                }
            }
        }
        assert_eq!(
            delivered,
            vec![
                rein_transport::AppFrame::text("before"),
                rein_transport::AppFrame::text(page.clone()),
                rein_transport::AppFrame::text("after"),
            ]
        );
        assert!(
            wire * 4 < page.len(),
            "{wire} bytes on the wire for a {} byte page",
            page.len()
        );
        drop(tx);
        writer.await.expect("the writer ends");
    }

    #[tokio::test]
    async fn bulk_without_a_paired_session_is_written_like_any_text_frame() {
        // The loopback socket has no session to compress in: a bulk frame
        // goes out as text, split the same way a paired session splits it.
        let recording = RecordingSink::default();
        let (sink, _stream) = futures::StreamExt::split(recording.clone());
        let (tx, rx) = mpsc::channel(4);
        let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(WIRE_CHUNK_BYTES + 10));
        tx.send(Outbound::Bulk("small".into()))
            .await
            .expect("queue");
        tx.send(Outbound::Bulk(big.clone())).await.expect("queue");
        drop(tx);
        writer_loop(
            sink,
            rx,
            mpsc::channel(1).1,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            true,
            None,
        )
        .await;
        let texts: Vec<String> = recording
            .sent
            .lock()
            .expect("sent")
            .iter()
            .filter_map(|message| match message {
                Message::Text(text) => Some(text.as_str().to_owned()),
                _ => None,
            })
            .collect();
        let mut expected = vec!["small".to_owned()];
        expected.extend(chunked_frames(&big, WIRE_CHUNK_BYTES));
        assert_eq!(texts, expected);
    }

    #[tokio::test]
    async fn a_thread_page_and_the_thread_list_are_queued_as_bulk_and_nothing_else_is() {
        let (_data, state, thread) = replay_fixture().await;
        let (mut connection, _rx) = replay_connection(&state, 8);
        let ask = |id: u64, body: ClientRequest| {
            serde_json::to_string(&ClientFrame { id, body }).expect("frame")
        };
        let requests = [
            (
                ask(
                    1,
                    ClientRequest::ListThreads {
                        filter: Default::default(),
                    },
                ),
                true,
            ),
            (
                ask(
                    2,
                    ClientRequest::GetThread {
                        thread_id: thread.clone(),
                        since_seq: 0,
                        skip_summaries: false,
                        tail_turns: None,
                        before_seq: None,
                    },
                ),
                true,
            ),
            (ask(3, ClientRequest::ListHosts), false),
            (ask(4, ClientRequest::Ping), false),
        ];
        for (text, bulk) in requests {
            let reply = connection.handle_text(&text).await.expect("a reply");
            match connection.reply_outbound(reply) {
                Outbound::Bulk(_) => assert!(bulk, "{text} was queued as bulk"),
                Outbound::Text(_) => assert!(!bulk, "{text} was not queued as bulk"),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// One machine's snapshot at connect's caps: a 160-credential proxy pool
    /// with four windows each (the round-six review's reproduction).
    fn pool_report(pool: u32) -> rein_protocol::AccountLimitsReport {
        use rein_protocol::{
            AccountLimit, AccountLimitSource, AccountLimitSourceKind, AccountLimitsReport,
            HarnessKind, LimitWindow, LimitWindowKind,
        };
        let at: chrono::DateTime<chrono::Utc> = "2026-12-02T18:30:00Z".parse().expect("time");
        let windows = [
            ("five_hour", LimitWindowKind::Session, None, 300),
            ("seven_day", LimitWindowKind::Weekly, None, 10080),
            (
                "seven_day:sonnet",
                LimitWindowKind::Weekly,
                Some("Sonnet"),
                10080,
            ),
            (
                "seven_day:opus",
                LimitWindowKind::Weekly,
                Some("Opus"),
                10080,
            ),
        ];
        AccountLimitsReport {
            checked_at: at,
            sources: vec![AccountLimitSource {
                id: format!("proxy_profile_{pool}"),
                label: format!("Team Claude pool {pool}"),
                kind: AccountLimitSourceKind::Proxy,
                hub: Some(format!("{pool:064x}")),
                harnesses: vec![HarnessKind::ClaudeCode],
                checked_at: at,
                accounts: (0..160)
                    .map(|i| AccountLimit {
                        id: format!("{i:016x}"),
                        identity: Some(format!("claude:email:{:064x}", pool * 1000 + i)),
                        provider: "claude".into(),
                        harness: Some(HarnessKind::ClaudeCode),
                        label: Some(format!("developer-{pool}-{i}@example.test")),
                        plan: Some("Max".into()),
                        checked_at: at,
                        windows: windows
                            .iter()
                            .map(|(id, kind, label, minutes)| LimitWindow {
                                id: (*id).into(),
                                kind: *kind,
                                label: label.map(str::to_owned),
                                window_minutes: Some(*minutes),
                                used_percent: Some(12.5),
                                resets_at: Some("2026-12-03T05:30:00Z".parse().expect("time")),
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_limits_report_over_one_paired_frame_is_sent_in_chunks_that_each_fit() {
        use crate::account_limits::merge::{ThisMachine, merge};
        use rein_protocol::{AccountLimitsMachineSnapshot, AccountLimitsRemoteState};

        // Three machines, each with its own 160-credential pool at connect's
        // caps: the merged report is far over one 512 KiB transport frame.
        let local = pool_report(1);
        let peers: Vec<_> = (2..=3)
            .map(|pool| AccountLimitsMachineSnapshot {
                machine_id: format!("bad0a00a-8900-4000-8000-{pool:012}"),
                machine_name: format!("Team host {pool}"),
                received_at: local.checked_at,
                stale: false,
                report: pool_report(pool),
            })
            .collect();
        for snapshot in std::iter::once(&local).chain(peers.iter().map(|peer| &peer.report)) {
            let size = serde_json::to_vec(snapshot).expect("snapshot").len();
            assert!(size < rein_protocol::ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES);
        }
        let merged = merge(
            &local,
            &ThisMachine {
                id: "bad0a00a-8900-4000-8000-000000000001".into(),
                label: "Team host 1".into(),
            },
            &peers,
            Some(AccountLimitsRemoteState::Ok),
        );

        // Both outbound paths, serialized exactly as the server does: the
        // `GetAccountLimits` reply and the forwarder's live frame. Then an
        // unrelated small reply, which a closed session would never carry.
        let reply = response_frame(
            42,
            ResponseBody::AccountLimits {
                report: merged.clone(),
            },
            Some(MAX_RESPONSE_BYTES),
        );
        let pushed = serde_json::to_string(&ServerFrame::AccountLimitsChanged {
            report: merged.clone(),
        })
        .expect("live frame");
        let after = response_frame(43, ResponseBody::Hosts { hosts: Vec::new() }, None);
        for frame in [&reply, &pushed] {
            assert!(
                frame.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES,
                "the report is meant to exceed one paired frame ({} bytes)",
                frame.len()
            );
        }

        // The paired connection's real writer, sending into a real session.
        let session = Arc::new(std::sync::Mutex::new(rein_transport::SessionLayer::new()));
        let admitted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (sink, _stream) = futures::StreamExt::split(PairedSink {
            session: Arc::clone(&session),
            admitted: Arc::clone(&admitted),
        });
        let (tx, rx) = mpsc::channel(8);
        let writer = tokio::spawn(writer_loop(
            sink,
            rx,
            mpsc::channel(1).1,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
            true,
            None,
        ));
        for frame in [&reply, &pushed, &after] {
            tx.send(Outbound::Text(frame.clone())).await.expect("queue");
        }
        drop(tx);
        writer.await.expect("writer");

        // Every message the session was handed fit one frame, so none was
        // refused (a refusal closes the whole paired session).
        let admitted = admitted.lock().expect("admitted").clone();
        let mut sent = Vec::new();
        for result in admitted {
            match result {
                Ok(text) => sent.push(text),
                Err(error) => panic!("the paired session refused a frame: {error}"),
            }
        }
        assert!(sent.len() > 3, "the report went out in chunks");
        for text in &sent {
            assert!(
                text.len() <= MAX_RESPONSE_BYTES,
                "{} bytes is over one paired frame",
                text.len()
            );
        }

        // Joined the way the client joins them, the frames are the reply,
        // the live frame and the unrelated reply, each whole.
        let mut frames = Vec::new();
        let mut joining: Option<String> = None;
        for text in sent {
            let value: serde_json::Value = serde_json::from_str(&text).expect("frame JSON");
            if value["kind"] != "chunk" {
                frames.push(text);
                continue;
            }
            let data = value["data"].as_str().expect("chunk data");
            let buffer = joining.get_or_insert_with(String::new);
            buffer.push_str(data);
            if value["last"] == true {
                frames.extend(joining.take());
            }
        }
        assert_eq!(frames, [reply, pushed, after]);
    }

    async fn replay_daemon() -> (tempfile::TempDir, crate::daemon::BoundDaemon) {
        use rein_protocol::HostId;

        let data = tempfile::tempdir().expect("daemon dir");
        let config = crate::config::Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: crate::remote::TailscaleMode::Off,
            network_access: None,
            network_port: 0,
        };
        let daemon = crate::daemon::DaemonBuilder::new(config)
            .with_local_host(HostId::new("host_replay_test"), "replay test")
            .with_harness_homes(data.path().join("claude"), data.path().join("codex"))
            .without_title_agents()
            .with_catalog(Arc::new(crate::harnesses::StaticHarnessCatalog::with(
                Arc::new(rein_harness::FakeHarness::new()),
            )))
            .build()
            .await
            .expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        (data, bound)
    }

    /// A daemon on a temporary data directory with one thread to append to.
    async fn replay_fixture() -> (tempfile::TempDir, AppState, rein_protocol::ThreadId) {
        let (data, bound) = replay_daemon().await;
        let state = bound.app_state().clone();
        let thread = state
            .manager
            .create_thread(replay_thread(data.path(), "first"))
            .await
            .expect("create thread");
        (data, state, thread.thread_id)
    }

    #[tokio::test]
    async fn health_checks_for_a_deferred_forge_write_even_without_a_turn() {
        let (_data, bound) = replay_daemon().await;
        let mut state = bound.app_state().clone();
        let (_server, _dir, forge, repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let (conn, _rx) = replay_connection(&state, 4);
        let request = ClientRequest::ForgeComment {
            account_id: Some("acct_pr".into()),
            repo,
            number: 7,
            body: "review".into(),
        };
        let write = reads::Gate::new(&conn, &request).unwrap();
        let Json(busy) = healthz(State(state.clone()), Query(HashMap::new())).await;
        assert_eq!(busy["active_turns"], 0);
        assert_eq!(busy["restart_idle"], false);
        drop(write);
        let Json(idle) = healthz(State(state), Query(HashMap::new())).await;
        assert_eq!(idle["restart_idle"], true);
    }

    #[tokio::test]
    async fn ssh_probe_never_waits_for_a_thread_record() {
        let (_data, state, thread) = replay_fixture().await;
        let held = state.manager.hold_thread_record(&thread).await.unwrap();
        let Json(probe) = within(
            "SSH probe",
            healthz(
                State(state.clone()),
                Query(HashMap::from([("probe".into(), "1".into())])),
            ),
        )
        .await;
        assert_eq!(probe, json!({"status":"ok", "version":crate::version()}));
        drop(held);
        let Json(diagnostics) = healthz(State(state), Query(HashMap::new())).await;
        assert_eq!(diagnostics["threads"], 1);
        assert!(diagnostics["active_turns"].is_number());
    }

    /// A new thread on [`replay_fixture`]'s host.
    fn replay_thread(workspace: &std::path::Path, prompt: &str) -> crate::threads::NewThread {
        use rein_protocol::{HarnessKind, HostId, RuntimeMode};

        crate::threads::NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_replay_test"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.display().to_string(),
            model: "fake-model".into(),
            prompt: prompt.into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
        }
    }

    /// A socket in memory for [`handle_socket`]: the test writes client
    /// frames into `inbound` and reads the daemon's from `outbound`.
    struct MemorySocket {
        inbound: mpsc::UnboundedReceiver<Message>,
        outbound: mpsc::UnboundedSender<Message>,
    }

    impl Stream for MemorySocket {
        type Item = Result<Message, std::io::Error>;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let inbound = &mut self.get_mut().inbound;
            let next = inbound.poll_recv(cx);
            if matches!(next, Poll::Ready(Some(Message::Close(_)))) {
                // Let the test know the reader has consumed the close.
                inbound.close();
            }
            next.map(|message| message.map(Ok))
        }
    }

    impl Sink<Message> for MemorySocket {
        type Error = std::io::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.get_mut()
                .outbound
                .send(item)
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A local connection served by [`handle_socket`] that has said hello.
    struct LiveSocket {
        to_daemon: mpsc::UnboundedSender<Message>,
        from_daemon: mpsc::UnboundedReceiver<Message>,
        task: JoinHandle<()>,
    }

    impl LiveSocket {
        async fn open(state: &AppState) -> Self {
            let (to_daemon, inbound) = mpsc::unbounded_channel();
            let (outbound, from_daemon) = mpsc::unbounded_channel();
            let task = tokio::spawn(handle_socket(
                MemorySocket { inbound, outbound },
                state.clone(),
                SessionOrigin::local_authenticated(),
                None,
            ));
            let mut socket = Self {
                to_daemon,
                from_daemon,
                task,
            };
            socket.send(
                1,
                ClientRequest::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    device: DeviceInfo {
                        device_id: rein_protocol::DeviceId::new("dev_ping"),
                        name: "ping test".into(),
                        platform: "linux".into(),
                        app_version: "0.0.0".into(),
                    },
                },
            );
            match socket.reply(1).await {
                Ok(ResponseBody::Hello {
                    ping,
                    pinned_writes,
                    staged_selections,
                    ..
                }) => {
                    assert!(ping, "the hello offers ping");
                    assert_eq!(pinned_writes, Some(true));
                    assert_eq!(staged_selections, Some(true));
                }
                other => panic!("expected the hello, got {other:?}"),
            }
            socket
        }

        fn send(&self, id: u64, body: ClientRequest) {
            let text = serde_json::to_string(&ClientFrame { id, body }).expect("frame");
            self.to_daemon
                .send(Message::Text(text.into()))
                .expect("socket open");
        }

        /// The next response on the socket, which must answer `id`; events
        /// in between are skipped.
        async fn reply(&mut self, id: u64) -> Result<ResponseBody, ProtoError> {
            loop {
                let message = self.from_daemon.recv().await.expect("socket open");
                let Message::Text(text) = message else {
                    continue;
                };
                if let Ok(ServerFrame::Response { id: got, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                {
                    assert_eq!(got, id, "replies came out of order");
                    return result;
                }
            }
        }
    }

    /// The harnesses found after a hello or a host list was put together
    /// reach the client behind that answer, also when its queue is full: a
    /// client that connects right after a start is told once they are known.
    #[tokio::test]
    async fn a_host_change_follows_the_answer_it_corrects() {
        use rein_protocol::HarnessKind;

        let (_data, state, _thread) = replay_fixture().await;
        within("the first detection", async {
            while state.hosts.installed_harnesses().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let hello = ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: rein_protocol::DeviceId::new("dev_hosts"),
                name: "hosts test".into(),
                platform: "linux".into(),
                app_version: "0.0.0".into(),
            },
        };
        for body in [hello, ClientRequest::ListHosts] {
            state.hosts.set_installed([]);
            let greeted = matches!(body, ClientRequest::ListHosts);
            let (mut connection, mut rx) = replay_connection(&state, 1);
            connection.hello_done = greeted;
            connection.ready.store(greeted, Ordering::Relaxed);
            let forwarders = handlers::spawn_forwarders(&connection);

            let text = serde_json::to_string(&ClientFrame { id: 1, body }).expect("frame");
            let answer = connection.handle_text(&text).await.expect("an answer");
            state.hosts.set_installed([HarnessKind::ClaudeCode]);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(rx.try_recv().is_err(), "the change overtook the answer");

            // As the lane does.
            let queued = connection.send(Outbound::Text(answer)).await;
            assert!(queued.is_ok(), "the answer is queued");
            connection.answering = None;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut told = Vec::new();
            while told.len() < 2 {
                let next = within("the answer and the change", rx.recv()).await;
                let Some(Outbound::Text(text)) = next else {
                    panic!("not a text frame");
                };
                let hosts = match serde_json::from_str(&text).expect("a frame") {
                    ServerFrame::Response {
                        result:
                            Ok(ResponseBody::Hello { hosts, .. } | ResponseBody::Hosts { hosts }),
                        ..
                    } => hosts,
                    ServerFrame::Event {
                        event: Event::HostsChanged { hosts, .. },
                        ..
                    } => hosts,
                    // Another service's news, such as the computer's load.
                    _ => continue,
                };
                told.push(hosts[0].harnesses.clone());
            }
            assert_eq!(told, [Vec::new(), vec![HarnessKind::ClaudeCode]]);
            for forwarder in forwarders {
                forwarder.abort();
            }
        }
    }

    /// While the history is rebuilt a message waits, and the health check, the
    /// thread list and a new window's subscription do not (ADR-263).
    #[tokio::test]
    async fn health_and_lists_answer_while_a_message_waits_for_the_rebuild() {
        let (_data, state, thread_id) = replay_fixture().await;
        let rebuild = state.manager.hold_writes().await;
        let mut sent = {
            let manager = Arc::clone(&state.manager);
            tokio::spawn(async move {
                manager
                    .send_message(&thread_id, "meanwhile".into(), Vec::new())
                    .await
            })
        };
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut sent)
                .await
                .is_err(),
            "the message waits"
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            let Json(health) = healthz(State(state.clone()), Query(HashMap::new())).await;
            assert_eq!(health["threads"], 1);
            let mut socket = LiveSocket::open(&state).await;
            socket.send(
                2,
                ClientRequest::Subscribe {
                    watch_damaged_threads: None,
                    since_boot_id: None,
                    topics: vec![Topic::All],
                    since_seq: None,
                    accepts_snapshot: false,
                    thread_ids: None,
                },
            );
            assert!(matches!(
                socket.reply(2).await,
                Ok(ResponseBody::Subscribed { .. })
            ));
            socket.task.abort();
        })
        .await
        .expect("a reader waited for the rebuild");
        drop(rebuild);
        sent.await.expect("send task").expect("accepted after it");
    }

    /// ADR-204: a ping is answered from the reader while the ordered lane
    /// runs a slow request, so a busy daemon never looks dead.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_slow_request_holds_the_lane() {
        let (_data, state, _thread) = replay_fixture().await;
        let mut socket = LiveSocket::open(&state).await;
        // A subscribe waits for the append lock, which the test holds: the
        // lane is stuck behind it, as behind a slow forge call.
        let held = state.manager.lock_append().await;
        socket.send(
            2,
            ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: false,
                thread_ids: None,
            },
        );
        socket.send(3, ClientRequest::Ping);
        let pong = tokio::time::timeout(Duration::from_secs(2), socket.reply(3))
            .await
            .expect("the ping is answered while the lane is busy");
        assert_eq!(pong, Ok(ResponseBody::Ack));
        drop(held);
        assert!(matches!(
            socket.reply(2).await,
            Ok(ResponseBody::Subscribed { .. })
        ));
        socket.task.abort();
    }

    #[tokio::test]
    async fn socket_loss_closes_admission_before_the_ordered_lane_drains() {
        let (_data, state, _) = replay_fixture().await;
        let mut socket = LiveSocket::open(&state).await;
        let held = state.manager.lock_append().await;
        socket.send(
            2,
            ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: false,
                thread_ids: None,
            },
        );
        let mut settings = state.worktree_settings.get();
        let before = settings.branch_prefix.clone();
        settings.branch_prefix = "never-dispatched/".into();
        socket.send(3, ClientRequest::SetWorktreeSettings { settings });
        socket.to_daemon.send(Message::Close(None)).unwrap();
        within("reader saw close", socket.to_daemon.closed()).await;
        drop(held);
        // The memory sink remains open so we can inspect the drain.
        socket.reply(2).await.unwrap();
        let refusal = socket.reply(3).await.unwrap_err();
        assert_eq!(refusal.code, ProtoErrorCode::Forbidden);
        assert_eq!(state.worktree_settings.get().branch_prefix, before);
        socket.task.await.unwrap();
    }

    /// The control case: anything but a ping still waits its turn.
    #[tokio::test]
    async fn other_requests_still_wait_their_turn_on_the_lane() {
        let (_data, state, _thread) = replay_fixture().await;
        let mut socket = LiveSocket::open(&state).await;
        let held = state.manager.lock_append().await;
        socket.send(
            2,
            ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: false,
                thread_ids: None,
            },
        );
        socket.send(3, ClientRequest::ListHosts);
        // Events may arrive meanwhile; no response may.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), socket.reply(2))
                .await
                .is_err(),
            "nothing may overtake the request ahead of it"
        );
        drop(held);
        assert!(matches!(
            socket.reply(2).await,
            Ok(ResponseBody::Subscribed { .. })
        ));
        assert!(matches!(
            socket.reply(3).await,
            Ok(ResponseBody::Hosts { .. })
        ));
        socket.task.abort();
    }

    /// A ping before the hello is refused in order, like any request.
    #[tokio::test]
    async fn a_ping_before_the_hello_is_refused() {
        let (_data, state, _thread) = replay_fixture().await;
        let (connection, _rx) = replay_connection(&state, 8);
        let mut connection = connection;
        connection.hello_done = false;
        let text = serde_json::to_string(&ClientFrame {
            id: 4,
            body: ClientRequest::Ping,
        })
        .expect("frame");
        let reply = connection.handle_text(&text).await.expect("a reply");
        assert!(reply.contains("unauthorized"), "{reply}");
        let pings = PingLane {
            state: state.clone(),
            origin: SessionOrigin::local(),
            hello: Arc::new(AtomicBool::new(false)),
            frame_limit: None,
        };
        assert!(
            pings.answer(&text).is_none(),
            "no fast answer before the hello"
        );
        pings.hello.store(true, Ordering::Release);
        assert!(pings.answer(&text).is_some());
    }

    /// One `once` request on its own connection, as a client resending
    /// after a drop opens a new one (ADR-210).
    async fn send_once(
        state: &AppState,
        id: u64,
        action_id: &str,
        request: ClientRequest,
    ) -> Result<ResponseBody, ProtoError> {
        let (mut connection, _rx) = replay_connection(state, 8);
        let text = serde_json::to_string(&ClientFrame {
            id,
            body: ClientRequest::Once {
                action_id: action_id.into(),
                request: Box::new(request),
            },
        })
        .expect("frame");
        let reply = connection.handle_text(&text).await.expect("a reply");
        match serde_json::from_str::<ServerFrame>(&reply).expect("a response frame") {
            ServerFrame::Response { id: got, result } => {
                assert_eq!(got, id);
                result
            }
            other => panic!("expected a response, got {other:?}"),
        }
    }

    /// A request answered early is counted under its error's class, not as a
    /// failure nobody can name (`docs/telemetry.md`).
    #[tokio::test]
    async fn an_early_answer_notes_its_outcome_for_telemetry() {
        async fn noted(
            connection: &mut Connection,
            text: &str,
        ) -> (&'static str, Option<&'static str>) {
            let mut timer = crate::telemetry::RequestTimer::noting();
            let reply = connection.answer_frame(text, &mut timer).await;
            assert!(reply.is_some(), "{text} is answered");
            timer.noted()
        }
        let frame = |body: serde_json::Value| json!({"id": 1, "body": body}).to_string();
        let once = |action_id: &str, request: serde_json::Value| {
            frame(json!({"type": "once", "action_id": action_id, "request": request}))
        };

        let (_data, state, thread) = replay_fixture().await;
        wait_for_turn_end(&state, &thread).await;
        let rename = |title: &str| json!({"type": "rename_thread", "thread_id": thread.as_str(), "title": title});
        let (mut connection, _rx) = replay_connection(&state, 8);

        assert_eq!(
            noted(&mut connection, "not a frame").await,
            ("invalid", Some("invalid_request"))
        );
        connection.hello_done = false;
        assert_eq!(
            noted(&mut connection, &frame(json!({"type": "list_hosts"}))).await,
            ("list_hosts", Some("unauthorized"))
        );
        connection.hello_done = true;

        // Another computer's files: one request answered from its own task,
        // one on the connection's lane.
        for (request, method) in [
            (
                json!({"type": "fs_list", "host": "host_elsewhere", "workspace": "/w", "path": ""}),
                "fs_list",
            ),
            (
                json!({
                    "type": "fs_turn_changes",
                    "host": "host_elsewhere",
                    "workspace": "/w",
                    "thread_id": thread.as_str(),
                    "turn_id": "tu_none",
                }),
                "fs_turn_changes",
            ),
        ] {
            assert_eq!(
                noted(&mut connection, &frame(request)).await,
                (method, Some("unsupported"))
            );
        }

        // The first copy, its resend, the id reused, and a request that may
        // not be sent once.
        for (text, expected) in [
            (once("act_1", rename("One")), ("rename_thread", Some("ok"))),
            (once("act_1", rename("One")), ("rename_thread", Some("ok"))),
            (
                once("act_1", rename("Two")),
                ("rename_thread", Some("invalid_request")),
            ),
            (
                once("act_2", json!({"type": "list_hosts"})),
                ("list_hosts", Some("invalid_request")),
            ),
        ] {
            assert_eq!(noted(&mut connection, &text).await, expected, "{text}");
        }

        let key = [23u8; 32];
        state
            .devices
            .insert_scoped("viewer".to_owned(), key, vec![PairScope::View])
            .unwrap();
        connection.origin = SessionOrigin::secure(key);
        assert_eq!(
            noted(&mut connection, &frame(rename("Three"))).await,
            ("rename_thread", Some("forbidden"))
        );
    }

    /// ADR-210: a resent rename or mode change carries the first copy's id,
    /// so it is answered with the first copy's answer and never undoes a
    /// change another device made in between.
    #[tokio::test]
    async fn a_resent_action_never_undoes_a_change_made_in_between() {
        use rein_protocol::RuntimeMode;

        let (_data, state, thread) = Box::pin(replay_fixture()).await;
        wait_for_turn_end(&state, &thread).await;
        let rename = |title: &str| ClientRequest::RenameThread {
            thread_id: thread.clone(),
            title: title.into(),
        };
        let phone = send_once(&state, 2, "act_rename", rename("From the phone")).await;
        assert!(
            matches!(phone, Ok(ResponseBody::ThreadRenamed { .. })),
            "{phone:?}"
        );
        // The phone never saw that answer. Meanwhile the desktop renames it.
        state
            .manager
            .rename_thread(&thread, "From the desktop")
            .await
            .expect("desktop rename");
        // The phone's resend gets the first answer and changes nothing.
        let resent = send_once(&state, 3, "act_rename", rename("From the phone")).await;
        assert_eq!(resent, phone);
        let summary = state.manager.thread_summary(&thread).await.expect("thread");
        assert_eq!(summary.title, "From the desktop");

        // A permission raise, a downgrade on another device, then the resend.
        let raise = ClientRequest::SetThreadRuntimeMode {
            thread_id: thread.clone(),
            mode: RuntimeMode::FullAccess,
        };
        assert_eq!(
            send_once(&state, 4, "act_mode", raise.clone()).await,
            Ok(ResponseBody::Ack)
        );
        state
            .manager
            .set_thread_runtime_mode(&thread, RuntimeMode::ApprovalRequired)
            .await
            .expect("downgrade");
        assert_eq!(
            send_once(&state, 5, "act_mode", raise).await,
            Ok(ResponseBody::Ack)
        );
        let summary = state.manager.thread_summary(&thread).await.expect("thread");
        assert_eq!(summary.runtime_mode, RuntimeMode::ApprovalRequired);

        check_invalid_resends(&state, &thread, rename).await;
    }

    async fn check_invalid_resends(
        state: &AppState,
        thread: &rein_protocol::ThreadId,
        rename: impl Fn(&str) -> ClientRequest,
    ) {
        // The same id for another request is refused, never answered.
        let reused = send_once(state, 6, "act_mode", rename("Something else")).await;
        assert!(
            matches!(&reused, Err(error) if error.code == ProtoErrorCode::InvalidRequest),
            "{reused:?}"
        );
        // Only thread actions, a Stop and an approval answer run once.
        let read = send_once(state, 7, "act_read", ClientRequest::ListHosts).await;
        assert!(
            matches!(&read, Err(error) if error.code == ProtoErrorCode::InvalidRequest),
            "{read:?}"
        );
        let nested = send_once(
            state,
            8,
            "act_nested",
            ClientRequest::Once {
                action_id: "act_inner".into(),
                request: Box::new(rename("Nested")),
            },
        )
        .await;
        assert!(
            matches!(&nested, Err(error) if error.code == ProtoErrorCode::InvalidRequest),
            "{nested:?}"
        );
        let summary = state.manager.thread_summary(thread).await.expect("thread");
        assert_eq!(summary.title, "From the desktop");
    }

    /// ADR-204: the list names the journal head it was read at, read before
    /// the summaries, so a client can keep rows from later events.
    ///
    /// A new thread's first append is held with its record locked. The list
    /// reads the head, starts reading summaries and waits on that record; only
    /// then is the append let through. Its summary is listed with the change,
    /// and the head the list names is below the change's seq. Read the other
    /// way round, the head would be read after the append and name it.
    #[tokio::test]
    async fn a_thread_list_names_the_journal_head_it_was_read_at() {
        let (data, state, thread) = replay_fixture().await;
        let (mut connection, _rx) = replay_connection(&state, 8);
        let pause = state.manager.pause_next_append();
        let creating = tokio::spawn({
            let manager = state.manager.clone();
            let request = replay_thread(data.path(), "second");
            async move { manager.create_thread(request).await }
        });
        tokio::time::timeout(Duration::from_secs(30), pause.arrived())
            .await
            .expect("the append reached the gate");
        let started = state.manager.notify_next_list();
        let text = serde_json::to_string(&ClientFrame {
            id: 5,
            body: ClientRequest::ListThreads {
                filter: Default::default(),
            },
        })
        .expect("frame");
        let (reply, ()) = tokio::join!(connection.handle_text(&text), async {
            started.notified().await;
            pause.release();
        });
        let reply = reply.expect("a reply");
        let created = creating.await.expect("join").expect("create");
        match serde_json::from_str::<ServerFrame>(&reply).expect("frame") {
            ServerFrame::Response {
                result:
                    Ok(ResponseBody::Threads {
                        threads, head_seq, ..
                    }),
                ..
            } => {
                let head_seq = head_seq.expect("the list names its head");
                assert!(
                    head_seq < created.seq,
                    "head {head_seq} read after the change at {}",
                    created.seq
                );
                assert!(threads.iter().any(|summary| summary.thread_id == thread));
                assert!(
                    threads
                        .iter()
                        .any(|summary| summary.thread_id == created.thread_id),
                    "the thread written after the head is listed"
                );
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    /// A connection whose outbound queue holds `capacity` frames.
    fn replay_connection(
        state: &AppState,
        capacity: usize,
    ) -> (Connection, mpsc::Receiver<Outbound>) {
        let (tx, rx) = mpsc::channel::<Outbound>(capacity);
        let connection = Connection {
            state: state.clone(),
            hello_done: true,
            pairing_cards: Default::default(),
            topics: Arc::new(RwLock::new(vec![Topic::All])),
            ready: Arc::new(AtomicBool::new(true)),
            last_seq: Arc::new(AtomicU64::new(0)),
            device: None,
            viewer_id: state.terminals.next_viewer_id(),
            paste_budget: Arc::new(Semaphore::new(crate::terminal::session::INPUT_QUEUE_BYTES)),
            tx: tx.clone(),
            origin: SessionOrigin::local(),
            watches: HashMap::new(),
            reads: reads::Work::default(),
            git_view: Default::default(),
            searches: HashMap::new(),
            downloads: tokio::task::JoinSet::new(),
            blob_sends: tokio::task::JoinSet::new(),
            blob_turns: Arc::new(Semaphore::new(MAX_BLOB_SENDS)),
            page_queue: DownloadQueue::Plain(tx.clone()),
            chunks: HashMap::new(),
            overflowed: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            replay_gate: Arc::default(),
            answer_gate: Arc::default(),
            answering: None,
            thread_watch: Arc::default(),
            watch_damage: watch::channel(false).0,
            setup_client: crate::harness_setup::SetupClient::new(),
            local_servers: Arc::new(crate::local_servers::ConnectionServers::new(tx.clone())),
            browser_connection: state.browser_agent.connection_id(),
            devices: Arc::new(crate::devices::ConnectionDevices::new(tx.clone())),
            bulk_reply: false,
        };
        (connection, rx)
    }

    /// ADR-151 (GPT P0): a secret answer is taken only over a Noise session
    /// or this computer's loopback socket after its token was checked. Any
    /// other unencrypted path is refused and the card keeps waiting.
    #[tokio::test]
    async fn a_secret_answer_needs_a_private_channel() {
        let (_data, state, thread) = replay_fixture().await;
        let field = rein_protocol::SecretRequestField {
            name: "value".into(),
            label: "Token".into(),
            placeholder: None,
            secret: true,
        };
        let value = ["prv", &"W8q".repeat(6)].concat();
        let frame = |request_id: &str| {
            serde_json::to_string(&ClientFrame {
                id: 1,
                body: ClientRequest::AnswerSecretRequest {
                    thread_id: thread.clone(),
                    request_id: request_id.into(),
                    answer: rein_protocol::SecretAnswer::Save {
                        values: rein_protocol::SecretValues(
                            [("value".to_owned(), value.clone())].into(),
                        ),
                    },
                },
            })
            .expect("frame")
        };
        let reply = |text: Option<String>| -> ServerFrame {
            serde_json::from_str(&text.expect("a reply")).expect("server frame")
        };
        // Noise sessions are private too; they also need a paired device's
        // scopes, which other tests cover.
        assert!(SessionOrigin::secure([3; 32]).private_channel);
        assert!(SessionOrigin::relay(None, Some([4; 32])).private_channel);
        let origins = [
            ("plain loopback", SessionOrigin::local(), false),
            (
                "desktop loopback",
                SessionOrigin::local_authenticated(),
                true,
            ),
        ];
        for (index, (name, origin, accepted)) in origins.into_iter().enumerate() {
            let request_id = format!("sr_{index}");
            let mut waiting = state.secret_requests.register(
                &thread,
                None,
                thread.clone(),
                &request_id,
                std::slice::from_ref(&field),
            );
            let (mut connection, _rx) = replay_connection(&state, 8);
            connection.origin = origin;
            let ServerFrame::Response { result, .. } =
                reply(connection.handle_frame(&frame(&request_id)).await)
            else {
                panic!("{name}: not a response");
            };
            if accepted {
                assert_eq!(result, Ok(ResponseBody::Ack), "{name}");
                assert!(
                    matches!(
                        waiting.try_recv(),
                        Ok(crate::secret_requests::Answered::Saved(_))
                    ),
                    "{name}"
                );
            } else {
                let error = result.expect_err(name);
                assert_eq!(error.code, ProtoErrorCode::Unauthorized, "{name}");
                assert!(waiting.try_recv().is_err(), "{name}: the agent was woken");
                assert!(
                    state.secret_requests.is_waiting(&thread, &request_id),
                    "{name}: the card stopped waiting"
                );
            }
        }
    }

    /// A listener that accepts and holds every connection, for tunnels.
    async fn holding_listener() -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        address
    }

    /// The tunnel frame `kind` for `stream_id`, as a client sends it.
    fn tunnel_frame(kind: BinaryKind, stream_id: u32) -> Vec<u8> {
        let mut frame = BinaryFrame::new(kind, stream_id, 0);
        if kind == BinaryKind::TunnelData {
            frame.payload = b"GET / HTTP/1.1\r\n".to_vec();
        }
        frame.encode()
    }

    /// Asserts `reply` is the binary error a missing `terminal` scope gets,
    /// and that the tunnel's close frame followed.
    async fn assert_refused_and_closed(
        reply: Option<Outbound>,
        rx: &mut mpsc::Receiver<Outbound>,
        stream_id: u32,
    ) {
        let Some(Outbound::Text(text)) = reply else {
            panic!("expected an error frame, got {reply:?}");
        };
        match serde_json::from_str::<ServerFrame>(&text).unwrap() {
            ServerFrame::Event {
                event: Event::Error { message, .. },
                ..
            } => assert!(message.contains("`terminal` permission"), "{message}"),
            other => panic!("expected an error event, got {other:?}"),
        }
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rx.recv().await {
                    Some(Outbound::Text(text)) => {
                        if let Ok(ServerFrame::TunnelClosed { stream_id: id, .. }) =
                            serde_json::from_str::<ServerFrame>(&text)
                        {
                            return id;
                        }
                    }
                    Some(_) => {}
                    None => panic!("the connection closed"),
                }
            }
        })
        .await
        .expect("a close frame");
        assert_eq!(closed, stream_id);
    }

    #[tokio::test]
    async fn refused_paste_results_name_the_stream_and_paste_only_when_requested() {
        let (_data, state, _thread) = replay_fixture().await;
        let (mut connection, _rx) = replay_connection(&state, 8);
        for seq in [26, 28] {
            let bytes = BinaryFrame::new(BinaryKind::PtyInput, 99, seq).encode();
            let Some(Outbound::Binary(reply)) = connection.handle_binary(&bytes) else {
                panic!("missing paste result")
            };
            let frame = BinaryFrame::decode(&reply).unwrap();
            assert_eq!(frame.kind, BinaryKind::PtyPasteResult);
            assert_eq!(
                (frame.stream_id, frame.seq, frame.payload),
                (99, seq, vec![0])
            );
        }
        let old = BinaryFrame::new(BinaryKind::PtyInput, 99, 22).encode();
        assert!(matches!(
            connection.handle_binary(&old),
            Some(Outbound::Text(_))
        ));
    }

    #[tokio::test]
    async fn tunnel_frames_from_a_device_without_terminal_are_refused_and_close_it() {
        let (_data, state, _thread) = replay_fixture().await;
        let viewer = [21u8; 32];
        state
            .devices
            .insert_scoped("dev_view", viewer, vec![PairScope::View])
            .unwrap();
        let address = holding_listener().await;
        for kind in [BinaryKind::TunnelData, BinaryKind::TunnelAck] {
            let (mut connection, mut rx) = replay_connection(&state, 64);
            connection.origin = SessionOrigin::secure(viewer);
            // A tunnel the connection holds, however it came to hold it.
            let stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let tunnels = &connection.local_servers.tunnels;
            let id = tunnels.start(stream, state.local_servers.tunnel_watch());
            let reply = connection.handle_binary(&tunnel_frame(kind, id));
            assert_refused_and_closed(reply, &mut rx, id).await;
            assert_eq!(connection.local_servers.tunnels.open_count(), 0, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_tunnel_closes_on_its_next_frame_once_terminal_is_taken_away() {
        let (_data, state, _thread) = replay_fixture().await;
        let operator = [22u8; 32];
        let grant = |scopes| {
            state
                .devices
                .insert_scoped("dev_operator", operator, scopes)
                .unwrap();
        };
        let address = holding_listener().await;
        for kind in [BinaryKind::TunnelData, BinaryKind::TunnelAck] {
            grant(vec![PairScope::View, PairScope::Terminal]);
            let (mut connection, mut rx) = replay_connection(&state, 64);
            connection.origin = SessionOrigin::secure(operator);
            let stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let id = connection
                .local_servers
                .tunnels
                .start(stream, state.local_servers.tunnel_watch());
            // Allowed while the grant holds.
            assert!(
                connection
                    .handle_binary(&tunnel_frame(BinaryKind::TunnelData, id))
                    .is_none()
            );
            assert_eq!(connection.local_servers.tunnels.open_count(), 1);
            // Paired again without `terminal`: the open tunnel goes with it.
            grant(vec![PairScope::View]);
            let reply = connection.handle_binary(&tunnel_frame(kind, id));
            assert_refused_and_closed(reply, &mut rx, id).await;
            assert_eq!(connection.local_servers.tunnels.open_count(), 0, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn thread_move_hello_only_advertises_to_authorized_clients() {
        let (_data, state, _thread) = replay_fixture().await;
        state.manager.set_thread_moves_enabled(true).await.unwrap();
        for (key, scopes, expected) in [
            (
                [21u8; 32],
                vec![PairScope::View, PairScope::Approve, PairScope::Files],
                None,
            ),
            ([22u8; 32], PairScope::ALL.to_vec(), Some(true)),
        ] {
            state
                .devices
                .insert_scoped(format!("device-{}", key[0]), key, scopes)
                .unwrap();
            let (mut conn, _rx) = replay_connection(&state, 8);
            conn.origin = SessionOrigin::secure(key);
            let frame = serde_json::json!({"id":1,"body":{"type":"hello","protocol_version":PROTOCOL_VERSION,"device":{"device_id":"phone","name":"Phone","platform":"ios","app_version":"1"}}});
            let text = conn.handle_frame(&frame.to_string()).await.unwrap();
            let ServerFrame::Response {
                result: Ok(ResponseBody::Hello { thread_moves, .. }),
                ..
            } = serde_json::from_str(&text).unwrap()
            else {
                panic!("hello rejected: {text}")
            };
            assert_eq!(thread_moves, expected);
        }
    }

    #[tokio::test]
    async fn only_the_local_socket_may_sign_this_computer_in() {
        let (_data, state, _thread) = replay_fixture().await;
        let start = || ClientRequest::StartConnectSignIn {
            connect_url: "https://rein.test".into(),
            provider: "orbit".into(),
            machine_name: None,
            expected_user_id: None,
            replace: true,
        };
        for origin in [
            SessionOrigin::relay(Some("dev_phone".into()), Some([7; 32])),
            SessionOrigin::secure([9; 32]),
        ] {
            let (mut connection, _rx) = replay_connection(&state, 8);
            connection.origin = origin;
            for request in [start(), ClientRequest::CancelConnectSignIn] {
                let service = handlers::Service::of(&request).expect("a registered request");
                let error = service
                    .handle(&connection, request)
                    .await
                    .expect_err("a paired device is refused");
                assert_eq!(error.code, ProtoErrorCode::Forbidden);
            }
        }
        assert!(state.connect_sign_in.progress().is_none());

        // The local socket reaches the service: a malformed URL is the
        // service's own refusal, not the origin check.
        let (connection, _rx) = replay_connection(&state, 8);
        let request = ClientRequest::StartConnectSignIn {
            connect_url: "not a url".into(),
            provider: "orbit".into(),
            machine_name: None,
            expected_user_id: None,
            replace: false,
        };
        let service = handlers::Service::of(&request).expect("a registered request");
        let error = service
            .handle(&connection, request)
            .await
            .expect_err("a malformed URL");
        assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
        let service = handlers::Service::of(&ClientRequest::CancelConnectSignIn).unwrap();
        assert!(matches!(
            service
                .handle(&connection, ClientRequest::CancelConnectSignIn)
                .await,
            Ok(ResponseBody::Ack)
        ));
    }

    /// `count` small journal events on `thread_id`, each `size` bytes of text.
    fn filler(thread_id: &rein_protocol::ThreadId, count: usize, size: usize) -> Vec<Event> {
        (0..count)
            .map(|index| Event::Error {
                thread_id: Some(thread_id.clone()),
                message: format!("{index}:{}", "x".repeat(size)),
                hint: None,
                retryable: true,
            })
            .collect()
    }

    /// Runs a subscribe to its answer while reading what it queues.
    async fn drain_subscribe(
        connection: Arc<Connection>,
        rx: &mut mpsc::Receiver<Outbound>,
        since: Option<u64>,
        accepts_snapshot: bool,
    ) -> (ResponseBody, Vec<u64>) {
        drain_subscribe_within(
            connection,
            rx,
            since,
            accepts_snapshot,
            ReplayLimits::DEFAULT,
        )
        .await
    }

    async fn drain_subscribe_within(
        connection: Arc<Connection>,
        rx: &mut mpsc::Receiver<Outbound>,
        since: Option<u64>,
        accepts_snapshot: bool,
        limits: ReplayLimits,
    ) -> (ResponseBody, Vec<u64>) {
        let mut replay = tokio::spawn(async move {
            connection
                .subscribe_within(since, accepts_snapshot, limits, None)
                .await
        });
        let mut seqs = Vec::new();
        let answer = within("the subscribe", async {
            loop {
                tokio::select! {
                    answer = &mut replay => break answer.expect("join").expect("subscribe"),
                    // A replayed event is queued as bulk (ADR-211): one
                    // queued as a plain frame is not counted.
                    Some(Outbound::Bulk(text)) = rx.recv() => {
                        if let Ok(ServerFrame::Event { seq, .. }) = serde_json::from_str(&text) {
                            seqs.push(seq);
                        }
                    }
                }
            }
        })
        .await;
        seqs.extend(queued_seqs(rx));
        (answer, seqs)
    }

    /// Every journal sequence at or below `through`, in order.
    async fn journal_seqs(state: &AppState, through: u64) -> Vec<u64> {
        state
            .manager
            .replay_global_since(0)
            .await
            .expect("journal")
            .into_iter()
            .map(|event| event.seq)
            .filter(|seq| *seq <= through)
            .collect()
    }

    fn boundary(answer: &ResponseBody) -> (u64, bool) {
        match answer {
            ResponseBody::Subscribed {
                replay_through,
                snapshot_required,
            } => (*replay_through, *snapshot_required),
            other => panic!("expected a subscribe answer: {other:?}"),
        }
    }

    /// The sequence of every journal event frame queued so far.
    fn queued_seqs(rx: &mut mpsc::Receiver<Outbound>) -> Vec<u64> {
        let mut seqs = Vec::new();
        while let Ok(message) = rx.try_recv() {
            if let Outbound::Text(text) | Outbound::Bulk(text) = message
                && let Ok(ServerFrame::Event { seq, .. }) = serde_json::from_str(&text)
            {
                seqs.push(seq);
            }
        }
        seqs
    }

    #[tokio::test]
    async fn a_replay_streams_without_holding_the_append_lock() {
        let (_data, state, thread_id) = replay_fixture().await;
        let manager = Arc::clone(&state.manager);
        manager
            .append_wire_only(&thread_id, filler(&thread_id, 40, 8))
            .await
            .expect("append");
        let before = manager.journal_head().await.expect("head");

        // A queue of two frames that nobody reads: the replay stalls on it
        // part-way, the way a slow phone on a relay does.
        let (connection, mut rx) = replay_connection(&state, 2);
        let connection = Arc::new(connection);
        let pause = Arc::new(ReplayPause::default());
        let limits = ReplayLimits {
            pause: Some(Arc::clone(&pause)),
            ..ReplayLimits::DEFAULT
        };
        let mut replay = tokio::spawn({
            let connection = Arc::clone(&connection);
            async move {
                connection
                    .subscribe_within(Some(0), true, limits, None)
                    .await
            }
        });
        within("the replay fixing its head", pause.head_fixed.notified()).await;
        pause.resume.notify_one();

        // Streaming has begun: its first frame is out, and the rest wait
        // behind a queue nobody drains. An append now must finish; were the
        // lock held while streaming, it would wait for a replay that cannot
        // finish, and the guard fails the test instead of letting it hang.
        let mut seqs = Vec::new();
        if let Some(Outbound::Text(text) | Outbound::Bulk(text)) =
            within("the first replay frame", rx.recv()).await
            && let Ok(ServerFrame::Event { seq, .. }) = serde_json::from_str(&text)
        {
            seqs.push(seq);
        }
        let appended = within(
            "an append during the replay",
            manager.append_wire_only(&thread_id, filler(&thread_id, 1, 8)),
        )
        .await
        .expect("append");

        let answer = within("the replay", async {
            loop {
                tokio::select! {
                    answer = &mut replay => break answer.expect("join").expect("subscribe"),
                    Some(Outbound::Text(text) | Outbound::Bulk(text)) = rx.recv() => {
                        if let Ok(ServerFrame::Event { seq, .. }) = serde_json::from_str(&text) {
                            seqs.push(seq);
                        }
                    }
                }
            }
        })
        .await;
        seqs.extend(queued_seqs(&mut rx));
        let (head, snapshot) = boundary(&answer);
        assert!(!snapshot);
        assert!(
            head >= before,
            "the head {head} covers what was there first"
        );
        // The append landed after the head was fixed: it is left to the live
        // stream, and the replay is the whole gap up to that head, in order.
        assert!(
            appended > head,
            "{appended} must be above the replayed head {head}"
        );
        assert_eq!(seqs, journal_seqs(&state, head).await);
        assert_eq!(connection.last_seq.load(Ordering::Relaxed), head);
    }

    /// Waits until `thread_id`'s first turn has ended in the journal.
    async fn wait_for_turn_end(state: &AppState, thread_id: &rein_protocol::ThreadId) {
        within("the fixture turn", async {
            loop {
                let ended = state
                    .manager
                    .replay_global_since(0)
                    .await
                    .expect("journal")
                    .iter()
                    .any(|event| {
                        matches!(&event.event, Event::TurnCompleted { thread_id: ended, .. } if ended == thread_id)
                    });
                if ended {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
    }

    /// ADR-114: a phone that follows thread A wakes after thread B streamed
    /// past the replay cap. It is replayed A's rows and B's summaries and
    /// errors, never B's tokens, and is not told to reload.
    #[tokio::test]
    async fn a_followed_resume_skips_other_threads_detail_and_needs_no_snapshot() {
        use rein_protocol::{HarnessKind, HostId, RuntimeMode};

        let (data, state, followed) = replay_fixture().await;
        let manager = Arc::clone(&state.manager);
        let other = manager
            .create_thread(crate::threads::NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new("host_replay_test"),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: data.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "other".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create thread")
            .thread_id;
        wait_for_turn_end(&state, &followed).await;
        wait_for_turn_end(&state, &other).await;
        let since = manager.journal_head().await.expect("head");

        // B streams far past the cap while A writes a little.
        let limits = ReplayLimits {
            events: 20,
            page: 7,
            ..ReplayLimits::DEFAULT
        };
        let token = |thread: &rein_protocol::ThreadId, index: usize| Event::MessageDelta {
            thread_id: thread.clone(),
            turn_id: rein_protocol::TurnId::new("turn_stream"),
            item_id: "item".into(),
            text: format!("token {index}"),
        };
        manager
            .append_wire_only(&other, (0..60).map(|index| token(&other, index)).collect())
            .await
            .expect("append");
        manager
            .append_wire_only(
                &followed,
                (0..5).map(|index| token(&followed, index)).collect(),
            )
            .await
            .expect("append");
        manager
            .append_wire_only(&other, filler(&other, 2, 4))
            .await
            .expect("append");

        let (connection, mut rx) = replay_connection(&state, 64);
        connection.thread_watch.set(vec![followed.clone()]);
        let (answer, seqs) = drain_subscribe_within(
            Arc::new(connection),
            &mut rx,
            Some(since),
            true,
            limits.clone(),
        )
        .await;
        let (head, snapshot) = boundary(&answer);
        assert!(!snapshot, "B's tokens do not count toward the cap");

        let journal = manager.replay_global_since(since).await.expect("journal");
        let expected: Vec<u64> = journal
            .iter()
            .filter(|event| event.seq <= head)
            .filter(|event| {
                crate::journal::transcript_detail_of(&event.event)
                    .is_none_or(|thread_id| *thread_id == followed)
            })
            .map(|event| event.seq)
            .collect();
        assert_eq!(seqs, expected);
        let sent: Vec<&Event> = journal
            .iter()
            .filter(|event| seqs.contains(&event.seq))
            .map(|event| &event.event)
            .collect();
        assert!(
            !sent
                .iter()
                .any(|event| { crate::journal::transcript_detail_of(event) == Some(&other) }),
            "none of B's transcript detail is replayed"
        );
        assert_eq!(
            sent.iter()
                .filter(|event| matches!(event, Event::MessageDelta { thread_id, .. } if *thread_id == followed))
                .count(),
            5,
            "all of A's tokens are"
        );
        assert_eq!(
            sent.iter()
                .filter(|event| matches!(event, Event::Error { thread_id: Some(thread_id), .. } if *thread_id == other))
                .count(),
            2,
            "B's errors still are"
        );

        // The same gap to a connection that follows every thread is over the
        // cap: the filter is what spared the reload.
        let (connection, mut rx) = replay_connection(&state, 64);
        let (answer, _) = drain_subscribe_within(
            Arc::new(connection),
            &mut rx,
            Some(since),
            true,
            limits.clone(),
        )
        .await;
        assert!(boundary(&answer).1);

        // A stretch longer than the scan cap asks for a reload even when
        // little of it is followed.
        let (connection, mut rx) = replay_connection(&state, 64);
        connection.thread_watch.set(vec![followed.clone()]);
        let (answer, seqs) = drain_subscribe_within(
            Arc::new(connection),
            &mut rx,
            Some(since),
            true,
            ReplayLimits {
                scanned: 10,
                ..limits
            },
        )
        .await;
        assert!(boundary(&answer).1);
        assert!(seqs.is_empty());
    }

    #[tokio::test]
    async fn stop_passes_blocked_files_and_older_pages_but_a_read_follows_its_save() {
        let (data, state, thread_id) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 8);
        let workspace = state
            .fs
            .allow_root(data.path())
            .unwrap()
            .display()
            .to_string();
        let host = rein_protocol::HostId::new("host_replay_test");
        let path = "saved.txt".to_owned();
        let frame = |id, body| serde_json::to_string(&ClientFrame { id, body }).unwrap();
        let (files, wait) = oneshot::channel();
        connection.reads.files = Some(wait);
        let (pages, wait) = watch::channel(());
        connection.reads.pages = Some(wait);
        for request in [
            frame(
                1,
                ClientRequest::FsWrite {
                    host: host.clone(),
                    workspace: workspace.clone(),
                    path: path.clone(),
                    content: "new text".into(),
                    base_etag: None,
                    revert: None,
                },
            ),
            frame(
                2,
                ClientRequest::FsRead {
                    host,
                    workspace,
                    path,
                    bytes_base64: false,
                    max_bytes: None,
                },
            ),
            frame(
                3,
                ClientRequest::GetThread {
                    thread_id: thread_id.clone(),
                    since_seq: 0,
                    skip_summaries: false,
                    tail_turns: Some(1),
                    before_seq: Some(10),
                },
            ),
        ] {
            assert!(connection.handle_text(&request).await.is_none());
        }
        let stop = frame(
            4,
            ClientRequest::Interrupt {
                thread_id,
                turn_id: None,
            },
        );
        assert!(
            within("Stop", connection.handle_text(&stop))
                .await
                .is_some()
        );
        assert!(rx.try_recv().is_err());
        drop(files);
        for id in [1, 2] {
            let Some(Outbound::Reply { text, .. }) = within("file", rx.recv()).await else {
                panic!("file reply")
            };
            let ServerFrame::Response {
                id: actual,
                result: Ok(body),
            } = serde_json::from_str(&text).unwrap()
            else {
                panic!("{text}")
            };
            assert_eq!(id, actual);
            if id == 2 {
                let ResponseBody::FsFile { file } = body else {
                    panic!("expected file")
                };
                assert_eq!(file.content.as_deref(), Some("new text"));
            }
        }
        connection.reads.cancel();
        drop(pages);
        drop(connection);
        assert!(within("cancelled page", rx.recv()).await.is_none());
    }

    #[tokio::test]
    async fn terminal_input_and_stop_reach_dispatch_while_the_forge_is_waiting() {
        use wiremock::{Mock, Request, ResponseTemplate, matchers::path};

        let (_data, mut state, thread_id) = replay_fixture().await;
        let (server, _dir, forge, repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let started = Arc::new(Notify::new());
        let reached = started.clone();
        Mock::given(path("/api/v3/repos/acme/widget/pulls/8"))
            .respond_with(move |_: &Request| {
                reached.notify_one();
                ResponseTemplate::new(404).set_delay(Duration::from_secs(20))
            })
            .mount(&server)
            .await;
        let (connection, mut rx) = replay_connection(&state, 4);
        let (tx, requests) = mpsc::channel(4);
        let task = tokio::spawn(ordered_lane(connection, requests, Arc::default()));
        let text = |id, body| {
            Message::Text(
                serde_json::to_string(&ClientFrame { id, body })
                    .unwrap()
                    .into(),
            )
        };
        tx.send((
            0,
            text(
                1,
                ClientRequest::ForgeGetPr {
                    account_id: Some("acct_pr".into()),
                    repo,
                    number: 8,
                },
            ),
        ))
        .await
        .unwrap();
        within("forge request", started.notified()).await;
        // An unattached stream must be refused by the terminal handler.
        // Seeing that refusal proves the input reached it.
        let mut key = BinaryFrame::new(BinaryKind::PtyInput, 123, 0);
        key.payload = b"x".to_vec();
        tx.send((1, Message::Binary(key.encode().into())))
            .await
            .unwrap();
        tx.send((
            2,
            text(
                2,
                ClientRequest::Interrupt {
                    thread_id,
                    turn_id: None,
                },
            ),
        ))
        .await
        .unwrap();
        drop(tx);
        let mut connection = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("dispatch held by forge")
            .unwrap();
        assert!(matches!(rx.recv().await, Some(Outbound::Text(_))));
        let Some(Outbound::Text(stop)) = rx.recv().await else {
            panic!("no Stop reply")
        };
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(&stop).unwrap(),
            ServerFrame::Response { id: 2, .. }
        ));
        connection.reads.cancel();
        drop(connection);
        assert!(within("cancelled forge read", rx.recv()).await.is_none());
    }

    #[tokio::test]
    async fn a_folder_read_and_download_see_the_file_just_created() {
        let (_data, state, _thread_id) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 4);
        let root = tempfile::tempdir().unwrap();
        let workspace = state
            .fs
            .allow_root(root.path())
            .unwrap()
            .display()
            .to_string();
        let host = rein_protocol::HostId::new("host_replay_test");
        let (gate, wait) = oneshot::channel();
        connection.reads.files = Some(wait);
        let save = ClientRequest::FsWrite {
            host: host.clone(),
            workspace: workspace.clone(),
            path: "added.txt".into(),
            content: "new".into(),
            revert: None,
            base_etag: None,
        };
        let download = ClientRequest::FsDownload {
            host: host.clone(),
            workspace: workspace.clone(),
            path: "added.txt".into(),
        };
        let list = ClientRequest::FsList {
            host,
            workspace,
            path: String::new(),
            listing_id: Some("fresh".into()),
        };
        for (id, body) in [(1, save), (2, list), (3, download)] {
            let request = serde_json::to_string(&ClientFrame { id, body }).unwrap();
            assert!(connection.handle_text(&request).await.is_none());
        }
        drop(gate);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let Some(Outbound::Reply { text, .. }) = within("reply", rx.recv()).await else {
                panic!("missing reply")
            };
            let ServerFrame::Response {
                id,
                result: Ok(body),
            } = serde_json::from_str(&text).unwrap()
            else {
                panic!("{text}")
            };
            seen.push(id);
            if id == 3 {
                assert!(matches!(body, ResponseBody::FsDownload { size: 3, .. }));
            }
            if id == 2 {
                let ResponseBody::FsListing { listing } = body else {
                    panic!("{text}")
                };
                assert!(
                    listing
                        .entries
                        .iter()
                        .any(|entry| entry.name == "added.txt")
                );
            }
        }
        assert_eq!(seen[0], 1);
        seen.sort();
        assert_eq!(seen, [1, 2, 3]);
    }

    #[tokio::test]
    async fn losing_control_stops_idle_screen_watches_and_discards_queued_stills() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let key = [74; 32];
        conn.origin = SessionOrigin::secure(key);
        for body in [
            ClientRequest::Devices {
                request: rein_protocol::DevicesRequest::Watch {
                    device_id: "phone".into(),
                },
            },
            ClientRequest::ServerBrowser {
                request: rein_protocol::ServerBrowserRequest::Watch { tab: "page".into() },
            },
        ] {
            let grant = |scope| {
                state
                    .devices
                    .insert_scoped("viewer", key, vec![scope])
                    .unwrap()
            };
            grant(body.required_scope());
            let permission = reads::Gate::new(&conn, &body).unwrap().stream_permission();
            let (ready, started) = oneshot::channel();
            let watch = tokio::spawn(while_authorized(permission, async move {
                let _ = ready.send(Outbound::Binary(vec![1]).for_watch());
                std::future::pending::<()>().await;
            }));
            let queued = started.await.unwrap();
            grant(rein_protocol::PairScope::View);
            tokio::time::timeout(Duration::from_secs(2), watch)
                .await
                .unwrap()
                .unwrap();
            let recording = RecordingSink::default();
            let (mut sink, _stream) = futures::StreamExt::split(recording.clone());
            write_outbound(&mut sink, queued, true, None).await.unwrap();
            assert!(recording.sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_guarded_broadcast_still_chunks_and_checks_each_fragment() {
        let recording = RecordingSink::default();
        let (mut sink, _stream) = futures::StreamExt::split(recording.clone());
        let sent = recording.sent.clone();
        let permission = Permission::new(move || {
            if sent.lock().unwrap().is_empty() {
                Ok(())
            } else {
                Err(ProtoError::plain(ProtoErrorCode::Forbidden, "removed"))
            }
        });
        let text = "x".repeat(WIRE_CHUNK_BYTES * 2);
        let fragments = chunked_frames(&text, WIRE_CHUNK_BYTES);
        assert!(fragments.len() >= 2);
        let message = Outbound::Text(text).guarded(Some(permission));
        write_outbound(&mut sink, message, true, None)
            .await
            .unwrap();
        assert_eq!(
            *recording.sent.lock().unwrap(),
            vec![Message::Text(fragments[0].clone().into())]
        );
    }

    #[tokio::test]
    async fn a_revoked_device_never_gets_an_answer_or_search_batch_already_queued() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, mut rx) = replay_connection(&state, 4);
        let request = ClientRequest::FsSearch {
            host: rein_protocol::HostId::new("host_replay_test"),
            workspace: "/somewhere".into(),
            query: "needle".into(),
            regex: false,
            case_sensitive: false,
            glob: None,
            max_results: None,
        };
        let key = [97; 32];
        state
            .devices
            .insert_scoped("queued", key, vec![request.required_scope()])
            .unwrap();
        conn.origin = SessionOrigin::secure(key);
        let gate = reads::Gate::new(&conn, &request).unwrap();
        gate.answer(1, "private".into()).await.unwrap();
        let (batches, input) = mpsc::channel(1);
        drop(batches);
        forward_search("private".into(), input, conn.tx.clone(), 0, Some(gate)).await;
        assert_eq!(rx.len(), 2);
        state.devices.remove_key(&key).1.unwrap();
        let recording = RecordingSink::default();
        let (mut sink, _stream) = futures::StreamExt::split(recording.clone());
        while let Ok(item) = rx.try_recv() {
            write_outbound(&mut sink, item, false, None).await.unwrap();
        }
        assert!(recording.sent.lock().unwrap().is_empty());
    }

    /// Let the mock forge end a local session at a specific request.
    /// Closing the last sender proves the dispatch task has finished.
    pub(crate) async fn disconnected_forge_write(
        forge: Arc<ForgeService>,
        body: ClientRequest,
        on_first_merge: impl FnOnce(watch::Sender<bool>),
    ) {
        let (_data, mut state, _) = replay_fixture().await;
        state.forge = forge;
        let (conn, mut rx) = replay_connection(&state, 4);
        on_first_merge(conn.reads.generation.clone());
        assert!(conn.after_saves(1, 1, body).is_none());
        drop(conn);
        assert!(
            rx.recv().await.is_none(),
            "the expired session received an answer"
        );
    }

    #[tokio::test]
    async fn a_pending_device_poll_leaves_account_lists_and_stop_free() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut conn, mut rx) = replay_connection(&state, 4);
        let poll = ClientRequest::ForgeDeviceFlowPoll {
            flow_id: "no-such-flow".into(),
        };
        let gate = reads::Gate::new(&conn, &poll).unwrap();
        let held = conn.reads.changes.arrive(&poll, &gate);
        for (id, body) in [(1, poll), (2, ClientRequest::ForgeListAccounts)] {
            let text = serde_json::to_string(&ClientFrame { id, body }).unwrap();
            assert!(within("dispatch", conn.handle_text(&text)).await.is_none());
        }
        let stop = ClientFrame {
            id: 3,
            body: ClientRequest::Interrupt {
                thread_id,
                turn_id: None,
            },
        };
        let text = serde_json::to_string(&stop).unwrap();
        assert!(within("Stop", conn.handle_text(&text)).await.is_some());
        let mut held = Some(held);
        for expected in [2, 1] {
            let Some(Outbound::Reply { text, .. }) = within("account reply", rx.recv()).await
            else {
                panic!("missing account reply")
            };
            let ServerFrame::Response { id, result } = serde_json::from_str(&text).unwrap() else {
                panic!("{text}")
            };
            assert_eq!(id, expected);
            assert_eq!(result.is_ok(), id == 2);
            if id == 2 {
                assert!(rx.try_recv().is_err());
                drop(held.take());
            }
        }
    }

    #[tokio::test]
    async fn a_pending_device_poll_only_holds_up_its_own_flow() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, mut rx) = replay_connection(&state, 4);
        let poll = |flow: &str| ClientRequest::ForgeDeviceFlowPoll {
            flow_id: flow.to_owned(),
        };
        let first = poll("first");
        let gate = reads::Gate::new(&conn, &first).unwrap();
        let held = conn.reads.changes.arrive(&first, &gate);
        for (id, body) in [(1, first), (2, poll("second"))] {
            let text = serde_json::to_string(&ClientFrame { id, body }).unwrap();
            assert!(within("dispatch", conn.handle_text(&text)).await.is_none());
        }
        let Some(Outbound::Reply { text, .. }) = within("independent poll", rx.recv()).await else {
            panic!("missing poll response")
        };
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(&text).unwrap(),
            ServerFrame::Response { id: 2, .. }
        ));
        assert!(rx.try_recv().is_err());
        drop(held);
        let Some(Outbound::Reply { text, .. }) = within("ordered poll", rx.recv()).await else {
            panic!("missing poll response")
        };
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(&text).unwrap(),
            ServerFrame::Response { id: 1, .. }
        ));
    }

    #[tokio::test]
    async fn stalled_forge_changes_leave_stop_free_and_recheck_accounts_before_dispatch() {
        let (_data, mut state, thread_id) = replay_fixture().await;
        let (server, _dir, forge, repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let (mut conn, mut rx) = replay_connection(&state, 8);
        let (_, slow_link) = conn.reads.order(reads::Kind::LinkChange);
        let requests = [
            ClientRequest::LinkPullRequest {
                thread_id: thread_id.clone(),
                account_id: None,
                repo: repo.clone(),
                number: 7,
            },
            ClientRequest::WatchPullRequest {
                thread_id: thread_id.clone(),
                repo: repo.clone(),
                number: 7,
            },
            ClientRequest::LinkIssue {
                thread_id: thread_id.clone(),
                account_id: None,
                scope: rein_protocol::IssueScope::Forge { repo: repo.clone() },
                issue_id: "5".into(),
            },
            ClientRequest::ForgeRerunChecks {
                account_id: None,
                repo: repo.clone(),
                number: 7,
                expected_head: Some("abcd".into()),
            },
            ClientRequest::ForgeHandPrToAgent {
                account_id: None,
                repo,
                number: 7,
                thread_id: Some(thread_id.clone()),
                target: None,
                review_thread_id: None,
            },
        ];
        let gate = reads::Gate::new(&conn, &requests[3]).unwrap();
        let slow_change = conn.reads.changes.arrive(&requests[3], &gate);
        let permission = gate.work_permission(&requests[3]).unwrap();
        permission.check().unwrap();
        let count = requests.len();
        for (i, body) in requests.into_iter().enumerate() {
            let text = serde_json::to_string(&ClientFrame { id: i as u64, body }).unwrap();
            assert!(within("dispatch", conn.handle_text(&text)).await.is_none());
        }
        let stop = ClientFrame {
            id: 10,
            body: ClientRequest::Interrupt {
                thread_id,
                turn_id: None,
            },
        };
        let text = serde_json::to_string(&stop).unwrap();
        assert!(within("Stop", conn.handle_text(&text)).await.is_some());
        assert!(rx.try_recv().is_err());
        let before = server.received_requests().await.unwrap().len();
        let remove = ClientFrame {
            id: 11,
            body: ClientRequest::ForgeRemoveAccount {
                account_id: "acct_pr".into(),
            },
        };
        let text = serde_json::to_string(&remove).unwrap();
        assert!(within("remove", conn.handle_text(&text)).await.is_none());
        let Some(Outbound::Reply { text, .. }) = within("removal first", rx.recv()).await else {
            panic!("missing removal reply")
        };
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(&text).unwrap(),
            ServerFrame::Response {
                id: 11,
                result: Ok(ResponseBody::Ack),
            }
        ));
        assert!(permission.check().is_err(), "the next write must fail");
        drop((slow_link, slow_change));
        for _ in 0..count {
            let Some(Outbound::Text(text)) = within("expired account", rx.recv()).await else {
                panic!("expected refusal")
            };
            assert!(matches!(
                serde_json::from_str::<ServerFrame>(&text).unwrap(),
                ServerFrame::Response { result: Err(_), .. }
            ));
        }
        assert_eq!(server.received_requests().await.unwrap().len(), before);
    }

    #[tokio::test]
    async fn losing_an_account_after_dispatch_never_invites_a_duplicate_write() {
        let (_data, mut state, _) = replay_fixture().await;
        let (_server, _dir, forge, repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let (conn, mut rx) = replay_connection(&state, 4);
        let request = ClientRequest::ForgeCommentIssue {
            account_id: None,
            repo,
            number: 7,
            body: "once".into(),
        };
        let gate = reads::Gate::new(&conn, &request).unwrap();
        gate.ready().await.unwrap();
        state.forge.remove_account("acct_pr").unwrap();
        for dispatched in [true, false] {
            assert!(
                gate.charged_reply(
                    1,
                    "private result".into(),
                    &conn.reads.replies,
                    dispatched,
                    false,
                )
                .await
                .is_none()
            );
            let Some(Outbound::Text(text)) = rx.recv().await else {
                panic!("missing answer")
            };
            assert!(!text.contains("private result"));
            let ServerFrame::Response { result: Err(e), .. } = serde_json::from_str(&text).unwrap()
            else {
                panic!("{text}")
            };
            assert_eq!(e.code == ProtoErrorCode::DeliveryUnclear, dispatched);
        }
    }

    #[tokio::test]
    async fn linked_reads_recheck_accounts_before_publishing() {
        let (_data, mut state, thread_id) = replay_fixture().await;
        let (_server, _dir, forge, _repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let (conn, _rx) = replay_connection(&state, 4);
        let gates = [
            ClientRequest::ListThreadPullRequests {
                thread_id: thread_id.clone(),
            },
            ClientRequest::ListThreadIssues { thread_id },
        ]
        .map(|request| reads::Gate::new(&conn, &request).unwrap());
        for gate in &gates {
            gate.ready().await.unwrap();
        }
        state.forge.remove_account("acct_pr").unwrap();
        for gate in &gates {
            assert!(gate.ready().await.is_err());
        }
    }

    #[tokio::test]
    async fn push_and_open_pr_keep_the_grant_but_lose_the_reply_on_disconnect() {
        let (_data, mut state, thread_id) = replay_fixture().await;
        let (_server, _dir, forge, repo) = crate::forge::tests::service_with_pr("abcd").await;
        state.forge = forge;
        let open = ClientRequest::ForgeOpenPr {
            thread_id: thread_id.clone(),
            repo: Some(repo),
            title: "Open".into(),
            body: String::new(),
            base: "main".into(),
            draft: false,
            long_push: true,
            expect: None,
        };
        for body in [
            ClientRequest::GitPush {
                thread_id,
                set_upstream: true,
                long_push: true,
                expect: None,
            },
            open.clone(),
        ] {
            let (mut conn, mut rx) = replay_connection(&state, 4);
            let key = [62; 32];
            state
                .devices
                .insert_scoped("publish", key, vec![body.required_scope()])
                .unwrap();
            conn.origin = SessionOrigin::secure(key);
            let gate = reads::Gate::new(&conn, &body).unwrap();
            gate.ready().await.unwrap();
            checked_task(gate.work_permission(&body), async {
                check_effect().unwrap();
                conn.reads.cancel();
                check_effect().unwrap();
                assert!(gate.permission().unwrap().check().is_err());
                assert!(gate.answer(1, "private".into()).await.is_err());
                assert!(rx.try_recv().is_err());
                state.devices.remove_key(&key).1.unwrap();
                assert!(check_effect().is_err());
            })
            .await;
        }
        let (mut conn, _rx) = replay_connection(&state, 4);
        let gate = reads::Gate::new(&conn, &open).unwrap();
        let work = gate.work_permission(&open).unwrap();
        conn.reads.cancel();
        work.check().unwrap();
        state.forge.remove_account("acct_pr").unwrap();
        assert!(work.check().is_err());
    }

    #[tokio::test]
    async fn a_recorded_start_survives_engine_replacement_but_not_grant_removal() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let body: ClientRequest = serde_json::from_value(json!({
            "type":"create_thread","host":"host_replay_test","harness":"codex",
            "workspace_path":"/work","prompt":"start","model":"model","attachments":[],
            "start_id":"recorded"
        }))
        .unwrap();
        let key = [61; 32];
        state
            .devices
            .insert_scoped("recorded", key, vec![body.required_scope()])
            .unwrap();
        conn.origin = SessionOrigin::secure(key);
        let gate = reads::Gate::new(&conn, &body).unwrap();
        let work = gate.work_permission(&body).unwrap();
        conn.reads.cancel();
        assert!(gate.check().is_err());
        assert!(gate.permission().unwrap().check().is_err());
        work.check().unwrap();
        state.devices.remove_key(&key).1.unwrap();
        assert!(work.check().is_err());
    }

    #[tokio::test]
    async fn old_thread_starts_also_wait_for_accepted_saves() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let body: ClientRequest = serde_json::from_value(json!({
            "type":"create_thread","host":"host_replay_test","harness":"codex",
            "workspace_path":"/work","prompt":"start","model":"model","attachments":[]
        }))
        .unwrap();
        assert!(reads::deferred(&body));
        let held = conn.reads.turn(true);
        let gate = reads::Gate::new(&conn, &body).unwrap();
        let wait = conn.reads.after_saves(1, 1, &body, &gate).unwrap();
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut wait)
                .await
                .is_err()
        );
        drop(held);
        drop(wait.await);
    }

    #[tokio::test]
    async fn a_deferred_answer_charges_its_bytes_until_the_writer_drops_it() {
        let (_data, state, _) = replay_fixture().await;
        let (conn, mut rx) = replay_connection(&state, 4);
        let replies = conn.reads.replies.clone();
        let capacity = replies.available_permits();
        assert!(
            conn.after_saves(1, 1, ClientRequest::ListWorktrees)
                .is_none()
        );
        let reply = rx.recv().await.unwrap();
        let Outbound::Reply { text, .. } = &reply else {
            panic!("expected a charged reply")
        };
        assert_eq!(replies.available_permits(), capacity - text.len());
        drop(reply);
        let _all = replies.acquire_many(capacity as u32).await.unwrap();
    }

    #[tokio::test]
    async fn deferred_actions_hold_capacity_after_the_last_save() {
        let (_data, state, _) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let request = ClientRequest::ListWorktrees;
        let gate = reads::Gate::new(&conn, &request).unwrap();
        let save = conn.reads.turn(true);
        let first = conn.reads.after_saves(1, 1, &request, &gate).unwrap();
        drop(save);
        let mut jobs = vec![first.await];
        for id in 2..=32 {
            jobs.push(
                conn.reads
                    .after_saves(id, 1, &request, &gate)
                    .unwrap()
                    .await,
            );
        }
        assert!(conn.reads.after_saves(33, 1, &request, &gate).is_err());
        jobs.pop();
        assert!(conn.reads.after_saves(34, 1, &request, &gate).is_ok());
        drop(jobs);
        assert!(
            conn.reads
                .after_saves(35, usize::MAX, &request, &gate)
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_stream_task_rechecks_the_caller_before_it_starts() {
        let (started, waiting) = oneshot::channel();
        let grant =
            Permission::new(|| Err(ProtoError::plain(ProtoErrorCode::Forbidden, "revoked")));
        checked_task(Some(grant), async {
            spawn_checked(async move {
                let _ = started.send(());
            });
        })
        .await;
        assert!(waiting.await.is_err());
    }

    #[tokio::test]
    async fn a_blocking_writer_loses_permission_after_it_has_been_dispatched() {
        let (root, state, _) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let key = [81; 32];
        let mut settings = state.worktree_settings.get();
        let before = settings.branch_prefix.clone();
        settings.branch_prefix = "revoked/".into();
        let body = ClientRequest::SetWorktreeSettings {
            settings: settings.clone(),
        };
        state
            .devices
            .insert_scoped("revoked", key, vec![body.required_scope()])
            .unwrap();
        conn.origin = SessionOrigin::secure(key);
        let gate = reads::Gate::new(&conn, &body).unwrap();
        gate.ready().await.unwrap();
        let workspace = state
            .fs
            .allow_root(root.path())
            .unwrap()
            .display()
            .to_string();
        let worker = checked_task(gate.permission(), async {
            let fs = state.fs.clone();
            checked_worker(move || {
                fs.write_checked(&workspace, "revoked.txt", "private", None, None, None)
            })
        })
        .await;
        state.devices.remove_key(&key).1.unwrap();
        assert!(matches!(
            tokio::task::spawn_blocking(worker).await.unwrap(),
            Err(FsError::Forbidden(_))
        ));
        assert!(!root.path().join("revoked.txt").exists());
        let saved = checked_task(gate.permission(), async {
            state
                .worktree_settings
                .set_in_order(state.worktree_settings.ticket(), settings)
        })
        .await;
        assert!(saved.is_err());
        assert_eq!(state.worktree_settings.get().branch_prefix, before);
    }

    #[tokio::test]
    async fn a_write_that_never_passed_the_save_queue_is_cancelled_with_the_session() {
        let (_data, state, _) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 4);
        let mut settings = state.worktree_settings.get();
        let before = settings.branch_prefix.clone();
        settings.branch_prefix = "unstarted/".into();
        let held = connection.reads.turn(true);
        assert!(
            connection
                .after_saves(1, 1, ClientRequest::SetWorktreeSettings { settings })
                .is_none()
        );
        // The reader sees the close while the lane still owns connection.
        let session = connection.reads.generation.clone();
        session.send_replace(true);
        drop(held);
        // A frame already in the lane must not revive admission, even
        // if an engine replacement is processed during the drain.
        connection.reads.cancel();
        let body = ClientRequest::SetWorktreeSettings {
            settings: state.worktree_settings.get(),
        };
        assert!(reads::Gate::new(&connection, &body).is_err());
        drop(connection);
        assert!(rx.recv().await.is_none());
        assert_eq!(state.worktree_settings.get().branch_prefix, before);
    }

    #[tokio::test]
    async fn a_worktree_request_waiting_on_save_loses_its_device_rights() {
        let (_data, state, _) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 4);
        let key = [78u8; 32];
        let mut settings = state.worktree_settings.get();
        let before = settings.branch_prefix.clone();
        settings.branch_prefix = "must-not-apply/".into();
        let body = ClientRequest::SetWorktreeSettings { settings };
        state
            .devices
            .insert_scoped("dev_wait", key, vec![body.required_scope()])
            .unwrap();
        connection.origin = SessionOrigin::secure(key);
        let held = connection.reads.turn(true);
        let request = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
        assert!(connection.handle_text(&request).await.is_none());
        state.devices.remove_key(&key).1.unwrap();
        drop(held);
        let Some(Outbound::Text(text)) = rx.recv().await else {
            panic!("missing refusal")
        };
        assert_eq!(state.worktree_settings.get().branch_prefix, before);
        assert!(
            matches!(serde_json::from_str::<ServerFrame>(&text).unwrap(),ServerFrame::Response{result:Err(error),..} if error.code==ProtoErrorCode::Forbidden),
            "{text}"
        );
    }

    #[tokio::test]
    async fn git_and_search_wait_for_an_accepted_save_without_holding_the_socket() {
        let (root, state, thread_id) = replay_fixture().await;
        let workspace = state
            .fs
            .allow_root(root.path())
            .unwrap()
            .display()
            .to_string();
        let (mut connection, mut rx) = replay_connection(&state, 8);
        let host = rein_protocol::HostId::new("host_replay_test");
        let (gate, wait) = oneshot::channel();
        connection.reads.files = Some(wait);
        let save = ClientRequest::FsWrite {
            host: host.clone(),
            workspace: workspace.clone(),
            path: "a.txt".into(),
            content: "needle".into(),
            base_etag: None,
            revert: None,
        };
        let search = ClientRequest::FsSearch {
            host,
            workspace,
            query: "needle".into(),
            case_sensitive: true,
            regex: false,
            glob: None,
            max_results: None,
        };
        let git = ClientRequest::GitStatus {
            thread_id,
            updates: false,
        };
        for (id, body) in [(1, save), (2, search), (3, git)] {
            let request = serde_json::to_string(&ClientFrame { id, body }).unwrap();
            assert!(connection.handle_text(&request).await.is_none());
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
                .await
                .is_err()
        );
        drop(gate);
        let mut found = false;
        let mut git = false;
        while !found || !git {
            let text = match within("save and dependent replies", rx.recv()).await {
                Some(Outbound::Text(text) | Outbound::Reply { text, .. }) => text,
                _ => panic!("response expected"),
            };
            match serde_json::from_str::<ServerFrame>(&text).unwrap() {
                ServerFrame::Response { id: 3, .. } => git = true,
                ServerFrame::Event {
                    event: Event::FsSearchBatch { results, .. },
                    ..
                } => found |= !results.is_empty(),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn import_scan_and_start_leave_the_connection_free_and_recheck_the_grant() {
        let (data, state, _) = replay_fixture().await;
        let root = std::fs::canonicalize(data.path()).unwrap();
        let dir = root.join("claude/projects/app");
        std::fs::create_dir_all(&dir).unwrap();
        let prompt = serde_json::json!({"type":"user","cwd":root,"sessionId":"s","message":{"content":"Hello"}});
        std::fs::write(dir.join("s.jsonl"), format!("{prompt}\n")).unwrap();
        let host = state.hosts.local_id().clone();
        let viewer = [53; 32];
        state
            .devices
            .insert_scoped(
                "import-client",
                viewer,
                vec![PairScope::View, PairScope::Approve],
            )
            .unwrap();
        let (mut conn, mut rx) = replay_connection(&state, 1);
        conn.origin = SessionOrigin::secure(viewer);
        let mut events = state.import.subscribe();
        // Neither reply can enter the queue until the grant is gone.
        let held = conn.tx.clone().reserve_owned().await.unwrap();
        for (id, body) in [
            (1, ClientRequest::ScanSessionImports { host: host.clone() }),
            (
                2,
                ClientRequest::ImportSessions {
                    host: host.clone(),
                    projects: vec![format!("path:{}", root.display())],
                    submission_id: None,
                },
            ),
        ] {
            let request = serde_json::to_string(&ClientFrame { id, body }).unwrap();
            assert!(conn.handle_text(&request).await.is_none());
        }
        let status = ClientFrame {
            id: 3,
            body: ClientRequest::SessionImportStatus { host },
        };
        assert!(
            conn.handle_text(&serde_json::to_string(&status).unwrap())
                .await
                .is_some()
        );
        within("the accepted import", events.recv()).await.unwrap();
        state.devices.remove("import-client").1.unwrap();
        drop(held);
        for _ in 0..2 {
            let Some(Outbound::Text(text)) = within("refused import reply", rx.recv()).await else {
                panic!("expected a grant refusal");
            };
            assert!(
                matches!(
                    serde_json::from_str::<ServerFrame>(&text).unwrap(),
                    ServerFrame::Response {
                        result: Err(ProtoError {
                            code: ProtoErrorCode::Forbidden,
                            ..
                        }),
                        ..
                    }
                ),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn listing_mcp_tools_uses_the_bounded_read_queue_while_stop_stays_inline() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 2);
        let tools = ClientFrame {
            id: 1,
            body: ClientRequest::Mcp {
                request: rein_protocol::McpRequest::ListTools {
                    name: "unknown".into(),
                },
            },
        };
        assert!(
            connection
                .handle_text(&serde_json::to_string(&tools).unwrap())
                .await
                .is_none()
        );
        let stop = ClientFrame {
            id: 2,
            body: ClientRequest::Interrupt {
                thread_id,
                turn_id: None,
            },
        };
        assert!(
            connection
                .handle_text(&serde_json::to_string(&stop).unwrap())
                .await
                .is_some()
        );
        assert!(matches!(
            within("tools", rx.recv()).await,
            Some(Outbound::Reply { .. })
        ));
    }

    #[tokio::test]
    async fn a_full_read_queue_refuses_more_work_without_holding_stop() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 4);
        let (gate, wait) = watch::channel(());
        connection.reads.pages = Some(wait);
        for id in 1..=33 {
            let frame = ClientFrame {
                id,
                body: ClientRequest::GetThread {
                    thread_id: thread_id.clone(),
                    since_seq: 0,
                    skip_summaries: false,
                    tail_turns: Some(1),
                    before_seq: Some(10),
                },
            };
            let result = connection
                .handle_text(&serde_json::to_string(&frame).unwrap())
                .await;
            if id == 33 {
                let frame: ServerFrame = serde_json::from_str(&result.unwrap()).unwrap();
                assert!(matches!(
                    frame,
                    ServerFrame::Response {
                        id: 33,
                        result: Err(ProtoError {
                            code: ProtoErrorCode::RateLimited,
                            ..
                        })
                    }
                ));
            } else {
                assert!(result.is_none());
            }
        }
        let stop = ClientFrame {
            id: 34,
            body: ClientRequest::Interrupt {
                thread_id,
                turn_id: None,
            },
        };
        let text = serde_json::to_string(&stop).unwrap();
        assert!(
            within("Stop", connection.handle_text(&text))
                .await
                .is_some()
        );
        connection.reads.cancel();
        drop(connection);
        assert!(within("no obsolete answers", rx.recv()).await.is_none());
        drop(gate);
    }

    #[tokio::test]
    async fn a_commit_or_a_push_from_a_previous_session_refreshes_the_same_viewer() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut conn, _rx) = replay_connection(&state, 4);
        let commit = ClientRequest::GitCommit {
            thread_id: thread_id.clone(),
            message: "done".into(),
            include_unstaged: false,
            paths: None,
            whole: None,
            expect: None,
        };
        let push = ClientRequest::GitPush {
            thread_id,
            set_upstream: true,
            long_push: true,
            expect: None,
        };
        let viewer = conn.viewer_id;
        let gate = reads::Gate::new(&conn, &commit).unwrap();
        assert_eq!(
            reads::GitNotice::for_request(&commit).source(viewer, &gate, false),
            u64::MAX
        );
        let gate = reads::Gate::new(&conn, &push).unwrap();
        assert_eq!(
            reads::GitNotice::for_request(&push).source(viewer, &gate, false),
            viewer
        );
        let pending = reads::GitNotice::for_request(&push);
        conn.reads.cancel();
        assert_eq!(pending.source(viewer, &gate, false), u64::MAX);
    }

    #[tokio::test]
    async fn only_an_opted_in_viewer_hears_about_another_viewers_git_change() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 4);
        let path = state
            .manager
            .thread_meta(&thread_id)
            .await
            .unwrap()
            .workspace_path;
        let request = ClientRequest::GitStatus {
            thread_id: thread_id.clone(),
            updates: true,
        };
        let key = [79u8; 32];
        state
            .devices
            .insert_scoped("git_view", key, vec![request.required_scope()])
            .unwrap();
        connection.origin = SessionOrigin::secure(key);
        let task = handlers::git_actions::spawn(&connection);
        let tx = connection.replies();
        connection
            .git_view
            .arrive(&state.fs, Some(path.clone()), &request, &tx)
            .await;
        let other = connection.viewer_id + 1;
        state
            .fs
            .git_changes
            .send((other, "elsewhere".into()))
            .unwrap();
        state
            .fs
            .git_changes
            .send((connection.viewer_id, path.clone()))
            .unwrap();
        state.fs.git_changes.send((other, path.clone())).unwrap();
        let Some(Outbound::Reply { text, .. }) = within("git invalidation", rx.recv()).await else {
            panic!("no hint")
        };
        assert_eq!(
            serde_json::from_str::<ServerFrame>(&text).unwrap(),
            ServerFrame::GitStatusChanged {
                workspace: path.clone()
            }
        );

        // Hold the lookup until the notification has been dequeued and
        // the device loses access. A second event fences the first.
        let held = state.manager.hold_thread_record(&thread_id).await.unwrap();
        let changes = &state.fs.git_changes;
        let drained = || async {
            while !changes.is_empty() {
                tokio::task::yield_now().await;
            }
        };
        changes.send((other, path)).unwrap();
        within("started Git lookup", drained()).await;
        state.devices.remove_key(&key).1.unwrap();
        drop(held);
        changes.send((other, "elsewhere".into())).unwrap();
        within("finished Git lookup", drained()).await;
        assert!(rx.try_recv().is_err());
        task.abort();
    }

    /// A workspace watcher runs only while a connection watches it: the
    /// last FsUnwatch or a closed connection stops it (ADR-123).
    #[tokio::test]
    async fn a_workspace_watcher_stops_with_its_last_watching_connection() {
        let (data, state, _thread_id) = replay_fixture().await;
        let workspace = state
            .fs
            .allow_root(data.path())
            .expect("allow the workspace")
            .display()
            .to_string();
        let frame = |id: u64, body: ClientRequest| {
            serde_json::to_string(&ClientFrame { id, body }).expect("frame")
        };
        let watch = || ClientRequest::FsWatch {
            host: rein_protocol::HostId::new("host_replay_test"),
            workspace: workspace.clone(),
            paths: Vec::new(),
            batch: false,
        };
        let roots_become = |want: usize| {
            let state = state.clone();
            async move {
                for _ in 0..200 {
                    if state.fs.watched_roots() == want {
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                false
            }
        };

        let (mut first, mut first_rx) = replay_connection(&state, 64);
        let (mut second, mut second_rx) = replay_connection(&state, 64);
        // Registration returns to the ordered lane before the answer.
        for id in [1, 2] {
            assert!(first.handle_frame(&frame(id, watch())).await.is_none());
            watching("first watch", &mut first_rx).await;
        }
        assert!(second.handle_frame(&frame(3, watch())).await.is_none());
        watching("second watch", &mut second_rx).await;
        assert_eq!(state.fs.watched_roots(), 1, "one watcher for the root");

        first
            .handle_frame(&frame(
                4,
                ClientRequest::FsUnwatch {
                    workspace: workspace.clone(),
                },
            ))
            .await
            .expect("an answer");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            state.fs.watched_roots(),
            1,
            "the other connection still watches"
        );

        // The socket closes without an FsUnwatch.
        second.stop_watches();
        assert!(roots_become(0).await, "the watcher outlived every watch");
    }

    #[tokio::test]
    async fn removing_files_stops_an_idle_workspace_watch() {
        let (data, state, _) = replay_fixture().await;
        let workspace = state
            .fs
            .allow_root(data.path())
            .unwrap()
            .display()
            .to_string();
        let (mut conn, mut rx) = replay_connection(&state, 4);
        let key = [59; 32];
        let body = ClientRequest::FsWatch {
            host: rein_protocol::HostId::new("host_replay_test"),
            workspace: workspace.clone(),
            paths: Vec::new(),
            batch: false,
        };
        state
            .devices
            .insert_scoped("watch", key, vec![body.required_scope()])
            .unwrap();
        conn.origin = SessionOrigin::secure(key);
        let frame = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
        assert!(conn.handle_frame(&frame).await.is_none());
        assert!(
            matches!(within("watch",rx.recv()).await, Some(Outbound::Reply{text,..}) if text.contains("fs_watching"))
        );
        state
            .devices
            .insert_scoped("watch", key, vec![rein_protocol::PairScope::View])
            .unwrap();
        within(
            "watch shutdown",
            conn.watches.get_mut(&workspace).unwrap().closed(),
        )
        .await;
        assert_eq!(state.fs.watched_roots(), 0);
    }

    /// A watch that asks for batches gets `fs_changed_batch` events with each
    /// path once, never one frame per change (ADR-209).
    #[tokio::test]
    async fn a_batched_watch_sends_each_changed_path_once_per_event() {
        let (data, state, _thread_id) = replay_fixture().await;
        let root = data.path().join("batched");
        std::fs::create_dir_all(&root).expect("workspace");
        let workspace = state
            .fs
            .allow_root(&root)
            .expect("allow the workspace")
            .display()
            .to_string();
        let (mut connection, mut rx) = replay_connection(&state, 256);
        let watch = serde_json::to_string(&ClientFrame {
            id: 1,
            body: ClientRequest::FsWatch {
                host: rein_protocol::HostId::new("host_replay_test"),
                workspace: workspace.clone(),
                paths: Vec::new(),
                batch: true,
            },
        })
        .expect("frame");
        assert!(connection.handle_frame(&watch).await.is_none());
        watching("batch watch", &mut rx).await;

        let mut seen = std::collections::HashSet::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !(seen.contains("a.txt") && seen.contains("b.txt")) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "no batch for a.txt and b.txt"
            );
            for round in 0..5 {
                std::fs::write(root.join("a.txt"), format!("{round}")).expect("write");
            }
            std::fs::write(root.join("b.txt"), "b").expect("write");
            let Ok(Some(Outbound::Text(text))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await
            else {
                continue;
            };
            let frame: ServerFrame = serde_json::from_str(&text).expect("a server frame");
            let ServerFrame::Event { event, .. } = frame else {
                continue;
            };
            match event {
                Event::FsChangedBatch { changes, .. } => {
                    let paths: std::collections::HashSet<_> =
                        changes.iter().map(|change| change.path.clone()).collect();
                    assert_eq!(paths.len(), changes.len(), "each path once: {changes:?}");
                    seen.extend(paths);
                }
                Event::FsChanged { .. } => panic!("a batched watch got a single change"),
                _ => {}
            }
        }
        connection.stop_watches();
    }

    /// `FsSearchCancel` ends the search's forwarding task, which stops its
    /// walk; a closed connection ends the rest (ADR-209).
    #[tokio::test]
    async fn a_search_can_be_cancelled_and_ends_with_its_connection() {
        let (data, state, _thread_id) = replay_fixture().await;
        let root = data.path().join("searched");
        std::fs::create_dir_all(&root).expect("workspace");
        std::fs::write(root.join("a.txt"), "needle\n").expect("file");
        let workspace = state
            .fs
            .allow_root(&root)
            .expect("allow the workspace")
            .display()
            .to_string();
        // A queue of one: the forwarder blocks, so the search stays live.
        let (mut connection, mut rx) = replay_connection(&state, 1);
        let frame = |id: u64, body: ClientRequest| {
            serde_json::to_string(&ClientFrame { id, body }).expect("frame")
        };
        let search = |id: u64| {
            frame(
                id,
                ClientRequest::FsSearch {
                    host: rein_protocol::HostId::new("host_replay_test"),
                    workspace: workspace.clone(),
                    query: "needle".into(),
                    regex: false,
                    case_sensitive: true,
                    glob: None,
                    max_results: None,
                },
            )
        };
        assert!(connection.handle_frame(&search(1)).await.is_none());
        let Some(Outbound::Text(answer)) = within("search admitted", rx.recv()).await else {
            panic!("no search reply")
        };
        let ServerFrame::Response { result, .. } = serde_json::from_str(&answer).expect("frame")
        else {
            panic!("not a response: {answer}");
        };
        let Ok(ResponseBody::FsSearchStarted { search_id }) = result else {
            panic!("search did not start: {answer}");
        };
        assert!(connection.searches.contains_key(&search_id));
        let answer = connection
            .handle_frame(&frame(
                2,
                ClientRequest::FsSearchCancel {
                    search_id: search_id.clone(),
                },
            ))
            .await
            .expect("answer");
        assert!(answer.contains("\"ack\""), "{answer}");
        assert!(!connection.searches.contains_key(&search_id));
        // An unknown id is not an error.
        let answer = connection
            .handle_frame(&frame(
                3,
                ClientRequest::FsSearchCancel {
                    search_id: "search-unknown".into(),
                },
            ))
            .await
            .expect("answer");
        assert!(answer.contains("\"ack\""), "{answer}");

        assert!(connection.handle_frame(&search(4)).await.is_none());
        assert_eq!(connection.searches.len(), 1);
        connection.stop_watches();
        assert!(
            connection.searches.is_empty(),
            "the close ends live searches"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_sparse_search_flushes_before_the_walk_stalls() {
        let (batches, rx) = mpsc::channel(4);
        let (tx, mut out) = mpsc::channel(4);
        let batch = |count| rein_protocol::FsSearchBatch {
            search_id: "rare".into(),
            results: vec![
                rein_protocol::FsSearchMatch {
                    path: "a".into(),
                    line_number: 1,
                    column: 1,
                    preview: "needle".into(),
                };
                count
            ],
            done: false,
            truncated: false,
        };
        batches.send(batch(1)).await.unwrap();
        batches.send(batch(2)).await.unwrap();
        let walk = tokio::spawn(forward_search("rare".into(), rx, tx, 0, None));
        let started = tokio::time::Instant::now();
        let Some(Outbound::Text(text)) = out.recv().await else {
            panic!("no results");
        };
        assert!((1000..1100).contains(&started.elapsed().as_millis()));
        let ServerFrame::Event {
            event: Event::FsSearchBatch { results, done, .. },
            ..
        } = serde_json::from_str(&text).unwrap()
        else {
            panic!("no search batch");
        };
        assert_eq!(results.len(), 3);
        assert!(!done);
        drop(batches);
        walk.await.unwrap();
    }

    /// A search whose worker died sends no last batch; the client still hears
    /// that it is over, after the results already found.
    #[tokio::test]
    async fn a_search_that_ends_without_a_last_batch_still_ends_for_the_client() {
        let (batches, rx) = mpsc::channel(4);
        let (tx, mut out) = mpsc::channel(4);
        batches
            .send(rein_protocol::FsSearchBatch {
                search_id: "search-7".into(),
                results: Vec::new(),
                done: false,
                truncated: false,
            })
            .await
            .expect("a batch");
        drop(batches);
        forward_search("search-7".into(), rx, tx, 0, None).await;
        let mut ends = Vec::new();
        while let Some(Outbound::Text(text)) = out.recv().await {
            let frame: ServerFrame = serde_json::from_str(&text).expect("a server frame");
            let ServerFrame::Event {
                event:
                    Event::FsSearchBatch {
                        search_id, done, ..
                    },
                ..
            } = frame
            else {
                panic!("not a search batch: {text}");
            };
            assert_eq!(search_id, "search-7");
            ends.push(done);
        }
        assert_eq!(ends, vec![false, true]);
    }

    /// `FsDownload` answers with the size, then sends every byte in order; a
    /// file it will not send is an error and no stream (ADR-256).
    #[tokio::test]
    async fn a_file_past_one_frame_downloads_whole() {
        let (data, state, _thread_id) = replay_fixture().await;
        let root = data.path().join("downloads");
        std::fs::create_dir_all(&root).expect("workspace");
        let bytes: Vec<u8> = (0..5 * 1024 * 1024 + 7_u32)
            .map(|value| (value % 251) as u8)
            .collect();
        std::fs::write(root.join("film.bin"), &bytes).expect("file");
        std::fs::write(root.join("empty.txt"), "").expect("file");
        let workspace = state
            .fs
            .allow_root(&root)
            .expect("allow the workspace")
            .display()
            .to_string();
        let (mut connection, mut out) = replay_connection(&state, 256);
        let request = |id: u64, path: &str| {
            serde_json::to_string(&ClientFrame {
                id,
                body: ClientRequest::FsDownload {
                    host: rein_protocol::HostId::new("host_replay_test"),
                    workspace: workspace.clone(),
                    path: path.into(),
                },
            })
            .expect("frame")
        };
        async fn answer(out: &mut mpsc::Receiver<Outbound>) -> Result<ResponseBody, ProtoError> {
            let text = match out.recv().await {
                Some(Outbound::Text(text)) => text,
                Some(Outbound::Reply {
                    text,
                    written: Some(written),
                    ..
                }) => {
                    // The task of an empty file may have nothing left to do.
                    let _ = written.send(());
                    text
                }
                other => panic!("no answer: {other:?}"),
            };
            match serde_json::from_str(&text).expect("a server frame") {
                ServerFrame::Response { result, .. } => result,
                other => panic!("not a response: {other:?}"),
            }
        }

        let deferred = connection.handle_frame(&request(1, "film.bin")).await;
        assert!(deferred.is_none(), "it answers from its own task");
        let Ok(ResponseBody::FsDownload {
            name,
            size,
            stream_id,
        }) = answer(&mut out).await
        else {
            panic!("the download did not start");
        };
        assert_eq!((name.as_str(), size), ("film.bin", bytes.len() as u64));
        let mut read = Vec::new();
        let mut next = 0;
        while read.len() < bytes.len() {
            let Some(Outbound::Binary(frame)) = out.recv().await else {
                panic!("the stream ended early");
            };
            let frame = BinaryFrame::decode(&frame).expect("a binary frame");
            assert_eq!(frame.kind, BinaryKind::BlobChunk);
            assert_eq!((frame.stream_id, frame.seq), (stream_id, next));
            next += 1;
            read.extend(frame.payload);
        }
        assert!(read == bytes, "the bytes arrive as they are on disk");

        connection.handle_frame(&request(2, "empty.txt")).await;
        assert!(matches!(
            answer(&mut out).await,
            Ok(ResponseBody::FsDownload { size: 0, .. })
        ));
        // The next message is the next answer: an empty file sends no chunk.
        connection.handle_frame(&request(3, "../host.db")).await;
        let error = answer(&mut out).await.expect_err("outside the workspace");
        assert_eq!(error.code, ProtoErrorCode::Forbidden);
    }

    /// A client that reads nothing keeps its downloads open; one connection
    /// gets only so many, and a finished one makes room (ADR-256).
    #[tokio::test]
    async fn a_connection_downloads_only_so_many_files_at_a_time() {
        let (data, state, _thread_id) = replay_fixture().await;
        let root = data.path().join("downloads");
        std::fs::create_dir_all(&root).expect("workspace");
        std::fs::write(root.join("film.bin"), vec![7_u8; FILE_CHUNK_BYTES * 4]).expect("file");
        let workspace = state
            .fs
            .allow_root(&root)
            .expect("allow the workspace")
            .display()
            .to_string();
        // Room for one frame: every download waits for the client.
        let (mut connection, mut out) = replay_connection(&state, 1);
        let request = |id: u64| {
            serde_json::to_string(&ClientFrame {
                id,
                body: ClientRequest::FsDownload {
                    host: rein_protocol::HostId::new("host_replay_test"),
                    workspace: workspace.clone(),
                    path: "film.bin".into(),
                },
            })
            .expect("frame")
        };
        for id in 0..MAX_DOWNLOADS as u64 {
            assert!(connection.handle_frame(&request(id)).await.is_none());
        }
        let refused = connection
            .handle_frame(&request(90))
            .await
            .expect("refused at once");
        let ServerFrame::Response {
            result: Err(error), ..
        } = serde_json::from_str(&refused).expect("a server frame")
        else {
            panic!("one too many was accepted: {refused}");
        };
        assert_eq!(error.code, ProtoErrorCode::RateLimited);

        // Read until every download is through, then ask again.
        while !connection.downloads.is_empty() {
            tokio::select! {
                message = out.recv() => {
                    if let Some(Outbound::Reply {
                        written: Some(written),
                        ..
                    }) = message
                    {
                        written.send(()).expect("the bytes wait for this");
                    }
                }
                _ = connection.downloads.join_next() => {}
            }
        }
        assert!(connection.handle_frame(&request(91)).await.is_none());
    }

    /// Commits `bytes` as an attachment of this computer.
    async fn stored_blob(state: &AppState, bytes: &[u8]) -> rein_protocol::AttachmentId {
        let upload = state
            .blobs
            .begin_upload(UploadOwner::Local, "photo.bin", bytes.len() as u64, None)
            .expect("begin");
        for (seq, chunk) in bytes.chunks(upload.chunk_size as usize).enumerate() {
            state
                .blobs
                .append_chunk(UploadOwner::Local, upload.stream_id, seq as u64, chunk)
                .expect("append");
        }
        let digest = blake3::hash(bytes).to_hex().to_string();
        state
            .blobs
            .commit_upload(UploadOwner::Local, &upload.upload_id, &digest)
            .await
            .expect("commit")
            .id
    }

    fn get_blob(id: u64, blob: &rein_protocol::AttachmentId, offset: u64) -> String {
        serde_json::to_string(&ClientFrame {
            id,
            body: ClientRequest::GetBlob {
                id: blob.clone(),
                range: Some(rein_protocol::BlobRange {
                    offset,
                    length: None,
                }),
                thumbnail: false,
            },
        })
        .expect("frame")
    }

    /// The next message on the main queue, which must be a blob's reply.
    async fn blob_reply(
        main: &mut mpsc::Receiver<Outbound>,
    ) -> (rein_protocol::BlobDownload, oneshot::Sender<()>) {
        let next = within("a blob reply", main.recv()).await;
        let Some(Outbound::Reply {
            text,
            written: Some(written),
            ..
        }) = next
        else {
            panic!("not a blob reply: {next:?}");
        };
        let ServerFrame::Response {
            result: Ok(ResponseBody::Blob { download }),
            ..
        } = serde_json::from_str(&text).expect("a server frame")
        else {
            panic!("not a blob: {text}");
        };
        (download, written)
    }

    /// A large image never fills the queue live events overflow on: only its
    /// reply goes there, and its bytes wait for that reply to be written.
    #[tokio::test]
    async fn a_blob_goes_out_behind_live_output_and_after_its_reply() {
        let (_data, state, _thread_id) = replay_fixture().await;
        let bytes: Vec<u8> = (0..3 * 1024 * 1024 + 7_u32)
            .map(|value| (value % 251) as u8)
            .collect();
        let blob = stored_blob(&state, &bytes).await;
        let (mut connection, mut main) = replay_connection(&state, 4);
        let (queue, mut pieces) = mpsc::channel(2);
        connection.page_queue = DownloadQueue::Plain(queue);

        let answered = connection.handle_frame(&get_blob(1, &blob, 1_000)).await;
        assert!(answered.is_none(), "it answers on the queue itself");
        // The client has read nothing, and the lane still serves requests.
        let ping = serde_json::to_string(&ClientFrame {
            id: 2,
            body: ClientRequest::Ping,
        })
        .expect("frame");
        assert!(connection.handle_frame(&ping).await.is_some());

        let (download, written) = blob_reply(&mut main).await;
        assert_eq!(download.offset, 1_000);
        assert_eq!(download.size, bytes.len() as u64 - 1_000);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(pieces.try_recv().is_err(), "bytes overtook their reply");
        written.send(()).expect("the bytes wait for this");

        let mut read = Vec::new();
        let mut next = 0;
        while read.len() < download.size as usize {
            let Some(Outbound::Binary(frame)) = within("a piece", pieces.recv()).await else {
                panic!("the stream ended early");
            };
            assert!(frame.len() <= rein_transport::MAX_FRAGMENT_BYTES);
            let frame = BinaryFrame::decode(&frame).expect("a binary frame");
            assert_eq!(frame.kind, BinaryKind::BlobChunk);
            assert_eq!((frame.stream_id, frame.seq), (download.stream_id, next));
            assert!(frame.payload.len() <= FILE_CHUNK_BYTES);
            next += 1;
            read.extend(frame.payload);
        }
        assert!(read == bytes[1_000..], "exactly the asked-for bytes");
        assert!(main.try_recv().is_err(), "no byte used the main queue");
    }

    /// A chat full of images asks for all of them at once: the ones past the
    /// limit wait instead of being refused, and a close ends them all.
    #[tokio::test]
    async fn blobs_past_the_limit_wait_their_turn_and_end_with_the_connection() {
        let (_data, state, _thread_id) = replay_fixture().await;
        let blob = stored_blob(&state, "x".repeat(FILE_CHUNK_BYTES * 2).as_bytes()).await;
        let (mut connection, mut main) = replay_connection(&state, 4);
        let (queue, mut pieces) = mpsc::channel(1);
        connection.page_queue = DownloadQueue::Plain(queue);
        let asked = MAX_BLOB_SENDS + 4;
        for id in 0..asked as u64 {
            assert!(
                connection
                    .handle_frame(&get_blob(id, &blob, 0))
                    .await
                    .is_none()
            );
            let (_, written) = blob_reply(&mut main).await;
            written.send(()).expect("the bytes wait for this");
        }
        let mut open = std::collections::HashSet::new();
        for _ in 0..asked * 2 {
            let Some(Outbound::Binary(frame)) = within("a piece", pieces.recv()).await else {
                panic!("a stream ended early");
            };
            let frame = BinaryFrame::decode(&frame).expect("a binary frame");
            if frame.seq == 0 {
                open.insert(frame.stream_id);
                assert!(open.len() <= MAX_BLOB_SENDS, "too many at a time");
            } else {
                assert!(open.remove(&frame.stream_id));
            }
        }
        assert!(open.is_empty());

        // Blocked on a client that reads nothing, then the socket closes.
        for id in 0..asked as u64 {
            connection.handle_frame(&get_blob(id, &blob, 0)).await;
            let (_, written) = blob_reply(&mut main).await;
            written.send(()).expect("the bytes wait for this");
        }
        connection.stop_watches();
        drop(connection);
        within("the sends end", async {
            while pieces.recv().await.is_some() {}
        })
        .await;
    }

    #[tokio::test]
    async fn an_opted_in_subscription_gets_the_current_recovery_count_with_a_write_guard() {
        let (_data, state, _) = replay_fixture().await;
        let (mut connection, mut rx) = replay_connection(&state, 64);
        let tasks = handlers::spawn_forwarders(&connection);
        let frame = serde_json::to_string(&ClientFrame {
            id: 1,
            body: ClientRequest::Subscribe {
                watch_damaged_threads: Some(true),
                since_boot_id: None,
                topics: vec![Topic::Threads],
                since_seq: None,
                accepts_snapshot: true,
                thread_ids: None,
            },
        })
        .unwrap();
        let answer = connection.handle_frame(&frame).await.unwrap();
        assert!(answer.contains("\"subscribed\""));
        within("initial recovery count", async {
            loop {
                if let Some(Outbound::Reply {
                    text,
                    permission: Some(grant),
                    ..
                }) = rx.recv().await
                    && let Ok(ServerFrame::DamagedThreadCountChanged { count }) =
                        serde_json::from_str(&text)
                {
                    assert_eq!(count, 0);
                    grant.check().unwrap();
                    break;
                }
            }
        })
        .await;
        for task in tasks {
            task.abort();
        }
    }

    /// `Subscribe { thread_ids }` names the set before the replay, as a client
    /// that wakes with logs open sends it (ADR-114).
    #[tokio::test]
    async fn a_subscribe_names_the_followed_set_before_its_replay() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (mut connection, _rx) = replay_connection(&state, 64);
        connection.hello_done = true;
        assert!(connection.thread_watch.followed().is_none());
        let subscribe = |id: u64, thread_ids: Option<Vec<rein_protocol::ThreadId>>| {
            serde_json::to_string(&ClientFrame {
                id,
                body: ClientRequest::Subscribe {
                    watch_damaged_threads: None,
                    since_boot_id: None,
                    topics: vec![Topic::All],
                    since_seq: None,
                    accepts_snapshot: true,
                    thread_ids,
                },
            })
            .expect("frame")
        };
        let answer = connection
            .handle_frame(&subscribe(1, Some(vec![thread_id.clone()])))
            .await
            .expect("an answer");
        assert!(answer.contains("\"subscribed\""), "{answer}");
        let followed = connection.thread_watch.followed().expect("a set");
        assert!(followed.contains(&thread_id));
        assert_eq!(followed.len(), 1);

        // A subscribe without a set keeps the one the connection has.
        let answer = connection
            .handle_frame(&subscribe(2, None))
            .await
            .expect("an answer");
        assert!(answer.contains("\"subscribed\""), "{answer}");
        assert_eq!(connection.thread_watch.followed().expect("a set").len(), 1);
    }

    #[tokio::test]
    async fn a_gap_longer_than_the_replay_cap_asks_a_new_client_for_a_snapshot() {
        let (_data, state, thread_id) = replay_fixture().await;
        let manager = Arc::clone(&state.manager);
        // The same rule as the 2,000-event default, at a size a test can build.
        let limits = ReplayLimits {
            events: 30,
            page: 7,
            ..ReplayLimits::DEFAULT
        };
        let count = 31;
        manager
            .append_wire_only(&thread_id, filler(&thread_id, count, 4))
            .await
            .expect("append");

        let (connection, mut rx) = replay_connection(&state, 8);
        let connection = Arc::new(connection);
        let (answer, seqs) = drain_subscribe_within(
            Arc::clone(&connection),
            &mut rx,
            Some(0),
            true,
            limits.clone(),
        )
        .await;
        let (head, snapshot) = boundary(&answer);
        assert!(snapshot, "a gap over the cap is not replayed");
        assert!(seqs.is_empty(), "a snapshot answer sends no history");
        // The connection goes live above the head, as after a replay.
        assert_eq!(connection.last_seq.load(Ordering::Relaxed), head);

        // A client that never said it can reload still gets the whole gap.
        let (connection, mut rx) = replay_connection(&state, 8);
        let (answer, seqs) =
            drain_subscribe_within(Arc::new(connection), &mut rx, Some(0), false, limits).await;
        let (head, snapshot) = boundary(&answer);
        assert!(!snapshot);
        assert!(seqs.len() > count);
        assert_eq!(seqs, journal_seqs(&state, head).await);
    }

    #[tokio::test]
    async fn earlier_pages_on_loopback_continue_from_the_last_returned_event() {
        let (_data, state, thread_id) = replay_fixture().await;
        let mut since_seq = state.manager.journal_head().await.unwrap();
        state
            .manager
            .append_wire_only(&thread_id, filler(&thread_id, 6, THREAD_PAGE_BYTES / 2))
            .await
            .unwrap();
        let before = state.manager.journal_head().await.unwrap() + 1;
        let (mut connection, mut rx) = replay_connection(&state, 8);
        assert!(connection.frame_limit().is_none());
        let mut pages = 0;
        loop {
            let body = ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq,
                before_seq: Some(before),
                tail_turns: None,
                skip_summaries: false,
            };
            let frame = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
            assert!(connection.handle_frame(&frame).await.is_none());
            let Some(Outbound::Reply { text, .. }) = within("history page", rx.recv()).await else {
                panic!("no page")
            };
            let ServerFrame::Response {
                result:
                    Ok(ResponseBody::Thread {
                        events,
                        more,
                        next_seq,
                        ..
                    }),
                ..
            } = serde_json::from_str(&text).unwrap()
            else {
                panic!("bad page")
            };
            assert!(next_seq > since_seq);
            assert!(
                events
                    .iter()
                    .all(|event| event.seq > since_seq && event.seq <= next_seq)
            );
            pages += 1;
            since_seq = next_seq;
            if !more {
                break;
            }
        }
        assert!(pages > 1);
        assert_eq!(since_seq, before - 1);
    }

    #[tokio::test]
    async fn a_gap_heavier_than_the_byte_cap_asks_for_a_snapshot() {
        let (_data, state, thread_id) = replay_fixture().await;
        let size = 1024 * 1024;
        let count = usize::try_from(ReplayLimits::DEFAULT.bytes).expect("cap") / size + 1;
        state
            .manager
            .append_wire_only(&thread_id, filler(&thread_id, count, size))
            .await
            .expect("append");

        let (connection, mut rx) = replay_connection(&state, 8);
        let (answer, seqs) = drain_subscribe(Arc::new(connection), &mut rx, Some(0), true).await;
        assert!(
            boundary(&answer).1,
            "a gap over the byte cap is not replayed"
        );
        assert!(seqs.is_empty());
    }

    #[tokio::test]
    async fn a_cursor_past_the_head_is_never_resumed_from() {
        let (_data, state, _thread_id) = replay_fixture().await;
        let head = state.manager.journal_head().await.expect("head");

        // Equal sequence numbers do not prove continuity after a restore.
        for (boot, reload) in [
            (Some("missing"), true),
            (Some(state.manager.boot_id()), false),
            (None, false),
        ] {
            let (connection, _rx) = replay_connection(&state, 8);
            let answer = connection.subscribe(Some(head), true, boot).await.unwrap();
            assert_eq!(boundary(&answer).1, reload);
        }
        // A cursor from another (or a wiped) journal.
        let (connection, mut rx) = replay_connection(&state, 8);
        let (answer, seqs) =
            drain_subscribe(Arc::new(connection), &mut rx, Some(head + 500), true).await;
        let (served, snapshot) = boundary(&answer);
        assert!(snapshot, "a cursor past the head asks for a reload");
        assert!(served >= head && served < head + 500);
        assert!(seqs.is_empty());

        // An older client hears only the head, as before.
        let (connection, mut rx) = replay_connection(&state, 8);
        let (answer, _) =
            drain_subscribe(Arc::new(connection), &mut rx, Some(head + 500), false).await;
        assert!(!boundary(&answer).1);
    }

    /// The durable journal forwarder a real connection runs.
    fn journal_forwarder(
        subscription: tokio::sync::broadcast::Receiver<crate::journal::WireEvent>,
        connection: &Connection,
    ) -> JoinHandle<()> {
        tokio::spawn(forward::forward_loop(
            subscription,
            forward::ForwardContext::for_connection(connection),
            forward::ForwardConfig::JOURNAL,
            |event: crate::journal::WireEvent, _last| {
                Some(forward::ForwardFrame::durable(
                    ServerFrame::Event {
                        seq: event.seq,
                        event: event.event,
                    },
                    event.seq,
                ))
            },
        ))
    }

    /// A deadline only a regression reaches, so a broken test fails instead
    /// of hanging. It is real time, far above any passing run: the clock
    /// cannot be paused here, because the journal is SQLite on sqlx's own
    /// worker thread and a paused clock auto-advances while the runtime waits
    /// on it (checked: a 3 s virtual deadline fires during the fixture).
    const HANG_GUARD: Duration = Duration::from_secs(30);

    async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(HANG_GUARD, future)
            .await
            .unwrap_or_else(|_| panic!("{what} never finished"))
    }

    /// Reads frames until the answer to a watch. The fixture's journal lies in
    /// the watched folder, so a change can be told before a second watch is.
    async fn watching(what: &str, rx: &mut mpsc::Receiver<Outbound>) {
        within(what, async {
            loop {
                match rx.recv().await {
                    Some(Outbound::Text(text)) if text.contains("fs_watching") => return,
                    Some(_) => {}
                    None => panic!("{what}: the connection closed"),
                }
            }
        })
        .await;
    }

    /// Reads event frames until one carries `seq`.
    async fn frames_through(rx: &mut mpsc::Receiver<Outbound>, seq: u64) -> Vec<u64> {
        within("the expected frame", async {
            let mut seqs = Vec::new();
            while let Some(message) = rx.recv().await {
                if let Outbound::Text(text) | Outbound::Bulk(text) = message
                    && let Ok(ServerFrame::Event { seq: sent, .. }) = serde_json::from_str(&text)
                {
                    seqs.push(sent);
                    if sent == seq {
                        return seqs;
                    }
                }
            }
            panic!("the connection closed before frame {seq}");
        })
        .await
    }

    #[tokio::test]
    async fn waiting_subscriptions_leave_the_append_lane_free() {
        let (_data, state, thread_id) = replay_fixture().await;
        let mut readers = Vec::new();
        for _ in 0..4 {
            readers.push(
                state
                    .manager
                    .subscription_journal()
                    .reserve_head()
                    .await
                    .unwrap(),
            );
        }
        let (live, _live_rx) = replay_connection(&state, 256);
        let (replay, _replay_rx) = replay_connection(&state, 256);
        let mut live = std::pin::pin!(live.subscribe(None, true, None));
        let mut replay = std::pin::pin!(replay.subscribe(Some(0), true, None));
        assert!(futures::poll!(&mut live).is_pending());
        assert!(futures::poll!(&mut replay).is_pending());
        let seq = within(
            "append with every reader busy",
            state
                .manager
                .append_wire_only(&thread_id, filler(&thread_id, 1, 8)),
        )
        .await
        .unwrap();
        drop(readers);
        // The query starts after reservation, not when subscribe was called.
        for answer in [live.await.unwrap(), replay.await.unwrap()] {
            assert!(boundary(&answer).0 >= seq);
        }
    }

    #[tokio::test]
    async fn a_replay_and_the_live_forwarder_send_each_row_once_in_order() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (connection, mut rx) = replay_connection(&state, 256);
        let connection = Arc::new(connection);
        // The forwarder's receiver exists before these rows, so it holds them
        // as well as the replay: the same rows reach both paths.
        let subscription = state.manager.subscribe();
        state
            .manager
            .append_wire_only(&thread_id, filler(&thread_id, 5, 8))
            .await
            .expect("append");

        let pause = Arc::new(ReplayPause::default());
        let limits = ReplayLimits {
            pause: Some(Arc::clone(&pause)),
            ..ReplayLimits::DEFAULT
        };
        let replay = tokio::spawn({
            let connection = Arc::clone(&connection);
            async move {
                connection
                    .subscribe_within(Some(0), true, limits, None)
                    .await
                    .expect("subscribe")
            }
        });
        // The replay has fixed its head and holds the gate.
        within("the replay fixing its head", pause.head_fixed.notified()).await;
        let forwarder = journal_forwarder(subscription, &connection);
        let live = state
            .manager
            .append_wire_only(&thread_id, filler(&thread_id, 1, 8))
            .await
            .expect("append");
        pause.resume.notify_one();

        let seqs = frames_through(&mut rx, live).await;
        let (head, snapshot) = boundary(&replay.await.expect("join"));
        assert!(!snapshot);
        assert!(live > head);
        // Every row through the live one exactly once and in order: the
        // replay up to its head, then whatever was appended after it (the
        // fake harness may add rows of its own). Nothing the replay sent comes
        // twice through the forwarder.
        assert_eq!(seqs, journal_seqs(&state, live).await);
        // The cursor never went back below the head or the live row.
        assert!(connection.last_seq.load(Ordering::Relaxed) >= live);
        forwarder.abort();
    }

    #[tokio::test]
    async fn the_forwarder_keeps_draining_while_a_replay_holds_the_wire() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (connection, mut rx) = replay_connection(&state, 256);
        // A broadcast far smaller than the live traffic during the replay.
        let (sender, subscription) = tokio::sync::broadcast::channel(8);
        let taken = Arc::new(tokio::sync::Semaphore::new(0));
        let mut context = forward::ForwardContext::for_connection(&connection);
        context.backlog_taken = Some(Arc::clone(&taken));
        let forwarder = tokio::spawn(forward::forward_loop(
            subscription,
            context,
            forward::ForwardConfig::JOURNAL,
            |event: crate::journal::WireEvent, _last| {
                Some(forward::ForwardFrame::durable(
                    ServerFrame::Event {
                        seq: event.seq,
                        event: event.event,
                    },
                    event.seq,
                ))
            },
        ));

        let gate = connection.replay_gate.write().await;
        let base = state.manager.journal_head().await.expect("head");
        let event = filler(&thread_id, 1, 8).remove(0);
        for batch in 0..5_u64 {
            for index in 0..6_u64 {
                sender
                    .send(crate::journal::WireEvent {
                        seq: base + batch * 6 + index + 1,
                        thread_id: thread_id.clone(),
                        event: event.clone(),
                    })
                    .expect("send");
            }
            // The forwarder takes all six off the channel into its backlog,
            // although it may not send them yet: the channel never fills.
            within("the forwarder taking a batch", taken.acquire_many(6))
                .await
                .expect("permits")
                .forget();
        }
        assert!(rx.try_recv().is_err(), "a live row overtook the replay");

        drop(gate);
        let mut seqs = Vec::new();
        while seqs.len() < 30 {
            match within("a held frame", rx.recv()).await.expect("frame") {
                Outbound::Text(text) | Outbound::Bulk(text) => {
                    if let Ok(ServerFrame::Event { seq, .. }) = serde_json::from_str(&text) {
                        seqs.push(seq);
                    }
                }
                Outbound::Binary(_)
                | Outbound::Screen(..)
                | Outbound::TunnelAck(_)
                | Outbound::Reply { .. } => {}
            }
        }
        assert_eq!(seqs, ((base + 1)..=base + 30).collect::<Vec<_>>());
        assert!(!connection.overflowed.load(Ordering::Relaxed));
        forwarder.abort();
    }

    #[tokio::test]
    async fn a_live_edge_subscribe_keeps_an_append_in_its_window() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (connection, mut rx) = replay_connection(&state, 64);
        // Not live yet, as before this connection's first subscribe.
        connection.ready.store(false, Ordering::Relaxed);
        let connection = Arc::new(connection);
        let forwarder = journal_forwarder(state.manager.subscribe(), &connection);

        let pause = Arc::new(ReplayPause::default());
        let limits = ReplayLimits {
            pause: Some(Arc::clone(&pause)),
            ..ReplayLimits::DEFAULT
        };
        let subscribe = tokio::spawn({
            let connection = Arc::clone(&connection);
            async move { connection.subscribe_within(None, true, limits, None).await }
        });
        // The head is read; the connection is not live yet.
        within(
            "the subscribe reading its head",
            pause.head_fixed.notified(),
        )
        .await;
        let append = tokio::spawn({
            let manager = Arc::clone(&state.manager);
            let thread_id = thread_id.clone();
            async move {
                manager
                    .append_wire_only(&thread_id, filler(&thread_id, 1, 8))
                    .await
                    .expect("append")
            }
        });
        tokio::task::yield_now().await;
        // It waits for the append lock the subscribe still holds.
        assert!(!append.is_finished());
        pause.resume.notify_one();

        let (head, _) = boundary(
            &within("the subscribe", subscribe)
                .await
                .expect("join")
                .expect("subscribe"),
        );
        let seq = within("the append", append).await.expect("join");
        assert!(seq > head);
        // Appended after the head, it reaches the client live, not skipped.
        assert_eq!(frames_through(&mut rx, seq).await.last(), Some(&seq));
        forwarder.abort();
    }

    #[tokio::test]
    async fn a_replay_backlog_over_its_byte_budget_drops_the_connection() {
        let (_data, state, thread_id) = replay_fixture().await;
        let (connection, _rx) = replay_connection(&state, 64);
        let (sender, subscription) = tokio::sync::broadcast::channel(16);
        let taken = Arc::new(tokio::sync::Semaphore::new(0));
        let mut context = forward::ForwardContext::for_connection(&connection);
        context.backlog_taken = Some(Arc::clone(&taken));
        let forwarder = tokio::spawn(forward::forward_loop(
            subscription,
            context,
            forward::ForwardConfig::JOURNAL,
            |event: crate::journal::WireEvent, _last| {
                Some(forward::ForwardFrame::durable(
                    ServerFrame::Event {
                        seq: event.seq,
                        event: event.event,
                    },
                    event.seq,
                ))
            },
        ));

        let _gate = connection.replay_gate.write().await;
        let event = filler(&thread_id, 1, 1024 * 1024).remove(0);
        // Seven 1 MiB rows fit the 8 MiB budget, far under the count cap.
        for seq in 1..=7_u64 {
            sender
                .send(crate::journal::WireEvent {
                    seq,
                    thread_id: thread_id.clone(),
                    event: event.clone(),
                })
                .expect("send");
        }
        within("the forwarder taking seven rows", taken.acquire_many(7))
            .await
            .expect("permits")
            .forget();
        assert!(!connection.overflowed.load(Ordering::Relaxed));
        // Two more pass the budget: the forwarder gives up with a resume hint.
        for seq in 8..=9_u64 {
            sender
                .send(crate::journal::WireEvent {
                    seq,
                    thread_id: thread_id.clone(),
                    event: event.clone(),
                })
                .expect("send");
        }
        within("the forwarder giving up", forwarder)
            .await
            .expect("the forwarder ends");
        assert!(connection.overflowed.load(Ordering::Relaxed));
    }

    #[test]
    fn hmac_sha256_hex_matches_rfc4231_vectors() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Key longer than 64-byte block size.
        let long_key = vec![0xaa_u8; 131];
        assert_eq!(
            hmac_sha256_hex(
                &long_key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[tokio::test]
    async fn loopback_proof_proves_token_and_journal_and_rejects_bad_requests() {
        use axum::body::to_bytes;
        use axum::http::Request;
        use tower::ServiceExt;

        let (_data, state, _thread_id) = replay_fixture().await;
        let token = state
            .tokens
            .load_or_create()
            .expect("provision token for proof test");
        let journal_id = state.manager.journal_id().await.expect("journal_id");
        let nonce = "0123456789abcdef0123456789abcdef";

        let app = router(state.clone());
        let mut req = Request::builder()
            .uri(format!("/loopback-proof?nonce={nonce}"))
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55555))));
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 16 * 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["journal_id"], journal_id);
        assert_eq!(body["running_installs"], 0);
        let expected = hmac_sha256_hex(
            token.as_bytes(),
            format!(
                "rein-loopback-proof-v1:{nonce}:{journal_id}:{}:{}:{}:{}",
                crate::version(),
                body["active_turns"],
                body["running_installs"],
                body["uptime_ms"]
            )
            .as_bytes(),
        );
        assert_eq!(body["proof"], expected);
        // Without a real socket there is no connection to vouch for.
        assert!(body.get("connection_proof").is_none());

        // Bad / short nonce is rejected.
        let mut bad_req = Request::builder()
            .uri("/loopback-proof?nonce=short")
            .body(axum::body::Body::empty())
            .unwrap();
        bad_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55555))));
        let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // Non-loopback peer is rejected.
        let mut remote_req = Request::builder()
            .uri(format!("/loopback-proof?nonce={nonce}"))
            .body(axum::body::Body::empty())
            .unwrap();
        remote_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 9], 55555))));
        let remote_resp = app.oneshot(remote_req).await.unwrap();
        assert_eq!(remote_resp.status(), StatusCode::FORBIDDEN);

        // Not mounted on the LAN/network router.
        let net_app = network_router(state);
        let mut net_req = Request::builder()
            .uri(format!("/loopback-proof?nonce={nonce}"))
            .body(axum::body::Body::empty())
            .unwrap();
        net_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55555))));
        let net_resp = net_app.oneshot(net_req).await.unwrap();
        assert_eq!(net_resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_connection_proof_holds_for_one_connection_only() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        let (client, daemon) = (addr("127.0.0.1:50000"), addr("127.0.0.1:47800"));
        let sign = |nonce: &str, client, daemon| {
            connection_proof(b"owner-token", nonce, client, daemon, "v1-tag")
        };
        let proof = sign("aa", client, daemon);
        assert_ne!(proof, sign("bb", client, daemon));
        assert_ne!(proof, sign("aa", addr("127.0.0.1:50001"), daemon));
        assert_ne!(proof, sign("aa", client, addr("127.0.0.1:47801")));
        // The same port reached on another address of a wildcard bind.
        assert_ne!(proof, sign("aa", client, addr("127.0.0.2:47800")));
        assert_ne!(proof, sign("aa", daemon, client));
        assert_ne!(
            proof,
            connection_proof(b"other-token", "aa", client, daemon, "v1-tag")
        );
        assert_ne!(
            proof,
            connection_proof(b"owner-token", "aa", client, daemon, "another")
        );
        // A dual-stack listener sees the same connection in mapped form.
        assert_eq!(
            proof,
            sign(
                "aa",
                addr("[::ffff:127.0.0.1]:50000"),
                addr("[::ffff:127.0.0.1]:47800")
            )
        );
    }

    /// The CLI's order of events against the real listener: the proof names
    /// this connection's two ends, and `/ws` then opens on the same one.
    #[tokio::test]
    async fn the_proven_connection_is_the_one_that_carries_the_token() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let (_data, state, _thread_id) = replay_fixture().await;
        let token = state.tokens.load_or_create().expect("token");
        let nonce = "0123456789abcdef0123456789abcdef";
        for bind in ["127.0.0.1:0", "0.0.0.0:0"] {
            let listener = TcpListener::bind(bind).await.unwrap();
            let bound = listener.local_addr().unwrap();
            let app = ListenerKind::for_bind(bound).router(state.clone(), bound);
            let server = tokio::spawn(serve_listener(listener, app, std::future::pending::<()>()));

            let target = SocketAddr::from(([127, 0, 0, 1], bound.port()));
            let mut stream = tokio::net::TcpStream::connect(target).await.unwrap();
            stream
                .write_all(
                    format!("GET /loopback-proof?nonce={nonce} HTTP/1.1\r\nhost: {target}\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let mut read = Vec::new();
            let body = within("the proof", async {
                loop {
                    assert_ne!(stream.read_buf(&mut read).await.unwrap(), 0, "{bind}");
                    let text = String::from_utf8_lossy(&read);
                    if let Some((_, body)) = text.split_once("\r\n\r\n")
                        && let Ok(body) = serde_json::from_str::<serde_json::Value>(body)
                    {
                        break body;
                    }
                }
            })
            .await;
            assert_eq!(
                body["connection_proof"],
                connection_proof(
                    token.as_bytes(),
                    nonce,
                    stream.local_addr().unwrap(),
                    target,
                    body["proof"].as_str().unwrap()
                ),
                "{bind}"
            );

            let (_socket, response) = within(
                "the upgrade",
                tokio_tungstenite::client_async(format!("ws://{target}/ws?token={token}"), stream),
            )
            .await
            .expect("the proven connection takes the upgrade");
            assert_eq!(response.status().as_u16(), 101, "{bind}");
            server.abort();
        }
    }
}
