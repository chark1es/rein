//! The daemon-owned MCP hub (ADR-006).
//!
//! One hub per daemon. It exposes a loopback Streamable-HTTP endpoint at
//! `/mcp`, mints one bearer token per harness session, and proxies the user's
//! own MCP servers over stdio, streamable HTTP and legacy SSE. This module is
//! the integration layer: it opens the durable registry and secret store, wires
//! the hub into the protocol, injects the endpoint into new harness sessions,
//! and serves the owner half of cross-machine sharing on `/secure-mcp`.
//!
//! Secret handling is deliberately split: the registry stores only references
//! such as `mcp/<server id>/env/GITHUB_TOKEN`, and the value lives in the OS
//! keychain (or the encrypted fallback file). Nothing in this module ever
//! formats a secret into a protocol response or a log line.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::response::Response;
use rein_mcp::hub::{HubError, McpHub, McpReply};
use rein_mcp::jsonrpc::{self, Incoming, RpcErrorObject};
use rein_mcp::names;
use rein_mcp::provider::{EchoProvider, ToolCallContext};
use rein_mcp::registry::{RegistryStore, SqliteRegistry};
use rein_mcp::secrets::OpenSecretStore;
use rein_mcp::server::McpServerState;
use rein_mcp::session::McpScope;
use rein_mcp::sharing::{
    ApprovalFilter, ApprovalGate, ConfirmationGate, McpTunnel, ShareAudit, ShareAuthorizer,
    ShareCall, ShareError, TunnelSession,
};
use rein_mcp::upstream::{DEFAULT_TOOL_TIMEOUT, UpstreamError, UpstreamLimits};
use rein_protocol::{
    ClientRequest, HarnessKind, HostId, McpRequest, ProtoError, ResponseBody, ThreadId,
};
use rein_transport::AppFrame;
use rein_transport::client::{Client, ClientEvent, ClientPath};
use rein_transport::keys::{DeviceIdentity, KEY_LEN};
use rein_transport::server::{AcceptOutcome, Link, SecureService};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::mcp_peers::{GRANTS_HANDSHAKE, PeerDirectory, PeerLinks, serve_grants};
use crate::mcp_server::oauth::OAuthError;
use crate::remote::{RemoteAudit, SessionOrigin};
use crate::threads::{McpSession, McpSessionProvider};

/// Version marker for the internal tunnel handshake.
/// Kept from before the rename: a 1.x peer expects it (ADR-066).
const TUNNEL_HANDSHAKE: &str = rein_protocol::legacy::LEGACY_MCP_TUNNEL_HANDSHAKE;

/// Maps a failed outside-agent revocation to the protocol.
///
/// Only a genuinely unknown client is `NotFound`. A grant whose revocation
/// could not be saved is an internal failure: reporting it as "not found" hid
/// the fact that the agent is still connected and made a retry look pointless.
fn revoke_error(error: OAuthError) -> ProtoError {
    let code = match error {
        OAuthError::NotFound(_) => rein_protocol::ProtoErrorCode::NotFound,
        OAuthError::Storage(_) => rein_protocol::ProtoErrorCode::Internal,
        OAuthError::InvalidClient
        | OAuthError::InvalidRedirect(_)
        | OAuthError::InvalidGrant(_)
        | OAuthError::InvalidRequest(_)
        | OAuthError::InvalidTarget(_) => rein_protocol::ProtoErrorCode::InvalidRequest,
    };
    ProtoError::plain(code, error.description())
}

/// How long `/secure-mcp` waits for the tunnel handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many calls one tunnel may have in flight at once. A pending approval
/// must not stop the peer's next call, but an unbounded fan-out must not turn
/// one peer into a fork bomb either.
const TUNNEL_CONCURRENCY: usize = 8;

/// The daemon-wide MCP service.
pub struct McpService {
    hub: Arc<McpHub>,
    state: McpServerState,
    authorizer: Arc<ShareAuthorizer>,
    /// The gate that answers `PendingApprovals` / `RespondApproval`. It is the
    /// same object the authorizer consults before running a confirmable tool.
    gate: Arc<dyn ConfirmationGate>,
    audit: Arc<DaemonShareAudit>,
    endpoint: Arc<RwLock<Option<String>>>,
    background: std::sync::Mutex<Option<JoinHandle<()>>>,
    /// Registry that decides which Noise keys are peer daemons. Without one,
    /// `/secure-mcp` admits nobody.
    devices: std::sync::RwLock<Option<Arc<crate::remote::DeviceRegistry>>>,
    peers: Arc<PeerDirectory>,
    peering: std::sync::Mutex<Option<(tokio::sync::watch::Sender<bool>, JoinHandle<()>)>>,
    /// Outside-agent OAuth, wired after the daemon's other services exist.
    outside: std::sync::OnceLock<Arc<crate::mcp_server::OutsideAgents>>,
    /// Per-harness switches for rein's own tools.
    agent_tools: std::sync::OnceLock<Arc<crate::mcp_server::AgentToolSettingsStore>>,
    /// The registry itself: MCP sync keeps its tables in the same file.
    sqlite: Arc<SqliteRegistry>,
    /// MCP sync between the account's machines (ADR-136), once started.
    /// Only one start opens and runs it: a concurrent one waits for it
    /// (review round 8), so no second sync runs detached over the same
    /// tables.
    sync: tokio::sync::OnceCell<(Arc<rein_mcp::sync::McpSync>, JoinHandle<()>)>,
    /// Runs subagents the account's other computers ask for (ADR-157), on
    /// the same peer-only route.
    subagent_peers: std::sync::OnceLock<crate::subagents::PeerSubagents>,
}

impl McpService {
    /// Points `/secure-mcp` at the registry that authenticates peer daemons.
    pub fn set_devices(&self, devices: Arc<crate::remote::DeviceRegistry>) {
        *self
            .devices
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(devices);
    }

    /// Opens the registry, secret store and hub for a daemon.
    pub async fn open(
        config: &Config,
        local_host: HostId,
        remote_audit: Option<Arc<RemoteAudit>>,
        gate: Option<Arc<dyn ConfirmationGate>>,
    ) -> anyhow::Result<Self> {
        let sqlite = Arc::new(
            SqliteRegistry::open(config.mcp_db_path())
                .await
                .map_err(|error| anyhow::anyhow!("open the MCP registry: {error}"))?,
        );
        let registry: Arc<dyn RegistryStore> = Arc::clone(&sqlite) as Arc<dyn RegistryStore>;
        let secrets: Arc<dyn rein_mcp::secrets::SecretStore> = Arc::from(
            OpenSecretStore::open(config.mcp_secrets_path())
                .map_err(|error| anyhow::anyhow!("open the MCP secret store: {error}"))?
                .into_store(),
        );
        let hub = Arc::new(
            McpHub::open(
                local_host,
                Arc::clone(&registry),
                secrets,
                UpstreamLimits::default(),
            )
            .await
            .map_err(|error| anyhow::anyhow!("open the MCP hub: {error}"))?,
        );
        // Phase 4 ships the built-in `rein` namespace with its diagnostic echo
        // tool; the orchestration provider registers against the same hub.
        hub.register_provider(Arc::new(EchoProvider::new(env!("CARGO_PKG_VERSION"))));
        hub.start();

        let audit = Arc::new(DaemonShareAudit {
            remote: remote_audit,
        });
        // The production gate raises real approval cards on this daemon. Tests
        // and embedders may inject a fixed gate instead.
        let gate = gate.unwrap_or_else(|| Arc::new(ApprovalGate::new(hub.event_sender())));
        // A grant change withdraws the cards it invalidates, so an answer
        // cannot run a call the owner just revoked.
        hub.set_share_gate(Arc::clone(&gate));
        let authorizer = Arc::new(ShareAuthorizer::new(
            registry,
            Arc::clone(&gate),
            Arc::clone(&audit) as Arc<dyn ShareAudit>,
        ));
        let state = McpServerState::new(Arc::clone(&hub));
        let service = Self {
            hub,
            state,
            authorizer,
            gate,
            audit,
            endpoint: Arc::new(RwLock::new(None)),
            background: std::sync::Mutex::new(None),
            devices: std::sync::RwLock::new(None),
            peers: Arc::new(PeerDirectory::new()),
            peering: std::sync::Mutex::new(None),
            outside: std::sync::OnceLock::new(),
            agent_tools: std::sync::OnceLock::new(),
            sqlite,
            sync: tokio::sync::OnceCell::new(),
            subagent_peers: std::sync::OnceLock::new(),
        };
        service.start_background();
        Ok(service)
    }

    /// Starts MCP sync between the account's machines (ADR-136) over
    /// `api`, sealing with this daemon's Noise key. Idempotent.
    pub async fn start_sync(
        &self,
        api: Arc<dyn rein_mcp::sync::McpSyncApi>,
        noise_secret: [u8; KEY_LEN],
    ) -> anyhow::Result<Arc<rein_mcp::sync::McpSync>> {
        let (sync, _) = self
            .sync
            .get_or_try_init(|| async {
                let sync = rein_mcp::sync::McpSync::open(
                    Arc::clone(&self.hub),
                    &self.sqlite,
                    Some(api),
                    noise_secret,
                )
                .await
                .map_err(|error| anyhow::anyhow!("open MCP sync: {error}"))?;
                let task = tokio::spawn(Arc::clone(&sync).run());
                anyhow::Ok((sync, task))
            })
            .await?;
        Ok(Arc::clone(sync))
    }

    /// The registry's database, where MCP sync keeps the person's trust
    /// decisions; vault sync reads them (ADR-249).
    pub fn registry_pool(&self) -> sqlx::SqlitePool {
        self.sqlite.pool()
    }

    /// MCP sync, once started.
    pub fn sync(&self) -> Option<Arc<rein_mcp::sync::McpSync>> {
        self.sync.get().map(|(sync, _)| Arc::clone(sync))
    }

    /// The same confirmation channel that handles the app's approval cards.
    pub(crate) fn approval_gate(&self) -> Arc<dyn ConfirmationGate> {
        Arc::clone(&self.gate)
    }

    /// The hub itself.
    pub fn hub(&self) -> Arc<McpHub> {
        Arc::clone(&self.hub)
    }

    /// The shared Streamable-HTTP route state.
    pub fn http_state(&self) -> McpServerState {
        self.state.clone()
    }

    /// The sibling daemons this machine may share MCP servers with.
    pub fn peers(&self) -> Arc<PeerDirectory> {
        Arc::clone(&self.peers)
    }

    /// Starts following peers' grants: for every online peer, mirror the
    /// servers it shared with this machine into the hub, authenticating the
    /// tunnels as this daemon's own `identity`. Idempotent.
    pub fn start_peering(
        &self,
        identity: DeviceIdentity,
        relay: Option<Arc<crate::remote::RelayDialer>>,
    ) {
        let mut peering = self
            .peering
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if peering.is_some() {
            return;
        }
        let links = PeerLinks::new(
            Arc::clone(&self.hub),
            Arc::clone(&self.peers),
            identity,
            self.hub.local_host().clone(),
            relay,
        );
        let (stop, stopped) = tokio::sync::watch::channel(false);
        *peering = Some((stop, tokio::spawn(links.run(stopped))));
    }

    /// Sets the loopback URL injected into harness sessions.
    pub async fn set_endpoint(&self, endpoint: impl Into<String>) {
        let endpoint = endpoint.into();
        *self
            .endpoint
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(endpoint.clone());
        self.hub.set_endpoint(endpoint).await;
    }

    /// The loopback hub endpoint, once the listener is bound.
    pub fn endpoint(&self) -> Option<String> {
        self.endpoint
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Wires the outside-agent surface. Called once by the daemon builder.
    pub fn set_outside_agents(&self, outside: Arc<crate::mcp_server::OutsideAgents>) {
        // A `401` from `/mcp` points at the protected-resource metadata only
        // while outside agents are on and a loopback listener has bound: the
        // discovery routes answer 404 otherwise, and a pointer to them would
        // mislead the client.
        let supplier = Arc::clone(&outside);
        self.state.set_resource_metadata(Arc::new(move || {
            if !supplier.enabled() {
                return None;
            }
            let base = supplier.base_url()?;
            Some(format!("{base}/.well-known/oauth-protected-resource"))
        }));
        let _ = self.outside.set(outside);
    }

    /// The outside-agent surface, when this daemon has one.
    pub fn outside_agents(&self) -> Option<Arc<crate::mcp_server::OutsideAgents>> {
        self.outside.get().cloned()
    }

    /// Wires rein's own tool switches. Called once by the daemon builder.
    pub fn set_agent_tools(&self, settings: Arc<crate::mcp_server::AgentToolSettingsStore>) {
        let _ = self.agent_tools.set(settings);
    }

    /// Lets peer daemons run subagents here (ADR-157).
    pub fn set_subagent_peers(&self, peers: crate::subagents::PeerSubagents) {
        let _ = self.subagent_peers.set(peers);
    }

    /// Starts the periodic upstream health and token-expiry pass.
    fn start_background(&self) {
        let hub = Arc::clone(&self.hub);
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                hub.health_tick().await;
            }
        });
        *self
            .background
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    /// Stops the background pass, every upstream and the hub event bridge.
    pub async fn shutdown(&self) {
        let peering = self
            .peering
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((stop, handle)) = peering {
            let _ = stop.send(true);
            let _ = handle.await;
        }
        if let Some(handle) = self
            .background
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.abort();
        }
        if let Some((_, task)) = self.sync.get() {
            task.abort();
        }
        // A waiting remote call must not outlive the daemon: deny everything
        // still pending before the hub goes away.
        self.gate.cancel_all();
        self.hub.shutdown().await;
    }

    /// Maps one UI MCP request onto the hub and the protocol response shape.
    pub async fn handle(&self, request: McpRequest) -> Result<ResponseBody, ProtoError> {
        match request {
            McpRequest::PendingApprovals => Ok(ResponseBody::McpApprovals {
                approvals: self.gate.pending(),
            }),
            McpRequest::RespondApproval {
                approval_id,
                decision,
            } => {
                if !self.gate.respond(&approval_id, decision) {
                    return Err(ProtoError::plain(
                        rein_protocol::ProtoErrorCode::NotFound,
                        format!("approval {approval_id} is no longer pending"),
                    ));
                }
                Ok(ResponseBody::Ack)
            }
            McpRequest::Upsert { input } => self
                .hub
                .upsert(input)
                .await
                .map(|server| ResponseBody::McpServer { server })
                .map_err(HubError::into_proto),
            McpRequest::Remove { name } => self
                .hub
                .remove(&name)
                .await
                .map(|()| ResponseBody::Ack)
                .map_err(HubError::into_proto),
            McpRequest::SetEnabled {
                name,
                harness,
                machine,
                enabled,
            } => self
                .hub
                .set_enabled(&name, harness, machine, enabled)
                .await
                .map(|server| ResponseBody::McpServer { server })
                .map_err(HubError::into_proto),
            McpRequest::OutsideAgentSettings => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                Ok(ResponseBody::OutsideAgentSettings {
                    settings: rein_protocol::OutsideAgentSettings {
                        enabled: outside.enabled(),
                    },
                })
            }
            McpRequest::SetOutsideAgentSettingsEnabled { enabled } => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                let enabled = outside.set_enabled(enabled).await.map_err(|error| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Internal,
                        format!("could not save the outside-agent switch: {error}"),
                    )
                })?;
                Ok(ResponseBody::OutsideAgentSettings {
                    settings: rein_protocol::OutsideAgentSettings { enabled },
                })
            }
            McpRequest::ListOutsideAgents => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                Ok(ResponseBody::OutsideAgents {
                    agents: outside.store().connected_agents(),
                    mcp_url: outside.mcp_url(),
                })
            }
            McpRequest::RevokeOutsideAgent { client_id } => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                outside
                    .revoke_client(&client_id)
                    .await
                    .map_err(revoke_error)?;
                Ok(ResponseBody::Ack)
            }
            McpRequest::ListOutsideAgentSignIns => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                Ok(ResponseBody::OutsideAgentSignIns {
                    sign_ins: outside.pending_sign_ins(),
                })
            }
            McpRequest::RespondOutsideAgentSignIn {
                request_id,
                decision,
                level,
            } => {
                let outside = self.outside_agents().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not offer outside-agent access",
                    )
                })?;
                outside
                    .respond_sign_in(&request_id, decision, level)
                    .map_err(|error| {
                        let code =
                            if matches!(error, crate::mcp_server::oauth::OAuthError::NotFound(_)) {
                                rein_protocol::ProtoErrorCode::NotFound
                            } else {
                                rein_protocol::ProtoErrorCode::InvalidRequest
                            };
                        ProtoError::plain(code, error.description())
                    })?;
                Ok(ResponseBody::Ack)
            }
            McpRequest::AgentTools => {
                let settings = self.agent_tools.get().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not expose rein's own tool switches",
                    )
                })?;
                Ok(ResponseBody::AgentTools {
                    settings: settings.settings(),
                })
            }
            request @ (McpRequest::SetAgentToolsEnabled { .. }
            | McpRequest::SetAgentCapability { .. }
            | McpRequest::SetCouncilSettings { .. }) => {
                let settings = self.agent_tools.get().ok_or_else(|| {
                    ProtoError::plain(
                        rein_protocol::ProtoErrorCode::Unsupported,
                        "this daemon does not expose rein's own tool switches",
                    )
                })?;
                let settings = match request {
                    McpRequest::SetAgentToolsEnabled { harness, enabled } => {
                        settings.set_harness(harness, enabled)
                    }
                    McpRequest::SetAgentCapability {
                        capability,
                        enabled,
                    } => settings.set_capability(capability, enabled),
                    McpRequest::SetCouncilSettings {
                        settings: council,
                        opt_in,
                    } => settings.set_council(council, opt_in),
                    _ => unreachable!(),
                }
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::InvalidInput {
                        return ProtoError::plain(
                            rein_protocol::ProtoErrorCode::InvalidRequest,
                            error.to_string(),
                        );
                    }
                    ProtoError::plain(
                        if error.kind() == std::io::ErrorKind::PermissionDenied {
                            rein_protocol::ProtoErrorCode::Forbidden
                        } else {
                            rein_protocol::ProtoErrorCode::Internal
                        },
                        format!("could not save the rein tool switch: {error}"),
                    )
                })?;
                Ok(ResponseBody::AgentTools { settings })
            }
            other => self
                .hub
                .handle_request(other)
                .await
                .map(reply_to_protocol)
                .map_err(HubError::into_proto),
        }
    }

    /// The registry that authenticates peer daemons, if one is wired.
    fn devices(&self) -> Option<Arc<crate::remote::DeviceRegistry>> {
        self.devices
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The machine and device id of `key` when the registry lists it as a
    /// peer daemon; `None` for any other key (clients, unknown keys).
    fn verified_peer(&self, key: &[u8; KEY_LEN]) -> Option<(HostId, String)> {
        verified_peer(self.devices().as_deref(), key)
    }

    /// Whether `key` is still the registered daemon key of `machine` under
    /// `device_id`. A revocation between the handshake and dispatch shows up
    /// here, so a call never runs for a key the owner no longer admits.
    fn peer_still_verified(
        &self,
        key: &[u8; KEY_LEN],
        machine: &HostId,
        device_id: Option<&str>,
    ) -> bool {
        self.verified_peer(key)
            .is_some_and(|(current, registered)| {
                &current == machine
                    && device_id.is_none_or(|expected| expected == registered.as_str())
            })
    }

    /// Serves the owner half of one `/secure-mcp` session.
    pub async fn serve_secure_mcp(
        self: Arc<Self>,
        service: Arc<SecureService>,
        link: Box<dyn Link>,
    ) {
        let handle = match service.accept(link).await {
            Ok(AcceptOutcome::New(handle)) => handle,
            Ok(AcceptOutcome::Resumed { session_id }) => {
                tracing::debug!(
                    session = %hex::encode(session_id),
                    "secure MCP session resumed on a new path"
                );
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "secure MCP handshake failed");
                return;
            }
        };
        let device = handle.device;
        let mut liveness = handle.liveness();
        let (sender, mut frames) = handle.into_parts();

        let handshake = match tokio::time::timeout(HANDSHAKE_TIMEOUT, frames.recv()).await {
            Ok(Some(frame)) => frame,
            _ => {
                tracing::debug!("secure MCP client sent no handshake");
                return;
            }
        };
        let Some(text) = handshake.as_text() else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        // Both the grants handshake and the tool tunnel are peer-daemon only:
        // identity comes from the authenticated Noise key alone, resolved
        // through the device registry. Anything the frame says about the
        // machine or device is a claim, never an override.
        let Some((machine, device_id)) = self.verified_peer(&device) else {
            tracing::warn!(
                key = %hex::encode(device),
                "refused a secure MCP peer that is not a registered daemon"
            );
            let error = jsonrpc::RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                "this key is not a registered peer daemon",
            );
            let _ = sender.send(AppFrame::text(error.response(Value::Null).to_string()));
            return;
        };
        // A subagent another computer of the account asks to run here
        // (ADR-157). The same verified identity names the computer.
        if let Some(version) = value
            .get(crate::subagents::wire::HANDSHAKE_KEY)
            .and_then(Value::as_str)
        {
            let refuse = |message: String| {
                let error = json!({ "error": { "kind": "unsupported", "message": message } });
                let _ = sender.send(AppFrame::text(error.to_string()));
            };
            if version != crate::subagents::wire::HANDSHAKE {
                refuse(format!(
                    "this computer speaks {}, not {version}; update rein on both computers",
                    crate::subagents::wire::HANDSHAKE
                ));
                return;
            }
            let Some(server) = self.subagent_peers.get().cloned() else {
                refuse("this computer does not run subagents for other computers".into());
                return;
            };
            let name = self
                .peers
                .peers()
                .into_iter()
                .find(|peer| peer.host == machine)
                .map_or_else(|| machine.to_string(), |peer| peer.name);
            let registry = self.devices();
            let verified = machine.clone();
            let still_peer: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                verified_peer(registry.as_deref(), &device)
                    .is_some_and(|(current, _)| current == verified)
            });
            server
                .serve(
                    crate::subagents::RemoteOrigin {
                        machine,
                        machine_name: name,
                    },
                    still_peer,
                    // The transport's own signal: a session whose last path
                    // dropped confirms no grant, even while it may resume.
                    {
                        let liveness = liveness.clone();
                        Arc::new(move || liveness.attached())
                    },
                    sender,
                    frames,
                )
                .await;
            return;
        }
        if value
            .get(rein_protocol::legacy::LEGACY_MCP_GRANTS_KEY)
            .and_then(Value::as_str)
            == Some(GRANTS_HANDSHAKE)
        {
            let registry = self.devices();
            let verified = machine.clone();
            serve_grants(
                Arc::clone(&self.hub),
                Arc::clone(&self.peers),
                machine,
                move || {
                    verified_peer(registry.as_deref(), &device)
                        .is_some_and(|(current, _)| current == verified)
                },
                sender,
                frames,
            )
            .await;
            return;
        }
        if value
            .get(rein_protocol::legacy::LEGACY_MCP_TUNNEL_KEY)
            .and_then(Value::as_str)
            != Some(TUNNEL_HANDSHAKE)
        {
            return;
        }
        let Some(server) = value.get("server").and_then(Value::as_str) else {
            return;
        };
        let server = names::normalise_server_name(server);
        let claimed_machine = value.get("machine").and_then(Value::as_str);
        let claimed_device = value.get("device_id").and_then(Value::as_str);
        if claimed_machine.is_some_and(|claimed| claimed != machine.as_str())
            || claimed_device.is_some_and(|claimed| claimed != device_id)
        {
            tracing::warn!(
                %machine,
                "refused a secure MCP peer whose claimed identity disagrees with its key"
            );
            let error = jsonrpc::RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                "the claimed machine or device does not match the authenticated key",
            );
            let _ = sender.send(AppFrame::text(error.response(Value::Null).to_string()));
            return;
        }
        let device_id = Some(device_id);

        if self
            .hub
            .share_record(&server, &machine)
            .await
            .ok()
            .flatten()
            .is_none()
        {
            let error = jsonrpc::RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                format!("\"{server}\" is not shared with {machine}"),
            );
            let _ = sender.send(AppFrame::text(error.response(Value::Null).to_string()));
            return;
        }

        tracing::info!(%server, %machine, "opened a shared MCP tunnel");
        // One approval can wait for the owner for two minutes. Keep reading
        // frames while it waits, so the next call on this tunnel (or the same
        // peer hanging up) is noticed, and run a bounded number of calls at a
        // time. The bound applies to execution, not to reading.
        let permits = Arc::new(tokio::sync::Semaphore::new(TUNNEL_CONCURRENCY));
        let mut calls = tokio::task::JoinSet::new();
        loop {
            let frame = tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => frame,
                    None => break,
                },
                // Every path is gone, so the caller can no longer receive an
                // answer. A pending approval must not outlive it.
                _ = liveness.gone() => {
                    tracing::debug!(%server, %machine, "shared MCP tunnel has no live path");
                    break;
                }
            };
            let Some(text) = frame.as_text() else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            let Ok(incoming) = jsonrpc::parse_message(message) else {
                continue;
            };
            match incoming {
                Incoming::Notification { .. } | Incoming::Response { .. } => {}
                Incoming::Request { id, method, params } => {
                    let this = Arc::clone(&self);
                    let sender = sender.clone();
                    let permits = Arc::clone(&permits);
                    let server = server.clone();
                    let machine = machine.clone();
                    let device_id = device_id.clone();
                    calls.spawn(async move {
                        let _permit = permits
                            .acquire_owned()
                            .await
                            .expect("the tunnel semaphore is never closed");
                        let outcome = this
                            .tunnel_request(&server, &machine, device_id, device, &method, params)
                            .await;
                        let response = match outcome {
                            Ok(result) => jsonrpc::success(id, result),
                            Err(error) => error.response(id),
                        };
                        let _ = sender.send(AppFrame::text(response.to_string()));
                    });
                }
            }
        }
        // The peer is gone. Withdraw every card this tunnel raised (its caller
        // can no longer receive an answer, and the grant left nothing to
        // approve), then stop whatever is still in flight.
        let mut withdrawn = self
            .gate
            .cancel_matching(&ApprovalFilter::grant(server.clone(), machine.clone()));
        calls.shutdown().await;
        // A call that was between "admitted" and "raised a card" when the
        // tunnel closed can still have inserted one; with every task joined,
        // sweep again so no orphan card survives.
        withdrawn += self
            .gate
            .cancel_matching(&ApprovalFilter::grant(server.clone(), machine.clone()));
        if withdrawn > 0 {
            tracing::info!(
                %server,
                %machine,
                withdrawn,
                "withdrew approvals whose tunnel closed"
            );
        }
    }

    /// The guard every protected tunnel operation runs first.
    ///
    /// The tunnel is long-lived: the share can be withdrawn, its policy
    /// narrowed or the peer's registry entry revoked while it stays open. The
    /// handshake proves who opened it once; this re-reads the current grant,
    /// the authenticated peer and the device restrictions on every request.
    /// Tool-specific policy and approval checks stay in [`Self::call_shared`].
    async fn authorize_tunnel(
        &self,
        server: &str,
        machine: &HostId,
        device_id: Option<&str>,
        device: [u8; KEY_LEN],
    ) -> Result<(), RpcErrorObject> {
        if !self.peer_still_verified(&device, machine, device_id) {
            let error = "the peer is no longer a registered daemon";
            tracing::warn!(%server, %machine, error, "refused a tunnel request");
            return Err(RpcErrorObject::new(jsonrpc::INVALID_REQUEST, error));
        }
        let Some((_record, share)) = self
            .hub
            .share_record(server, machine)
            .await
            .map_err(hub_error)?
        else {
            return Err(RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                format!("\"{server}\" is not shared with {machine}"),
            ));
        };
        if let Some(allowed) = &share.policy.allowed_devices
            && !device_id.is_some_and(|device| allowed.iter().any(|candidate| candidate == device))
        {
            return Err(RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                format!("this device is not allowed to use \"{server}\""),
            ));
        }
        Ok(())
    }

    async fn tunnel_request(
        &self,
        server: &str,
        machine: &HostId,
        device_id: Option<String>,
        device: [u8; KEY_LEN],
        method: &str,
        params: Value,
    ) -> Result<Value, RpcErrorObject> {
        let scope = McpScope::remote(machine.clone(), device_id.clone())
            .with_servers(vec![server.to_owned()]);
        // `initialize` and `ping` are the MCP bootstrap and carry no data;
        // everything else re-checks the live grant before it runs.
        if !matches!(method, "initialize" | "ping") {
            self.authorize_tunnel(server, machine, device_id.as_deref(), device)
                .await?;
        }
        // An MCP App's request names the upstream revision it was shown by
        // (ADR-149). This computer runs the server, so it is the one that
        // checks it: the other computer's copy of the grants may be behind.
        let revision = params
            .get(rein_mcp::apps::PEER_REVISION_PARAM)
            .and_then(Value::as_str)
            .map(str::to_owned);
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": rein_mcp::negotiate_protocol_version(
                    params.get("protocolVersion").and_then(Value::as_str)
                ),
                "capabilities": {
                    "tools": {"listChanged": true},
                    "resources": {"listChanged": true, "subscribe": false},
                    "prompts": {"listChanged": true}
                },
                "serverInfo": {"name": server, "version": env!("CARGO_PKG_VERSION")},
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let running = || async {
                    match &revision {
                        Some(revision) => {
                            self.hub.upstream_revision(server).await.as_deref()
                                == Some(revision.as_str())
                        }
                        None => true,
                    }
                };
                if !running().await {
                    return Err(rein_mcp::apps::app_gone_error(server));
                }
                let tools = self
                    .hub
                    .resolved_tools(&scope)
                    .await
                    .map_err(hub_error)?
                    .into_iter()
                    .filter(|tool| tool.server == server)
                    .map(|tool| serde_json::to_value(&tool.definition).unwrap_or(Value::Null))
                    .collect::<Vec<_>>();
                // Revisions are never reused: the same one after the listing
                // means the listing is that upstream's.
                if !running().await {
                    return Err(rein_mcp::apps::app_gone_error(server));
                }
                Ok(json!({ "tools": tools }))
            }
            "tools/call" => {
                let tool = params.get("name").and_then(Value::as_str).ok_or_else(|| {
                    RpcErrorObject::new(jsonrpc::INVALID_PARAMS, "tools/call needs a name")
                })?;
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                self.call_shared(
                    server, machine, device_id, device, tool, arguments, revision, &scope,
                )
                .await
            }
            "resources/list" => {
                let resources = self
                    .hub
                    .list_resources(&scope)
                    .await
                    .map_err(hub_error)?
                    .into_iter()
                    .filter_map(|mut resource| {
                        let (owner, original) = rein_mcp::hub::decode_resource_uri(&resource.uri)?;
                        if owner != server {
                            return None;
                        }
                        resource.uri = original;
                        Some(resource)
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "resources": resources }))
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or_else(|| {
                    RpcErrorObject::new(jsonrpc::INVALID_PARAMS, "resources/read needs a uri")
                })?;
                let qualified = rein_mcp::hub::encode_resource_uri(server, uri);
                let contents = self
                    .hub
                    .read_resource_at(&scope, &qualified, revision.as_deref())
                    .await
                    .map_err(hub_error)?;
                Ok(json!({ "contents": contents }))
            }
            // A shared app's document, a part at a time, so a large app
            // crosses the 512 KiB tunnel frame (ADR-149).
            rein_mcp::apps::PEER_DOCUMENT_METHOD => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or_else(|| {
                    RpcErrorObject::new(jsonrpc::INVALID_PARAMS, "the app document needs a uri")
                })?;
                let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
                let digest = params.get("digest").and_then(Value::as_str);
                let part = self
                    .hub
                    .read_shared_app_document(
                        &scope,
                        server,
                        uri,
                        offset,
                        digest,
                        revision.as_deref(),
                    )
                    .await
                    .map_err(hub_error)?;
                serde_json::to_value(part).map_err(|error| {
                    RpcErrorObject::new(jsonrpc::INTERNAL_ERROR, error.to_string())
                })
            }
            "prompts/list" => {
                let prompts = self
                    .hub
                    .list_prompts(&scope)
                    .await
                    .map_err(hub_error)?
                    .into_iter()
                    .filter_map(|mut prompt| {
                        let (owner, original) = names::split_qualified(&prompt.name)?;
                        if owner != server {
                            return None;
                        }
                        prompt.name = original.to_owned();
                        Some(prompt)
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "prompts": prompts }))
            }
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(|| {
                    RpcErrorObject::new(jsonrpc::INVALID_PARAMS, "prompts/get needs a name")
                })?;
                let qualified = names::qualified(server, name);
                let arguments = match params.get("arguments") {
                    Some(Value::Object(object)) => object
                        .iter()
                        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                        .collect(),
                    _ => BTreeMap::new(),
                };
                let messages = self
                    .hub
                    .get_prompt(&scope, &qualified, &arguments)
                    .await
                    .map_err(hub_error)?;
                Ok(json!({ "description": null, "messages": messages }))
            }
            other => Err(RpcErrorObject::new(
                jsonrpc::METHOD_NOT_FOUND,
                format!("method \"{other}\" is not shared"),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_shared(
        &self,
        server: &str,
        machine: &HostId,
        device_id: Option<String>,
        device: [u8; KEY_LEN],
        tool: &str,
        arguments: Value,
        revision: Option<String>,
        scope: &McpScope,
    ) -> Result<Value, RpcErrorObject> {
        let Some((record, _share)) = self
            .hub
            .share_record(server, machine)
            .await
            .map_err(hub_error)?
        else {
            return Err(RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                format!("\"{server}\" is not shared with {machine}"),
            ));
        };
        let call = ShareCall {
            device_id: device_id.clone(),
            // Reaching this point means the caller's key is the registered
            // daemon key of `machine` (see `serve_secure_mcp`).
            peer_verified: true,
            machine: machine.clone(),
            server: server.to_owned(),
            tool: tool.to_owned(),
            arguments: Some(arguments.clone()),
        };
        if let Err(error) = self.authorizer.authorize(&record, &call).await {
            return Err(RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                error.to_string(),
            ));
        }
        // An approval is answered asynchronously, and an unshare or a
        // revocation can land between the answer and this point. Take one more
        // look at the grant and at the authenticated key immediately before
        // dispatch: the newest state wins, not the one the card showed.
        if let Err(error) = self.authorizer.revalidate(&record, &call).await {
            return Err(RpcErrorObject::new(
                jsonrpc::INVALID_REQUEST,
                error.to_string(),
            ));
        }
        if !self.peer_still_verified(&device, machine, device_id.as_deref()) {
            let error = "the peer is no longer a registered daemon";
            self.audit.record(device, &call, false, Some(error));
            return Err(RpcErrorObject::new(jsonrpc::INVALID_REQUEST, error));
        }
        let qualified = names::qualified(server, tool);
        let mut context = ToolCallContext::new(scope.clone(), server, DEFAULT_TOOL_TIMEOUT);
        // An app's call runs only on the upstream revision it was shown by.
        if let Some(revision) = revision {
            context = context.for_app_revision(revision);
        }
        let result = self
            .hub
            .call_tool(scope, &qualified, arguments, &context)
            .await;
        match result {
            Ok(result) => {
                self.hub
                    .audit_remote(&call, &Ok::<_, ShareError>(result.clone()));
                self.audit.record(device, &call, true, None);
                serde_json::to_value(result).map_err(|error| {
                    RpcErrorObject::new(jsonrpc::INTERNAL_ERROR, error.to_string())
                })
            }
            Err(error) => {
                let shared = ShareError::Upstream(UpstreamError::Unavailable(error.to_string()));
                self.hub.audit_remote(&call, &Err(shared));
                self.audit
                    .record(device, &call, false, Some(&error.to_string()));
                Err(hub_error(error))
            }
        }
    }
}

impl McpSessionProvider for McpService {
    fn prepare(&self, harness: HarnessKind, thread_id: &ThreadId) -> Option<McpSession> {
        let endpoint = self
            .endpoint
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        let issued = self.hub.issue_session(McpScope::harness(
            harness,
            self.hub.local_host().clone(),
            Some(thread_id.clone()),
        ));
        Some(McpSession {
            endpoint,
            token: issued.token,
        })
    }

    fn revoke_thread(&self, thread_id: &ThreadId) -> usize {
        self.hub.revoke_thread(thread_id)
    }

    fn touch_thread(&self, thread_id: &ThreadId) {
        self.hub.touch_thread(thread_id);
    }

    fn take_app_call(
        &self,
        thread_id: &ThreadId,
        name: &str,
        input: Option<&Value>,
    ) -> Option<rein_protocol::McpAppRef> {
        self.hub.take_app_call(thread_id, name, input)
    }
}

/// Adapter that writes owner-side remote calls to the daemon audit trail.
struct DaemonShareAudit {
    remote: Option<Arc<RemoteAudit>>,
}

impl DaemonShareAudit {
    fn record(&self, device: [u8; KEY_LEN], call: &ShareCall, allowed: bool, error: Option<&str>) {
        let Some(audit) = &self.remote else {
            return;
        };
        let mut origin = SessionOrigin::secure(device);
        origin.device_id = call.device_id.clone();
        audit.record(
            &origin,
            "mcp.remote_call",
            Some("mcp_tool"),
            Some(&names::qualified(&call.server, &call.tool)),
            json!({
                "machine": call.machine.as_str(),
                "server": call.server,
                "tool": call.tool,
                "allowed": allowed,
                "error": error,
            }),
        );
    }
}

impl ShareAudit for DaemonShareAudit {
    fn remote_call(&self, call: &ShareCall, allowed: bool, error: Option<&str>) {
        // The authenticated device key is recorded by the tunnel loop; policy
        // denials still reach the trail through this best-effort entry.
        if let Some(audit) = &self.remote {
            let mut origin = SessionOrigin::relay(call.device_id.clone(), None);
            origin.device_id = call.device_id.clone();
            audit.record(
                &origin,
                "mcp.remote_call",
                Some("mcp_tool"),
                Some(&names::qualified(&call.server, &call.tool)),
                json!({
                    "machine": call.machine.as_str(),
                    "server": call.server,
                    "tool": call.tool,
                    "allowed": allowed,
                    "error": error,
                }),
            );
        }
    }
}

/// Resolves a Noise key to `(machine, device id)` when `registry` lists it as a
/// peer daemon. Client keys, unknown keys and a missing registry give `None`.
pub(crate) fn verified_peer(
    registry: Option<&crate::remote::DeviceRegistry>,
    key: &[u8; KEY_LEN],
) -> Option<(HostId, String)> {
    let auth = registry?
        .authorization(key)
        .filter(|auth| auth.role == crate::remote::Role::Host)?;
    let machine = auth.machine?;
    let device_id = auth.device_id.unwrap_or_else(|| hex::encode(key));
    Some((machine, device_id))
}

fn hub_error(error: HubError) -> RpcErrorObject {
    match error {
        HubError::Upstream(UpstreamError::Rpc(error)) => error,
        // The peer maps it back to its own typed refusal (ADR-149).
        HubError::AppGone(server) => rein_mcp::apps::app_gone_error(&server),
        HubError::Tool(error) => RpcErrorObject::new(error.code, error.message),
        other => RpcErrorObject::new(jsonrpc::INTERNAL_ERROR, other.to_string()),
    }
}

fn reply_to_protocol(reply: McpReply) -> ResponseBody {
    match reply {
        McpReply::Servers(servers) => ResponseBody::McpServers { servers },
        McpReply::Server(server) => ResponseBody::McpServer { server },
        McpReply::Preview(preview) => ResponseBody::McpImportPreview { preview },
        McpReply::Imported(servers) => ResponseBody::McpServers { servers },
        McpReply::Resolved(Some(server)) => ResponseBody::McpServer { server },
        McpReply::Resolved(None) => ResponseBody::Ack,
        McpReply::Tools { server, tools } => ResponseBody::McpTools { server, tools },
        McpReply::Call(result) => ResponseBody::McpCall { result },
        McpReply::SyncStatus(status) => ResponseBody::McpSyncStatus { status },
        McpReply::SignIn(sign_in) => ResponseBody::McpSignIn { sign_in },
        McpReply::Ack => ResponseBody::Ack,
    }
}

/// Copies the legacy `McpList`/`McpUpsert`/`McpRemove` requests onto the
/// envelope that Phase 4 introduced.
pub fn legacy_request(request: ClientRequest) -> Option<McpRequest> {
    match request {
        ClientRequest::McpList => Some(McpRequest::ListServers),
        ClientRequest::McpUpsert { input } => Some(McpRequest::Upsert { input }),
        ClientRequest::McpRemove { name } => Some(McpRequest::Remove { name }),
        ClientRequest::Mcp { request } => Some(request),
        _ => None,
    }
}

/// Handles the daemon's `/mcp` POST route.
pub async fn http_post(state: McpServerState, headers: HeaderMap, body: Bytes) -> Response {
    state.handle_post(headers, body).await
}

/// Handles the daemon's `/mcp` GET route.
pub async fn http_get(state: McpServerState) -> Response {
    state.handle_get().await
}

/// Handles the daemon's `/mcp` DELETE route.
pub async fn http_delete(state: McpServerState, headers: HeaderMap) -> Response {
    state.handle_delete(headers).await
}

/// Re-exported for callers that build a tunnel to another daemon.
pub use tunnel::{TransportMcpTunnel, TunnelConnection};

/// The B-side tunnel, kept in a submodule so the owner code reads top to bottom.
mod tunnel {
    use super::*;

    /// Everything needed to dial another daemon's `/secure-mcp` route.
    #[derive(Clone)]
    pub struct TunnelConnection {
        /// Candidate paths to the owning daemon (LAN, tailnet, relay), probed
        /// by the multipath engine with the relay ranked last.
        pub paths: Vec<ClientPath>,
        /// This daemon's transport identity. The owner authenticates the
        /// tunnel by this key.
        pub identity: DeviceIdentity,
        /// The owning daemon's pinned X25519 key.
        pub daemon_public: [u8; 32],
        /// This daemon's host id, used by the owner's share policy.
        pub machine: HostId,
        /// Connect device id, when known.
        pub device_id: Option<String>,
    }

    /// A [`McpTunnel`] that carries JSON-RPC over the encrypted transport.
    pub struct TransportMcpTunnel {
        connection: TunnelConnection,
    }

    impl TransportMcpTunnel {
        /// Creates a tunnel factory.
        pub fn new(connection: TunnelConnection) -> Self {
            Self { connection }
        }
    }

    #[async_trait::async_trait]
    impl McpTunnel for TransportMcpTunnel {
        async fn open(&self, server: &str) -> Result<Arc<dyn TunnelSession>, UpstreamError> {
            let client = crate::mcp_peers::establish(
                self.connection.paths.clone(),
                &self.connection.identity,
                self.connection.daemon_public,
            )
            .await
            .map_err(UpstreamError::Unavailable)?;

            let handshake = json!({
                rein_protocol::legacy::LEGACY_MCP_TUNNEL_KEY: TUNNEL_HANDSHAKE,
                "server": server,
                "machine": self.connection.machine.as_str(),
                "device_id": self.connection.device_id,
            });
            client
                .send(AppFrame::text(handshake.to_string()))
                .await
                .map_err(|error| UpstreamError::Unavailable(error.to_string()))?;

            let session = Arc::new(TransportTunnelSession::start(client));
            Ok(session)
        }
    }

    struct TransportTunnelSession {
        outbound: mpsc::Sender<TunnelOutbound>,
        pending: TunnelPending,
        next_id: AtomicI64,
        reader: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    }

    type TunnelPending =
        Arc<tokio::sync::Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcErrorObject>>>>>;

    enum TunnelOutbound {
        Frame(AppFrame),
        Close,
    }

    impl TransportTunnelSession {
        fn start(mut client: Client) -> Self {
            let (outbound, mut rx) = mpsc::channel::<TunnelOutbound>(64);
            let pending: TunnelPending = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
            let reader_pending = Arc::clone(&pending);
            let reader = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        command = rx.recv() => {
                            match command {
                                Some(TunnelOutbound::Frame(frame)) => {
                                    if client.send(frame).await.is_err() {
                                        break;
                                    }
                                }
                                Some(TunnelOutbound::Close) | None => {
                                    client.close().await;
                                    break;
                                }
                            }
                        }
                        event = client.recv() => {
                            match event {
                                Some(ClientEvent::Frame(frame)) => {
                                    let Some(text) = frame.as_text() else { continue };
                                    let Ok(value) = serde_json::from_str::<Value>(text) else { continue };
                                    let (id, outcome) = match jsonrpc::parse_message(value) {
                                        Ok(Incoming::Response { id, result, error }) => {
                                            let outcome = match (result, error) {
                                                (Some(result), _) => Ok(result),
                                                (None, Some(error)) => Err(error),
                                                (None, None) => Err(RpcErrorObject::new(
                                                    jsonrpc::INTERNAL_ERROR,
                                                    "the remote hub sent an empty response",
                                                )),
                                            };
                                            (jsonrpc::numeric_id(&id), outcome)
                                        }
                                        _ => continue,
                                    };
                                    let Some(id) = id else { continue };
                                    if let Some(sender) = reader_pending.lock().await.remove(&id) {
                                        let _ = sender.send(outcome);
                                    }
                                }
                                Some(ClientEvent::Closed { reason }) => {
                                    tracing::debug!(%reason, "secure MCP tunnel closed");
                                    break;
                                }
                                Some(ClientEvent::Error { message, .. }) => {
                                    tracing::debug!(%message, "secure MCP tunnel error");
                                }
                                Some(ClientEvent::Status(_) | ClientEvent::Established(_)) => {}
                                None => break,
                            }
                        }
                    }
                }
                let mut pending = reader_pending.lock().await;
                for (_, sender) in pending.drain() {
                    let _ = sender.send(Err(RpcErrorObject::new(
                        jsonrpc::INTERNAL_ERROR,
                        "the secure MCP tunnel closed",
                    )));
                }
            });
            Self {
                outbound,
                pending,
                next_id: AtomicI64::new(1),
                reader: tokio::sync::Mutex::new(Some(reader)),
            }
        }
    }

    #[async_trait::async_trait]
    impl TunnelSession for TransportTunnelSession {
        async fn request(
            &self,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value, UpstreamError> {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (sender, receiver) = oneshot::channel();
            self.pending.lock().await.insert(id, sender);
            let message = jsonrpc::request(id, method, params);
            if self
                .outbound
                .send(TunnelOutbound::Frame(AppFrame::text(message.to_string())))
                .await
                .is_err()
            {
                self.pending.lock().await.remove(&id);
                return Err(UpstreamError::Unavailable(
                    "the secure MCP tunnel is closed".into(),
                ));
            }
            match tokio::time::timeout(timeout, receiver).await {
                Ok(Ok(Ok(value))) => Ok(value),
                Ok(Ok(Err(error))) => Err(UpstreamError::Rpc(error)),
                Ok(Err(_)) => Err(UpstreamError::Unavailable(
                    "the secure MCP tunnel dropped the request".into(),
                )),
                Err(_) => {
                    self.pending.lock().await.remove(&id);
                    Err(UpstreamError::Timeout)
                }
            }
        }

        async fn notify(&self, method: &str, params: Value) -> Result<(), UpstreamError> {
            let message = jsonrpc::notification(method, params);
            self.outbound
                .send(TunnelOutbound::Frame(AppFrame::text(message.to_string())))
                .await
                .map_err(|_| UpstreamError::Unavailable("the secure MCP tunnel is closed".into()))
        }

        async fn shutdown(&self) {
            let _ = self.outbound.send(TunnelOutbound::Close).await;
            // Let the reader close the transport before it exits. Aborting
            // first would kill the socket instead of closing it, and the owner
            // would keep waiting on a tunnel the caller already left.
            let Some(mut reader) = self.reader.lock().await.take() else {
                return;
            };
            if tokio::time::timeout(Duration::from_secs(2), &mut reader)
                .await
                .is_err()
            {
                reader.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_requests_map_onto_the_envelope() {
        assert!(matches!(
            legacy_request(ClientRequest::McpList),
            Some(McpRequest::ListServers)
        ));
    }

    #[test]
    fn responses_map_to_protocol_variants() {
        assert!(matches!(
            reply_to_protocol(McpReply::Ack),
            ResponseBody::Ack
        ));
    }

    /// Signed out for good: sync opens and waits, and never reaches out.
    struct SignedOut;

    #[async_trait::async_trait]
    impl rein_mcp::sync::McpSyncApi for SignedOut {
        fn session(&self) -> Option<String> {
            None
        }

        fn account(&self, _session: &str) -> Option<rein_mcp::sync::SyncAccount> {
            None
        }

        async fn devices(
            &self,
            _session: &str,
        ) -> Result<Vec<rein_mcp::sync::SyncDevice>, rein_mcp::sync::SyncError> {
            Err(rein_mcp::sync::SyncError::Off)
        }

        async fn library_sync(
            &self,
            _session: &str,
        ) -> Result<rein_protocol::library_sync::LibrarySwitch, rein_mcp::sync::SyncError> {
            Err(rein_mcp::sync::SyncError::Off)
        }

        async fn push(
            &self,
            _session: &str,
            _request: rein_protocol::McpSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::McpSyncPushResponse, rein_mcp::sync::SyncError> {
            Err(rein_mcp::sync::SyncError::Off)
        }

        async fn pull(
            &self,
            _session: &str,
            _request: rein_protocol::McpSyncPull,
        ) -> Result<rein_protocol::McpSyncPullResponse, rein_mcp::sync::SyncError> {
            Err(rein_mcp::sync::SyncError::Off)
        }
    }

    /// Review round 8 (DeepSeek P2 mcp.rs:203): two starts at once open
    /// and run one sync. Before, both opened one and spawned its loop, and
    /// the loser's loop ran on, detached, over the same tables.
    #[tokio::test]
    async fn two_starts_at_once_run_one_sync() {
        let data = tempfile::tempdir().expect("data dir");
        let config = Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: crate::remote::TailscaleMode::Auto,
            network_access: None,
            network_port: 0,
        };
        let service = McpService::open(&config, HostId::new("host_test"), None, None)
            .await
            .expect("service");
        let api: Arc<dyn rein_mcp::sync::McpSyncApi> = Arc::new(SignedOut);
        let (first, second) = tokio::join!(
            service.start_sync(Arc::clone(&api), [7; KEY_LEN]),
            service.start_sync(Arc::clone(&api), [7; KEY_LEN]),
        );
        let (first, second) = (first.expect("first"), second.expect("second"));
        assert!(Arc::ptr_eq(&first, &second));
        drop((first, second));
        // This test's handle and the one sync's: nothing else holds the API.
        assert_eq!(Arc::strong_count(&api), 2);
        service.shutdown().await;
    }

    #[test]
    fn a_failed_revocation_is_an_internal_failure_not_not_found() {
        let storage = revoke_error(OAuthError::Storage("disk is full".into()));
        assert_eq!(storage.code, rein_protocol::ProtoErrorCode::Internal);
        let missing = revoke_error(OAuthError::NotFound("no such client".into()));
        assert_eq!(missing.code, rein_protocol::ProtoErrorCode::NotFound);
    }
}
