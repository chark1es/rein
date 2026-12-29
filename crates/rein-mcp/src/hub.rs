//! The hub: one object that owns the registry, the providers, the upstream
//! manager and the per-session tokens.
//!
//! The HTTP endpoint in [`crate::server`] and the daemon's protocol handlers are
//! both thin adapters over this type. Keeping the policy here means the local
//! UI, a harness session and a remote machine all see the same enable matrix,
//! the same namespacing and the same share rules.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, HostId, McpCaller, McpConflictResolution, McpEnabledMatrix, McpImportPreview,
    McpRequest, McpSecretInput, McpServerInput, McpServerStatusKind, McpServerView, McpSharePolicy,
    McpSignIn, McpSignInState, McpToolInfo, McpTransportInput, McpTransportView, ProtoError,
    ProtoErrorCode,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, watch};

use crate::import::{self, ImportError, ImportedServer, ImportedTransport};
use crate::names::{self, NameError};
use crate::oauth::{ServerAuth, SignInError, SignIns};
use crate::provider::{ProviderRegistry, ToolCallContext, ToolError, ToolProvider};
use crate::registry::{
    RegistryError, RegistryStore, ServerRecord, ShareRecord, StoredSecret, StoredTransport,
};
use crate::secrets::{SecretError, SecretStore, secret_id};
use crate::session::{AuthorizedSession, IssuedToken, McpScope, McpSessionRegistry};
use crate::sharing::{ApprovalFilter, ConfirmationGate, McpTunnel, ShareCall};
use crate::types::{CallToolResult, PromptMessage, ResourceContents, ToolDefinition};
use crate::upstream::{
    UpstreamConfig, UpstreamError, UpstreamEvent, UpstreamLimits, UpstreamManager,
};

/// A hub failure.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    /// The registry failed.
    #[error(transparent)]
    Registry(#[from] RegistryError),
    /// The secret store failed.
    #[error(transparent)]
    Secret(#[from] SecretError),
    /// A name was invalid.
    #[error(transparent)]
    Name(#[from] NameError),
    /// A native configuration could not be read.
    #[error(transparent)]
    Import(#[from] ImportError),
    /// An upstream failed.
    #[error(transparent)]
    Upstream(#[from] UpstreamError),
    /// A tool/provider failed at the protocol level.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// A sign-in could not be started or finished (ADR-265).
    #[error(transparent)]
    SignIn(#[from] SignInError),
    /// The request was malformed.
    #[error("{0}")]
    Invalid(String),
    /// Nothing is configured under that name.
    #[error("no MCP server named \"{0}\" is configured")]
    NotFound(String),
    /// A name collision.
    #[error("an MCP server named \"{0}\" already exists")]
    Conflict(String),
    /// An editor's save named a server that changed since it opened: it was
    /// renamed, or given another transport or secret value, elsewhere.
    #[error("\"{0}\" was changed somewhere else after you opened it")]
    Changed(String),
    /// An MCP App's server has its apps turned off on this computer, under
    /// the server's current name (ADR-149).
    #[error("MCP Apps are off for \"{0}\" on this computer")]
    AppsOff(String),
    /// The server that showed an MCP App is gone or was replaced: removed,
    /// given another endpoint, or shared again as another server (ADR-149).
    #[error("\"{0}\" is not the server that showed this app any more")]
    AppGone(String),
}

impl HubError {
    /// Converts to the wire error the UI displays.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::Name(error) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                error.to_string(),
                "Server names must match [a-z0-9][a-z0-9_-]*, must not contain __, and \"rein\" is reserved",
            ),
            Self::Invalid(message) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                message,
                "Fix the request payload and retry",
            ),
            Self::NotFound(message) => ProtoError::new(
                ProtoErrorCode::NotFound,
                message,
                "Refresh the MCP server list",
            ),
            error @ Self::Conflict(_) => ProtoError::new(
                ProtoErrorCode::Conflict,
                error.to_string(),
                "Choose a different name or remove the existing server first",
            ),
            error @ Self::Changed(_) => ProtoError::new(
                ProtoErrorCode::Conflict,
                error.to_string(),
                "Reload the server and make your change again",
            ),
            // Both app refusals are `conflict`s the client shows as a quiet
            // line, never as a failure to retry (ADR-149).
            error @ Self::AppsOff(_) => ProtoError::new(
                ProtoErrorCode::Conflict,
                error.to_string(),
                "Turn them on in Settings → Tools → MCP servers to show this app",
            ),
            error @ Self::AppGone(_) => ProtoError::new(
                ProtoErrorCode::Conflict,
                error.to_string(),
                "Run the tool again to show its app",
            ),
            Self::Registry(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.to_string(),
                "Retry the request",
            ),
            Self::Secret(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.to_string(),
                "Check the daemon's keychain access",
            ),
            Self::Import(error) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                error.to_string(),
                "Check that the harness configuration file is valid",
            ),
            Self::Upstream(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.to_string(),
                "Check the server's status and retry",
            ),
            Self::SignIn(error) => {
                ProtoError::plain(ProtoErrorCode::InvalidRequest, error.to_string())
            }
            Self::Tool(error) => ProtoError::new(
                ProtoErrorCode::Internal,
                error.message,
                "Retry the call or inspect the server's logs",
            ),
        }
    }
}

/// What MCP sync between the account's machines (ADR-136) adds to the
/// hub. The hub holds it weakly: sync owns the hub, not the other way round.
#[async_trait::async_trait]
pub trait SyncHook: Send + Sync {
    /// The person changed (or removed) the server with this id on this
    /// machine. Called with the hub's edit lock held, after the write.
    async fn local_change(&self, server_id: &str);
    /// Adds what sync knows to listed servers ("from another machine",
    /// waiting for secrets), and appends the synced servers still waiting
    /// for their secrets.
    async fn annotate(&self, views: &mut Vec<McpServerView>);
    /// Where sync stands, with its conflicts.
    async fn status(&self) -> rein_protocol::McpSyncStatus;
    /// Answers "Send MCP secrets to …?": trusts (or declines) the
    /// machine's key, when it still has the fingerprint the person saw.
    async fn confirm(&self, device_id: &str, fingerprint: &str, send: bool)
    -> Result<(), HubError>;
    /// Settles one conflict.
    async fn resolve(
        &self,
        conflict_id: &str,
        resolution: rein_protocol::McpSyncResolution,
    ) -> Result<(), HubError>;
}

/// A runtime change the daemon forwards to its clients.
#[derive(Clone, Debug)]
pub enum HubEvent {
    /// One server's status changed.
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
    /// One tool call passed through the hub.
    ToolCalled {
        /// Server namespace.
        server: String,
        /// Unqualified tool name.
        tool: String,
        /// Fully qualified name.
        qualified_name: String,
        /// Who called it.
        caller: McpCaller,
        /// Whether it succeeded.
        ok: bool,
        /// Round trip in milliseconds.
        duration_ms: u64,
        /// Redacted error.
        error: Option<String>,
        /// When it returned.
        at: chrono::DateTime<Utc>,
    },
    /// A server's tool list is stale.
    ToolsChanged {
        /// Server name.
        server: String,
    },
    /// A shared tool call is waiting for the owner's decision (ADR-037).
    ShareApprovalRequested {
        /// What the owner is asked to approve.
        approval: rein_protocol::McpShareApproval,
    },
    /// A pending shared tool call was answered, expired or cancelled.
    ShareApprovalResolved {
        /// Approval that is no longer pending.
        approval_id: String,
        /// What happened to it.
        decision: rein_protocol::ApprovalDecision,
    },
    /// One server's MCP Apps were turned on or off (ADR-149).
    AppsChanged {
        /// Server name.
        server: String,
        /// The server's identity (see [`McpHub::server_identity`]), which a
        /// rename keeps, so an open app finds its server under a new name.
        server_id: Option<String>,
        /// Whether its apps render now.
        enabled: bool,
    },
    /// MCP sync moved on (ADR-136); the server list may have changed too.
    SyncChanged {
        /// Where sync stands now.
        status: rein_protocol::McpSyncStatus,
    },
}

/// A local server's identity (ADR-149): its registry id and its persisted
/// upstream revision ([`ServerRecord::revision`]), which a new endpoint or
/// value changes and a rename keeps.
fn local_identity(record: &ServerRecord) -> String {
    format!("{}#{}", record.id, record.revision)
}

/// A shared server's identity (ADR-149): the computer that owns it, its name
/// there and the owner's upstream revision.
fn remote_identity_of(machine: &HostId, remote: &str, revision: &str) -> String {
    format!("remote:{machine}/{remote}#{revision}")
}

/// The key a local server's MCP Apps switch is saved under (ADR-149): its
/// registry id, so a rename keeps the switch and a server added later under
/// the name starts with apps on.
fn local_switch(record: &ServerRecord) -> String {
    crate::registry::local_apps_key(&record.id)
}

/// The key a shared server's MCP Apps switch is saved under (ADR-149): the
/// computer that owns it and its name there. Never the alias it is bound
/// under here, which another server may take, nor the revision, so the
/// switch outlasts a rebind and a new upstream on the owner.
fn remote_switch(machine: &HostId, remote: &str) -> String {
    format!("remote:{machine}/{remote}")
}

/// The revision part of an identity.
fn identity_revision(identity: &str) -> Option<&str> {
    identity
        .rsplit_once('#')
        .map(|(_, revision)| revision)
        .filter(|revision| !revision.is_empty())
}

/// An upstream failure on an app's request, with "the upstream is not the
/// revision the app was shown by" (here or on the owner) as the typed
/// [`HubError::AppGone`].
fn app_upstream_error(server: &str, error: UpstreamError) -> HubError {
    match error {
        UpstreamError::Rpc(error) if error.code == crate::apps::APP_GONE_CODE => {
            HubError::AppGone(server.to_owned())
        }
        other => HubError::Upstream(other),
    }
}

/// Where a qualified tool lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolSource {
    /// An in-process provider, by namespace and registration index.
    Provider {
        /// Namespace the provider exposes tools under.
        namespace: String,
        /// Position in that namespace's provider list.
        index: usize,
    },
    /// A configured upstream server, by name.
    Upstream(String),
}

/// One model-visible tool.
#[derive(Clone, Debug)]
pub struct ResolvedTool {
    /// Fully qualified name.
    pub qualified: String,
    /// Namespace (server or provider).
    pub server: String,
    /// Unqualified tool name.
    pub tool: String,
    /// Definition sent to the client.
    pub definition: ToolDefinition,
    /// Where to execute it.
    pub source: ToolSource,
    revision: Option<String>,
}

/// Finish in any order, then allocate names in registry order. A stalled
/// server must not hold a slot after the discovery deadline.
async fn discover<T, F: std::future::Future<Output = T>>(
    reads: Vec<F>,
    limit: std::time::Duration,
) -> Vec<T> {
    use futures::StreamExt;
    let deadline = tokio::time::Instant::now() + limit;
    let mut pending = futures::stream::iter(reads.into_iter().enumerate())
        .map(|(index, read)| async move { (index, read.await) })
        .buffer_unordered(4);
    let mut done = Vec::new();
    while let Ok(Some(answer)) = tokio::time::timeout_at(deadline, pending.next()).await {
        done.push(answer);
    }
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, answer)| answer).collect()
}

/// The server an app request reaches (ADR-149).
struct AppServer {
    /// Its current name.
    name: String,
    /// Its identity, as journaled with the app.
    identity: String,
    /// The upstream revision the app was shown by. Every request the app
    /// makes carries it, and the upstream that would serve it (here, or the
    /// owner of a shared server) refuses it under another revision.
    revision: String,
}

struct RemoteBinding {
    machine: HostId,
    /// The server's name on its owner (the binding's own name is an alias
    /// when a server here already has that name).
    remote: String,
    tunnel: Arc<dyn McpTunnel>,
    /// The owner's upstream revision for the server (ADR-149), or a fresh
    /// one per binding when the owner is too old to send it.
    revision: String,
}

/// The daemon-wide MCP hub.
pub struct McpHub {
    local_host: HostId,
    registry: Arc<dyn RegistryStore>,
    secrets: Arc<dyn SecretStore>,
    /// The sign-ins of the servers that need OAuth (ADR-265).
    sign_ins: SignIns,
    upstreams: Arc<UpstreamManager>,
    sessions: Arc<McpSessionRegistry>,
    providers: RwLock<ProviderRegistry>,
    events: broadcast::Sender<HubEvent>,
    endpoint: Mutex<Option<String>>,
    remotes: RwLock<BTreeMap<String, RemoteBinding>>,
    /// Bumped whenever a share grant is added, changed or removed, so the
    /// daemon can push the new grant set to the machines it affects.
    grants: watch::Sender<u64>,
    /// The daemon's approval gate, when it registered one. A grant change
    /// cancels the cards it invalidates so no answer can run a revoked call.
    share_gate: RwLock<Option<Arc<dyn ConfirmationGate>>>,
    bridge: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Serialises every change to the configured servers: the person's
    /// edits here and what sync applies from another machine (ADR-136), so
    /// neither writes over the other unseen.
    edit: Mutex<()>,
    /// MCP sync, when the daemon runs it.
    sync: RwLock<Option<std::sync::Weak<dyn SyncHook>>>,
    /// App calls waiting for their harness to report them (ADR-149).
    app_calls: crate::apps::AppCallLog,
    /// App documents fetched for a client, kept while it reads their parts.
    app_documents: crate::apps::DocumentCache,
}

impl McpHub {
    /// Opens the hub over durable storage and restores the configured servers.
    pub async fn open(
        local_host: HostId,
        registry: Arc<dyn RegistryStore>,
        secrets: Arc<dyn SecretStore>,
        limits: UpstreamLimits,
    ) -> Result<Self, HubError> {
        let upstreams = Arc::new(UpstreamManager::new(limits));
        let (events, _) = broadcast::channel(512);
        let hub = Self {
            local_host,
            registry,
            sign_ins: SignIns::new(Arc::clone(&secrets)),
            secrets,
            upstreams,
            sessions: Arc::new(McpSessionRegistry::new()),
            providers: RwLock::new(ProviderRegistry::new()),
            events,
            endpoint: Mutex::new(None),
            remotes: RwLock::new(BTreeMap::new()),
            grants: watch::channel(0).0,
            share_gate: RwLock::new(None),
            bridge: std::sync::Mutex::new(None),
            edit: Mutex::new(()),
            sync: RwLock::new(None),
            app_calls: crate::apps::AppCallLog::default(),
            app_documents: crate::apps::DocumentCache::default(),
        };
        hub.reload().await;
        Ok(hub)
    }

    /// Starts forwarding upstream lifecycle events. Call once, after wrapping
    /// the hub in an `Arc`.
    pub fn start(self: &Arc<Self>) {
        let mut receiver = self.upstreams.subscribe();
        let hub = Arc::clone(self);
        let handle = tokio::spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => hub.forward_upstream(event).await,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "the MCP hub fell behind upstream events");
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        *self
            .bridge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    async fn forward_upstream(&self, event: UpstreamEvent) {
        match event {
            UpstreamEvent::Status {
                server,
                status,
                tool_count,
                message,
                sign_in,
                at,
            } => {
                let _ = self.events.send(HubEvent::Status {
                    server,
                    status,
                    tool_count,
                    message,
                    sign_in,
                    at,
                });
            }
            UpstreamEvent::ToolsChanged { server } => {
                self.upstreams.invalidate_tools(&server).await;
                let _ = self.events.send(HubEvent::ToolsChanged { server });
            }
            UpstreamEvent::ResourcesChanged { server } => {
                self.upstreams.invalidate_resources(&server).await;
            }
            UpstreamEvent::PromptsChanged { server } => {
                self.upstreams.invalidate_prompts(&server).await;
            }
        }
    }

    /// Registers an in-process provider (the built-in tools and future
    /// subagent tools plug in here).
    pub fn register_provider(&self, provider: Arc<dyn ToolProvider>) {
        self.providers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .register(provider);
    }

    /// A stable snapshot of the registered providers.
    fn provider_snapshot(&self) -> Vec<(String, usize, Arc<dyn ToolProvider>)> {
        let providers = self
            .providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut snapshot: Vec<(String, usize, Arc<dyn ToolProvider>)> = providers
            .namespaces()
            .flat_map(|namespace| {
                providers
                    .for_namespace(namespace)
                    .into_iter()
                    .enumerate()
                    .map(move |(index, provider)| (namespace.to_owned(), index, provider))
            })
            .collect();
        snapshot.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
        snapshot
    }

    fn provider(&self, namespace: &str, index: usize) -> Option<Arc<dyn ToolProvider>> {
        self.providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .for_namespace(namespace)
            .into_iter()
            .nth(index)
    }

    /// This machine's id.
    pub fn local_host(&self) -> &HostId {
        &self.local_host
    }

    /// The session registry.
    pub fn sessions(&self) -> Arc<McpSessionRegistry> {
        Arc::clone(&self.sessions)
    }

    /// The upstream manager (diagnostics and sharing).
    pub fn upstreams(&self) -> Arc<UpstreamManager> {
        Arc::clone(&self.upstreams)
    }

    /// A sender for the hub's transient event stream. The daemon's approval
    /// gate publishes through it so approval cards share the MCP forwarder.
    pub fn event_sender(&self) -> broadcast::Sender<HubEvent> {
        self.events.clone()
    }

    /// Subscribes to status and audit events.
    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    /// Sets the loopback endpoint injected into harness sessions.
    pub async fn set_endpoint(&self, endpoint: impl Into<String>) {
        *self.endpoint.lock().await = Some(endpoint.into());
    }

    /// The endpoint injected into harness sessions, once bound.
    pub async fn endpoint(&self) -> Option<String> {
        self.endpoint.lock().await.clone()
    }

    /// Durable server and share storage, for the daemon's `/secure-mcp`
    /// authorizer.
    pub fn registry(&self) -> Arc<dyn RegistryStore> {
        Arc::clone(&self.registry)
    }

    /// The secret store values live in.
    pub fn secrets(&self) -> Arc<dyn SecretStore> {
        Arc::clone(&self.secrets)
    }

    /// Attaches MCP sync (ADR-136).
    pub fn set_sync(&self, hook: std::sync::Weak<dyn SyncHook>) {
        *self
            .sync
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    fn sync_hook(&self) -> Option<Arc<dyn SyncHook>> {
        self.sync
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
    }

    /// Holds every change to the configured servers off until dropped.
    /// Sync takes it to read a consistent snapshot and to apply another
    /// machine's change ([`Self::stage_synced`], [`Self::remove_synced`]).
    pub async fn edit_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.edit.lock().await
    }

    /// Writes the secret values a server sync brings names (keyed `env/NAME`
    /// or `header/NAME`) under the references `record` names, which sync
    /// makes new for every write so the values a server runs with are never
    /// overwritten in place (ADR-136): the first step of applying it. The
    /// caller then
    /// commits the registry row together with its sync row
    /// ([`crate::sync_store::SyncStore::commit_record`]) and calls
    /// [`Self::synced_committed`]. A value the record names and `values`
    /// lacks refuses the whole step. The caller holds [`Self::edit_lock`].
    pub fn stage_synced(
        &self,
        record: &ServerRecord,
        values: &BTreeMap<String, String>,
    ) -> Result<(), HubError> {
        // Every value is found before any is written: a packet that lacks
        // one overwrites nothing, so the server keeps its values whole.
        let mut writes = Vec::new();
        for secret in record.transport.secrets() {
            let key = format!("{}/{}", secret_kind(&record.transport), secret.name);
            let Some(value) = values.get(&key) else {
                return Err(HubError::Invalid(format!(
                    "the synced secret for \"{}\" is missing",
                    secret.name
                )));
            };
            writes.push((&secret.secret_id, value));
        }
        for (secret_id, value) in writes {
            self.secrets.put(secret_id, value)?;
        }
        Ok(())
    }

    /// After sync committed `record` in place of `previous` (the same id
    /// before, or the server it replaced): (re)starts it with the values
    /// just committed. Without a moment where neither runs or a value is
    /// lost (ADR-136 rule 4): the new values were written first under
    /// references of their own and the rows swapped in one transaction; sync
    /// deletes the old values after this, and keeps any the secret store
    /// will not delete for a later sweep, so the server never goes on
    /// running with the old values because they could not be deleted
    /// (review round 6). It runs with `values`, the values just staged and
    /// committed (keyed `env/NAME` or `header/NAME`), not with what the
    /// secret store gives back now: a keychain that fails a read right after
    /// the commit never leaves the server stopped, or on the old token, with
    /// its revision recorded and nothing left to retry (review round 7). When
    /// `values` lacks one the record names (never, from sync) the server
    /// stops rather than run with the old ones.
    pub async fn synced_committed(
        &self,
        previous: Option<&ServerRecord>,
        record: &ServerRecord,
        values: &BTreeMap<String, String>,
    ) -> Result<(), HubError> {
        let replaced = previous.is_some_and(|previous| {
            previous.id != record.id || local_identity(previous) != local_identity(record)
        });
        if let Some(previous) = previous {
            if previous.id != record.id {
                self.sign_ins.for_server(&previous.id, None);
            }
            if previous.name != record.name {
                self.upstreams.remove(&previous.name).await;
            }
            if replaced {
                self.app_documents.forget_server(&local_identity(previous));
            }
        }
        let kind = secret_kind(&record.transport);
        let config = config_of(
            record,
            |stored| {
                stored
                    .iter()
                    .map(|secret| {
                        values
                            .get(&format!("{kind}/{}", secret.name))
                            .map(|value| (secret.name.clone(), value.clone()))
                            .ok_or_else(|| {
                                HubError::Invalid(format!(
                                    "the synced secret for \"{}\" is missing",
                                    secret.name
                                ))
                            })
                    })
                    .collect()
            },
            &self.sign_ins,
        );
        let activated = match config {
            Ok(config) => {
                self.upstreams
                    .upsert_at(record.name.clone(), config, Some(record.revision.clone()))
                    .await;
                Ok(())
            }
            Err(error) => {
                self.upstreams.remove(&record.name).await;
                Err(error)
            }
        };
        // Another endpoint, or a rename, is news for the computers it is
        // shared with (ADR-149), told only now that it is committed and runs.
        if replaced || previous.is_some_and(|previous| previous.name != record.name) {
            self.grants.send_modify(|version| *version += 1);
        }
        activated
    }

    /// Removes the server with this id the way [`Self::remove`] does, for
    /// sync: no change is reported back. The caller holds
    /// [`Self::edit_lock`]. Returns its name when it existed.
    pub async fn remove_synced(&self, server_id: &str) -> Result<Option<String>, HubError> {
        let Some(record) = self
            .registry
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == server_id)
        else {
            return Ok(None);
        };
        self.remove_record(&record).await?;
        Ok(Some(record.name))
    }

    async fn remove_record(&self, record: &ServerRecord) -> Result<(), HubError> {
        // A server that has none is not kept by a store that does not answer.
        if sign_in_url(&record.transport).is_some() {
            self.sign_ins.delete(&record.id)?;
        }
        for secret in record.transport.secrets() {
            self.secrets.delete(&secret.secret_id)?;
        }
        self.registry.remove_shares_for(&record.id).await?;
        self.registry.remove(&record.id).await?;
        // Also one that ended while it was being removed.
        self.sign_ins.for_server(&record.id, None);
        // The apps switch is this computer's choice about this server; it
        // goes with it (one added later has another id, so starts on).
        self.registry
            .set_apps_off(&local_switch(record), false)
            .await?;
        self.app_documents.forget_server(&local_identity(record));
        // Every grant for the server is gone; so is every card waiting on one.
        self.invalidate_approvals(&ApprovalFilter::server(record.name.clone()));
        // A shared server stays bound under its name if one with the name is
        // bound from another computer; this computer's upstream goes.
        self.upstreams.remove(&record.name).await;
        self.restore_shadowed_binding(&record.name).await;
        // The computers it was shared with hear of it once it is gone.
        self.grants.send_modify(|version| *version += 1);
        Ok(())
    }

    /// Reads the secret values of a record, keyed `env/NAME` or
    /// `header/NAME`; `None` when one of them is missing here.
    pub fn secret_values(
        &self,
        record: &ServerRecord,
    ) -> Result<Option<BTreeMap<String, String>>, HubError> {
        let kind = secret_kind(&record.transport);
        let mut values = BTreeMap::new();
        for secret in record.transport.secrets() {
            match self.secrets.get(&secret.secret_id)? {
                Some(value) => {
                    values.insert(format!("{kind}/{}", secret.name), value);
                }
                None => return Ok(None),
            }
        }
        Ok(Some(values))
    }

    /// Tells sync the person changed this server here.
    async fn changed(&self, server_id: &str) {
        if let Some(hook) = self.sync_hook() {
            hook.local_change(server_id).await;
        }
    }

    /// Mints a token for one harness session.
    pub fn issue_session(&self, scope: McpScope) -> IssuedToken {
        self.sessions.issue(scope)
    }

    /// Validates a bearer token.
    pub fn authorize(&self, token: &str) -> Option<AuthorizedSession> {
        self.sessions.authorize(token)
    }

    /// Revokes every token belonging to a thread.
    pub fn revoke_thread(&self, thread_id: &rein_protocol::ThreadId) -> usize {
        self.sessions.revoke_thread(thread_id)
    }

    /// Keeps a thread's tokens alive: it just started a turn (ADR-224).
    pub fn touch_thread(&self, thread_id: &rein_protocol::ThreadId) -> usize {
        self.sessions.touch_thread(thread_id)
    }

    /// Rebuilds the upstream manager from the registry and remote bindings.
    pub async fn reload(&self) {
        let records = match self.registry.list().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(%error, "could not load MCP servers");
                return;
            }
        };
        let mut configs = BTreeMap::new();
        for record in &records {
            match self.resolve_config(record).await {
                Ok(Some(config)) => {
                    configs.insert(record.name.clone(), (config, Some(record.revision.clone())));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(server = %record.name, %error, "skipping an unresolvable MCP server");
                }
            }
        }
        let remotes: Vec<(String, HostId, Arc<dyn McpTunnel>, String)> = {
            let remotes = self
                .remotes
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remotes
                .iter()
                .map(|(name, binding)| {
                    (
                        name.clone(),
                        binding.machine.clone(),
                        Arc::clone(&binding.tunnel),
                        binding.revision.clone(),
                    )
                })
                .collect()
        };
        for (name, machine, tunnel, revision) in remotes {
            // A server configured here keeps its name (ADR-149).
            if configs.contains_key(&name) {
                continue;
            }
            configs.insert(
                name.clone(),
                (UpstreamConfig::Remote { machine, tunnel }, Some(revision)),
            );
        }
        self.upstreams.replace_at(configs).await;
    }

    async fn resolve_config(
        &self,
        record: &ServerRecord,
    ) -> Result<Option<UpstreamConfig>, HubError> {
        let secrets = Arc::clone(&self.secrets);
        let resolve = |stored: &[StoredSecret]| -> Result<BTreeMap<String, String>, HubError> {
            let mut values = BTreeMap::new();
            for secret in stored {
                match secrets.get(&secret.secret_id)? {
                    Some(value) => {
                        values.insert(secret.name.clone(), value);
                    }
                    None => {
                        return Err(HubError::Invalid(format!(
                            "the secret for \"{}\" is missing",
                            secret.name
                        )));
                    }
                }
            }
            Ok(values)
        };
        config_of(record, resolve, &self.sign_ins).map(Some)
    }

    /// Registers a server that lives on another machine, from an owner that
    /// does not say which upstream it is.
    pub async fn register_remote(
        &self,
        name: impl Into<String>,
        machine: HostId,
        tunnel: Arc<dyn McpTunnel>,
    ) {
        let name = name.into();
        self.register_shared(name.clone(), machine, name, None, tunnel)
            .await;
    }

    /// Registers server `remote` of another computer under `name` here, with
    /// the owner's upstream `revision` for it (ADR-149). Registering a name
    /// again replaces its binding, so the apps the old one showed stop.
    ///
    /// Never over a server configured here: a name one already has is
    /// refused (returns `false`), and the caller binds the share under a
    /// free alias instead.
    ///
    /// Without a revision (an owner too old to send one) each binding gets a
    /// fresh one: an app then lasts as long as the binding does.
    pub async fn register_shared(
        &self,
        name: impl Into<String>,
        machine: HostId,
        remote: impl Into<String>,
        revision: Option<String>,
        tunnel: Arc<dyn McpTunnel>,
    ) -> bool {
        let name = name.into();
        // The edit lock keeps a local write from taking the name between
        // the check and the binding.
        let _edit = self.edit.lock().await;
        if matches!(self.registry.get(&name).await, Ok(Some(_)) | Err(_)) {
            tracing::warn!(%name, %machine, "not binding a shared MCP server over one configured here");
            return false;
        }
        let revision = revision
            .filter(|revision| !revision.is_empty())
            .unwrap_or_else(|| format!("b{}", uuid::Uuid::now_v7().simple()));
        {
            let mut remotes = self
                .remotes
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remotes.insert(
                name.clone(),
                RemoteBinding {
                    machine: machine.clone(),
                    remote: remote.into(),
                    tunnel: Arc::clone(&tunnel),
                    revision: revision.clone(),
                },
            );
        }
        self.upstreams
            .upsert_at(
                name,
                UpstreamConfig::Remote { machine, tunnel },
                Some(revision),
            )
            .await;
        true
    }

    /// Drops a remote binding and stops its tunnel. Returns whether it
    /// existed. A server configured here under the same name keeps running.
    pub async fn unregister_remote(&self, name: &str) -> bool {
        let _edit = self.edit.lock().await;
        let existed = self
            .remotes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(name)
            .is_some();
        if existed && !matches!(self.registry.get(name).await, Ok(Some(_)) | Err(_)) {
            self.upstreams.remove(name).await;
        }
        existed
    }

    /// Binds a shared server again under `name` once the server configured
    /// here under it is gone.
    async fn restore_shadowed_binding(&self, name: &str) {
        let binding = self
            .remotes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .map(|binding| {
                (
                    binding.machine.clone(),
                    Arc::clone(&binding.tunnel),
                    binding.revision.clone(),
                )
            });
        if let Some((machine, tunnel, revision)) = binding {
            self.upstreams
                .upsert_at(
                    name,
                    UpstreamConfig::Remote { machine, tunnel },
                    Some(revision),
                )
                .await;
        }
    }

    /// Whether a locally configured server already uses `name`.
    pub async fn has_local_server(&self, name: &str) -> bool {
        let name = names::normalise_server_name(name);
        matches!(self.registry.get(&name).await, Ok(Some(_)))
    }

    /// The owner's upstream revision for the remote binding `name`.
    pub fn remote_revision(&self, name: &str) -> Option<String> {
        self.remotes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .map(|binding| binding.revision.clone())
    }

    /// The computer and the server name there that the remote binding
    /// `name` reaches.
    pub fn remote_owner(&self, name: &str) -> Option<(HostId, String)> {
        self.remotes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .map(|binding| (binding.machine.clone(), binding.remote.clone()))
    }

    /// The upstream revision server `name` runs here now (ADR-149).
    pub async fn upstream_revision(&self, name: &str) -> Option<String> {
        self.upstreams.revision(name).await
    }

    /// Whether `name` is a remote binding (not a local server).
    pub fn is_remote(&self, name: &str) -> bool {
        self.remotes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(name)
    }

    /// Every configured server plus remote bindings, with runtime status.
    pub async fn list_servers(&self) -> Result<Vec<McpServerView>, HubError> {
        let records = self.registry.list().await?;
        let shares = self.registry.list_shares().await?;
        let mut views = Vec::with_capacity(records.len());
        for record in &records {
            views.push(self.view_for(record, &shares).await);
        }
        let remote_names: Vec<(String, HostId)> = {
            let remotes = self
                .remotes
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remotes
                .iter()
                .filter(|(name, _)| !records.iter().any(|record| &record.name == *name))
                .map(|(name, binding)| (name.clone(), binding.machine.clone()))
                .collect()
        };
        for (name, machine) in remote_names {
            let status = self.upstreams.status(&name).await;
            views.push(McpServerView {
                id: format!("remote:{name}"),
                name: name.clone(),
                transport: McpTransportView::Http {
                    url: format!("rein-remote://{machine}/{name}"),
                    header_keys: Vec::new(),
                },
                tags: Vec::new(),
                enabled: McpEnabledMatrix::default(),
                status: status.status,
                tool_count: status.tool_count,
                last_error: status.last_error,
                runs_on: Some(machine),
                shared_to: Vec::new(),
                imported_from: None,
                updated_at: Utc::now(),
                sync: None,
                apps_enabled: self.apps_enabled(&name).await,
                revision: None,
                sign_in: None,
            });
        }
        if let Some(hook) = self.sync_hook() {
            hook.annotate(&mut views).await;
        }
        views.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(views)
    }

    async fn view_for(&self, record: &ServerRecord, shares: &[ShareRecord]) -> McpServerView {
        let status = self.upstreams.status(&record.name).await;
        McpServerView {
            id: record.id.clone(),
            name: record.name.clone(),
            transport: import::stored_view(&record.transport),
            tags: record.tags.clone(),
            enabled: record.enabled.clone(),
            status: status.status,
            tool_count: status.tool_count,
            last_error: status.last_error,
            runs_on: status.machine,
            shared_to: shares
                .iter()
                .filter(|share| share.server_id == record.id)
                .map(|share| share.machine.clone())
                .collect(),
            imported_from: record.imported_from.clone(),
            updated_at: record.updated_at,
            sync: None,
            apps_enabled: self.apps_enabled(&record.name).await,
            revision: Some(record.revision.clone()).filter(|revision| !revision.is_empty()),
            sign_in: self.sign_ins.get(&record.id).and_then(|auth| auth.state()),
        }
    }

    /// One server by name.
    pub async fn server(&self, name: &str) -> Result<McpServerView, HubError> {
        let name = names::normalise_server_name(name);
        let record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        let shares = self.registry.list_shares().await?;
        let view = self.view_for(&record, &shares).await;
        Ok(self.annotated(view).await)
    }

    /// One view with what sync knows of it.
    async fn annotated(&self, view: McpServerView) -> McpServerView {
        let Some(hook) = self.sync_hook() else {
            return view;
        };
        let id = view.id.clone();
        let mut views = vec![view];
        hook.annotate(&mut views).await;
        let position = views.iter().position(|view| view.id == id).unwrap_or(0);
        views.swap_remove(position)
    }

    /// Adds or updates a server.
    pub async fn upsert(&self, input: McpServerInput) -> Result<McpServerView, HubError> {
        self.write_server(input, false).await
    }

    /// Adds a server only when its name is free, checked under the edit lock
    /// so two writes cannot both see the name free.
    pub async fn create(&self, input: McpServerInput) -> Result<McpServerView, HubError> {
        self.write_server(input, true).await
    }

    async fn write_server(
        &self,
        input: McpServerInput,
        create_only: bool,
    ) -> Result<McpServerView, HubError> {
        let _edit = self.edit.lock().await;
        let name = names::normalise_server_name(&input.name);
        let existing = self.registry.get(&name).await?;
        if create_only && existing.is_some() {
            return Err(HubError::Conflict(name));
        }
        match names::validate_server_name(&name) {
            Ok(()) => {}
            // 1.x allowed a server named `rein`; one saved then stays
            // editable under its name (ADR-066). New ones are refused.
            Err(names::NameError::Reserved(_)) if existing.is_some() => {}
            Err(error) => return Err(error.into()),
        }
        check_values_size(&input.transport)?;
        let now = Utc::now();
        let record = if let Some(existing) = &existing {
            let (transport, values_changed) =
                self.build_transport(&existing.id, &input.transport, Some(existing))?;
            ServerRecord {
                id: existing.id.clone(),
                name: name.clone(),
                // Another endpoint, or another value for one of its
                // variables or headers, is another upstream (ADR-149).
                revision: crate::registry::next_revision(
                    Some(existing),
                    &existing.id,
                    &transport,
                    values_changed,
                ),
                transport,
                tags: input.tags.clone(),
                enabled: input.enabled.clone(),
                imported_from: existing.imported_from.clone(),
                created_at: existing.created_at,
                updated_at: now,
            }
        } else {
            let id = format!("srv_{}", uuid::Uuid::now_v7());
            let (transport, _) = self.build_transport(&id, &input.transport, None)?;
            ServerRecord {
                id,
                name: name.clone(),
                transport,
                tags: input.tags.clone(),
                enabled: input.enabled.clone(),
                imported_from: None,
                created_at: now,
                updated_at: now,
                revision: crate::registry::new_revision(),
            }
        };
        if let Some(previous) = &existing {
            self.end_sign_in(previous, &record.transport)?;
            self.delete_unreferenced_secrets(previous, &record.transport)?;
        }
        self.registry.put(&record).await?;
        self.changed(&record.id).await;
        if let Some(config) = self.resolve_config(&record).await? {
            self.upstreams
                .upsert_at(record.name.clone(), config, Some(record.revision.clone()))
                .await;
        }
        // Another upstream: the apps the old one showed stop (ADR-149) and
        // its documents go. The computers it is shared with hear of it only
        // now, once it is committed and runs, so one that reads at once
        // never reads the old revision as the news.
        if let Some(previous) = &existing
            && local_identity(previous) != local_identity(&record)
        {
            self.app_documents.forget_server(&local_identity(previous));
            self.grants.send_modify(|version| *version += 1);
        }
        let shares = self.registry.list_shares().await?;
        let view = self.view_for(&record, &shares).await;
        drop(_edit);
        Ok(self.annotated(view).await)
    }

    /// Changes the server an editor opened, named by its id: only the fields
    /// `patch` carries, and only while the server still matches `expected`.
    ///
    /// A server removed since is never brought back (`NotFound`), one renamed
    /// or given another transport or secret value since is left alone
    /// (`Changed`), and its tags and enable switches are never touched, so a
    /// switch flipped elsewhere is not reverted. A rename keeps the id, so
    /// its secrets, share grants and apps switch stay with it, the old name
    /// goes in the same registry write, and sync carries it as a rename.
    pub async fn update(
        &self,
        id: &str,
        expected: &rein_protocol::McpServerExpected,
        patch: rein_protocol::McpServerPatch,
    ) -> Result<McpServerView, HubError> {
        let _edit = self.edit.lock().await;
        let Some(existing) = self
            .registry
            .list()
            .await?
            .into_iter()
            .find(|record| record.id == id)
        else {
            return Err(HubError::NotFound(names::normalise_server_name(
                &expected.name,
            )));
        };
        let stale = existing.name != names::normalise_server_name(&expected.name)
            || import::stored_view(&existing.transport) != expected.transport
            || expected
                .revision
                .as_ref()
                .is_some_and(|revision| *revision != existing.revision);
        if stale {
            return Err(HubError::Changed(existing.name.clone()));
        }
        if patch.name.is_none() && patch.transport.is_none() {
            // Save on an unchanged form: nothing is written, and sync is not
            // told of a change that did not happen.
            let shares = self.registry.list_shares().await?;
            let view = self.view_for(&existing, &shares).await;
            drop(_edit);
            return Ok(self.annotated(view).await);
        }
        let name = patch
            .name
            .as_deref()
            .map_or_else(|| existing.name.clone(), names::normalise_server_name);
        let renamed = name != existing.name;
        if renamed {
            names::validate_server_name(&name)?;
            if self
                .registry
                .get(&name)
                .await?
                .is_some_and(|other| other.id != existing.id)
            {
                return Err(HubError::Conflict(name));
            }
        }
        let (transport, values_changed) = match &patch.transport {
            Some(input) => {
                check_values_size(input)?;
                self.build_transport(&existing.id, input, Some(&existing))?
            }
            None => (existing.transport.clone(), false),
        };
        let record = ServerRecord {
            id: existing.id.clone(),
            name,
            revision: crate::registry::next_revision(
                Some(&existing),
                &existing.id,
                &transport,
                values_changed,
            ),
            transport,
            tags: existing.tags.clone(),
            enabled: existing.enabled.clone(),
            imported_from: existing.imported_from.clone(),
            created_at: existing.created_at,
            updated_at: Utc::now(),
        };
        self.end_sign_in(&existing, &record.transport)?;
        // The row is written before any value it stops naming is deleted, so
        // a failed write leaves the server whole.
        self.registry.put(&record).await?;
        self.delete_unreferenced_secrets(&existing, &record.transport)?;
        self.changed(&record.id).await;
        if renamed {
            // Nothing runs, or waits for an approval, under the old name; a
            // server shared from another computer under it is bound again.
            self.upstreams.remove(&existing.name).await;
            self.invalidate_approvals(&ApprovalFilter::server(existing.name.clone()));
            self.restore_shadowed_binding(&existing.name).await;
        }
        if let Some(config) = self.resolve_config(&record).await? {
            self.upstreams
                .upsert_at(record.name.clone(), config, Some(record.revision.clone()))
                .await;
        }
        let replaced = local_identity(&existing) != local_identity(&record);
        if replaced {
            self.app_documents.forget_server(&local_identity(&existing));
        }
        if replaced || renamed {
            self.grants.send_modify(|version| *version += 1);
        }
        let shares = self.registry.list_shares().await?;
        let view = self.view_for(&record, &shares).await;
        drop(_edit);
        Ok(self.annotated(view).await)
    }

    /// The stored transport for `input`; a secret given no value keeps the
    /// one `existing` holds under that name.
    fn build_transport(
        &self,
        server_id: &str,
        input: &McpTransportInput,
        existing: Option<&ServerRecord>,
    ) -> Result<(StoredTransport, bool), HubError> {
        let kind = match input {
            McpTransportInput::Stdio { .. } => "env",
            McpTransportInput::Http { .. } | McpTransportInput::Sse { .. } => "header",
        };
        let held = existing
            .filter(|record| secret_kind(&record.transport) == kind)
            .map(|record| record.transport.secrets())
            .unwrap_or_default();
        // An `op://` value is kept as the reference and read when the server
        // starts (ADR-151); one that 1Password could never read is refused
        // now rather than at the first start.
        let secrets = match input {
            McpTransportInput::Stdio { env, .. } => env,
            McpTransportInput::Http { headers, .. } | McpTransportInput::Sse { headers, .. } => {
                headers
            }
        };
        for secret in secrets {
            if let Some(value) = secret.value.as_deref()
                && crate::references::is_reference(value)
            {
                crate::references::OpReference::parse(value).map_err(|error| {
                    HubError::Invalid(format!("\"{}\": {}", secret.name.trim(), error.reason()))
                })?;
            }
        }
        Ok(match input {
            McpTransportInput::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                if command.trim().is_empty() {
                    return Err(HubError::Invalid("the command must not be empty".into()));
                }
                let (env, changed) = self.store_secrets(server_id, "env", env, &held);
                (
                    StoredTransport::Stdio {
                        command: command.clone(),
                        args: args.clone(),
                        cwd: cwd.clone(),
                        env,
                    },
                    changed,
                )
            }
            McpTransportInput::Http { url, headers } => {
                let url = required_url(url)?;
                let (headers, changed) = self.store_secrets(server_id, "header", headers, &held);
                (StoredTransport::Http { url, headers }, changed)
            }
            McpTransportInput::Sse { url, headers } => {
                let url = required_url(url)?;
                let (headers, changed) = self.store_secrets(server_id, "header", headers, &held);
                (StoredTransport::Sse { url, headers }, changed)
            }
        })
    }

    /// Stores the secret values `inputs` give, and says whether any value
    /// changed (ADR-149: another value is another upstream). Values are
    /// compared with the stored ones here and never kept anywhere else.
    fn store_secrets(
        &self,
        server_id: &str,
        kind: &str,
        inputs: &[McpSecretInput],
        held: &[&StoredSecret],
    ) -> (Vec<StoredSecret>, bool) {
        let mut stored = BTreeMap::new();
        let mut changed = false;
        for input in inputs {
            let name = input.name.trim();
            if name.is_empty() {
                continue;
            }
            let mut reference = secret_id(server_id, kind, name);
            match &input.value {
                Some(value) if value.is_empty() => {
                    changed = true;
                    let _ = self.secrets.delete(&reference);
                }
                Some(value) => {
                    let before = held
                        .iter()
                        .find(|secret| secret.name == name)
                        .and_then(|secret| self.secrets.get(&secret.secret_id).ok().flatten());
                    if before.as_deref() != Some(value.as_str()) {
                        changed = true;
                    }
                    if let Err(error) = self.secrets.put(&reference, value) {
                        tracing::warn!(%error, "could not store an MCP secret");
                        continue;
                    }
                }
                None => {
                    // Keep the stored value when one exists, under the
                    // reference it is held at (sync writes its own). A
                    // missing value on a new server is dropped rather than
                    // stored empty.
                    if let Some(secret) = held.iter().find(|secret| secret.name == name) {
                        reference.clone_from(&secret.secret_id);
                    }
                    match self.secrets.get(&reference) {
                        Ok(Some(_)) => {}
                        Ok(None) => continue,
                        Err(error) => {
                            tracing::warn!(%error, "could not read an MCP secret");
                            continue;
                        }
                    }
                }
            }
            stored.insert(
                name.to_owned(),
                StoredSecret {
                    name: name.to_owned(),
                    secret_id: reference,
                },
            );
        }
        (stored.into_values().collect(), changed)
    }

    fn delete_unreferenced_secrets(
        &self,
        previous: &ServerRecord,
        next: &StoredTransport,
    ) -> Result<(), HubError> {
        let next_ids: BTreeSet<&str> = next
            .secrets()
            .into_iter()
            .map(|secret| secret.secret_id.as_str())
            .collect();
        for secret in previous.transport.secrets() {
            if !next_ids.contains(secret.secret_id.as_str()) {
                self.secrets.delete(&secret.secret_id)?;
            }
        }
        Ok(())
    }

    /// Deletes the sign-in of `previous` when `next` is not what it was made
    /// for. Before the row is written: were the store to refuse afterwards,
    /// the server would have changed and the tokens stayed.
    fn end_sign_in(&self, previous: &ServerRecord, next: &StoredTransport) -> Result<(), HubError> {
        let before = sign_in_url(&previous.transport);
        if before.is_some() && before != sign_in_url(next) {
            self.sign_ins.delete(&previous.id)?;
        }
        Ok(())
    }

    /// Removes one server and its secret values.
    pub async fn remove(&self, name: &str) -> Result<(), HubError> {
        let _edit = self.edit.lock().await;
        let name = names::normalise_server_name(name);
        let record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        self.remove_record(&record).await?;
        self.changed(&record.id).await;
        Ok(())
    }

    /// The sign-in of the server `name`, for a request about it (ADR-265).
    async fn sign_in_of(&self, name: &str) -> Result<(String, Arc<ServerAuth>), HubError> {
        let name = names::normalise_server_name(name);
        let record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        let auth = self.sign_ins.get(&record.id).ok_or_else(|| {
            HubError::Invalid(format!(
                "\"{name}\" does not sign in: it is not an HTTP server, or it has an \
                 Authorization header"
            ))
        })?;
        Ok((name, auth))
    }

    /// Starts signing in to one server and returns the page to open
    /// (ADR-265). The edit lock is not held: finding that page can take
    /// seconds, and a server changed meanwhile ends the sign-in.
    pub async fn sign_in(&self, name: &str) -> Result<McpSignIn, HubError> {
        let (name, auth) = self.sign_in_of(name).await?;
        Ok(auth.begin(&name, &self.upstreams).await?)
    }

    /// Finishes a sign-in with the address the person's browser ended on.
    pub async fn finish_sign_in(
        &self,
        name: &str,
        address: &str,
    ) -> Result<McpServerView, HubError> {
        let (name, auth) = self.sign_in_of(name).await?;
        auth.finish(address, &self.upstreams).await?;
        self.server(&name).await
    }

    /// Forgets this computer's sign-in to one server.
    pub async fn sign_out(&self, name: &str) -> Result<McpServerView, HubError> {
        let (name, auth) = self.sign_in_of(name).await?;
        auth.sign_out()?;
        let upstreams = Arc::clone(&self.upstreams);
        tokio::spawn(async move { upstreams.restart_signed(&auth).await });
        self.server(&name).await
    }

    /// Toggles one cell of the enable matrix.
    pub async fn set_enabled(
        &self,
        name: &str,
        harness: Option<HarnessKind>,
        machine: Option<HostId>,
        enabled: bool,
    ) -> Result<McpServerView, HubError> {
        if harness.is_none() && machine.is_none() {
            return Err(HubError::Invalid(
                "set_enabled needs a harness or a machine".into(),
            ));
        }
        let _edit = self.edit.lock().await;
        let name = names::normalise_server_name(name);
        let mut record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        if let Some(harness) = harness {
            record.enabled.set_harness(harness, enabled);
        }
        if let Some(machine) = machine {
            record.enabled.set_machine(machine, enabled);
        }
        record.updated_at = Utc::now();
        self.registry.put(&record).await?;
        self.changed(&record.id).await;
        let shares = self.registry.list_shares().await?;
        let view = self.view_for(&record, &shares).await;
        drop(_edit);
        Ok(self.annotated(view).await)
    }

    /// Reads a harness's native configuration and previews an import.
    pub async fn import(
        &self,
        harness: HarnessKind,
        workspace: Option<String>,
    ) -> Result<McpImportPreview, HubError> {
        let scan = self.read_import(harness, workspace.as_deref())?;
        let existing = self.registry.list().await?;
        Ok(import::preview(harness, scan, &existing))
    }

    /// Applies the non-conflicting candidates named in `names`, or every one
    /// when `names` is `None`.
    pub async fn apply_import(
        &self,
        harness: HarnessKind,
        workspace: Option<String>,
        names: Option<Vec<String>>,
    ) -> Result<Vec<McpServerView>, HubError> {
        let scan = self.read_import(harness, workspace.as_deref())?;
        let existing = self.registry.list().await?;
        let preview = import::preview(harness, scan, &existing);
        let wanted: Option<BTreeSet<String>> = names.map(|names| names.into_iter().collect());
        let mut applied = Vec::new();
        for candidate in preview.candidates {
            if candidate.existing {
                continue;
            }
            if wanted
                .as_ref()
                .is_some_and(|wanted| !wanted.contains(&candidate.name))
            {
                continue;
            }
            if let Some(server) =
                self.find_import(harness, workspace.as_deref(), &candidate.name)?
            {
                let view = self
                    .upsert(import_input(&candidate.name, &server, &self.local_host))
                    .await?;
                applied.push(self.note_missing(view, &server).await);
            }
        }
        Ok(applied)
    }

    /// Applies one conflict resolution.
    pub async fn resolve_import(
        &self,
        harness: HarnessKind,
        name: &str,
        resolution: McpConflictResolution,
        workspace: Option<String>,
    ) -> Result<Option<McpServerView>, HubError> {
        // A rename makes a new server; it never replaces another one.
        let (target, create) = match resolution {
            McpConflictResolution::KeepMine | McpConflictResolution::Skip => return Ok(None),
            McpConflictResolution::UseTheirs => (names::normalise_server_name(name), false),
            McpConflictResolution::Rename { name } => (names::normalise_server_name(&name), true),
        };
        let Some(server) = self.find_import(harness, workspace.as_deref(), name)? else {
            return Err(HubError::NotFound(name.to_owned()));
        };
        let input = import_input(&target, &server, &self.local_host);
        let view = if create {
            self.create(input).await?
        } else {
            self.upsert(input).await?
        };
        Ok(Some(self.note_missing(view, &server).await))
    }

    /// Shows on an imported server which variables its import could not read.
    async fn note_missing(
        &self,
        mut view: McpServerView,
        server: &ImportedServer,
    ) -> McpServerView {
        if !server.missing.is_empty() {
            let note = format!(
                "not set on this computer when it was imported: {}",
                server.missing.join(", ")
            );
            self.upstreams.note(&view.name, note).await;
            view.last_error = self.upstreams.status(&view.name).await.last_error;
        }
        view
    }

    fn read_import(
        &self,
        harness: HarnessKind,
        workspace: Option<&str>,
    ) -> Result<import::ImportScan, HubError> {
        let home = dirs::home_dir().unwrap_or_default();
        let workspace = workspace.map(PathBuf::from);
        Ok(import::read_native(
            harness,
            workspace.as_deref(),
            &home,
            &|name| std::env::var(name).ok(),
        )?)
    }

    fn find_import(
        &self,
        harness: HarnessKind,
        workspace: Option<&str>,
        name: &str,
    ) -> Result<Option<ImportedServer>, HubError> {
        let name = names::normalise_server_name(name);
        let scan = self.read_import(harness, workspace)?;
        Ok(scan.servers.into_iter().find(|server| server.name == name))
    }

    /// Shares a local server with another machine.
    pub async fn share(
        &self,
        name: &str,
        to_machine: HostId,
        policy: McpSharePolicy,
    ) -> Result<McpServerView, HubError> {
        let name = names::normalise_server_name(name);
        let record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        if self.upstreams.machine(&name).await.is_some() {
            return Err(HubError::Invalid(
                "a proxied server cannot be re-shared".into(),
            ));
        }
        self.registry
            .put_share(&ShareRecord {
                server_id: record.id.clone(),
                machine: to_machine.clone(),
                policy,
                created_at: Utc::now(),
            })
            .await?;
        self.grants.send_modify(|version| *version += 1);
        // The grant was replaced: a card raised under the old policy must not
        // be answerable into the new one.
        self.invalidate_approvals(&ApprovalFilter::grant(name.clone(), to_machine));
        let shares = self.registry.list_shares().await?;
        Ok(self.view_for(&record, &shares).await)
    }

    /// Revokes one share grant.
    pub async fn unshare(&self, name: &str, machine: HostId) -> Result<(), HubError> {
        let name = names::normalise_server_name(name);
        let record = self
            .registry
            .get(&name)
            .await?
            .ok_or_else(|| HubError::NotFound(name.clone()))?;
        self.registry.remove_share(&record.id, &machine).await?;
        self.grants.send_modify(|version| *version += 1);
        // The grant is gone: withdraw any card waiting on it.
        self.invalidate_approvals(&ApprovalFilter::grant(name, machine));
        Ok(())
    }

    /// A receiver that changes every time a share grant does.
    pub fn subscribe_grants(&self) -> watch::Receiver<u64> {
        self.grants.subscribe()
    }

    /// Registers the gate whose pending cards a grant change invalidates.
    ///
    /// The daemon owns the gate (it publishes cards to the UI), so the hub
    /// learns about it here. Without one, grant changes still fail closed on
    /// revalidation; the cards simply are not withdrawn early.
    pub fn set_share_gate(&self, gate: Arc<dyn ConfirmationGate>) {
        *self
            .share_gate
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate);
    }

    /// Withdraws the approval cards a grant change made unauthorised.
    fn invalidate_approvals(&self, filter: &ApprovalFilter) {
        let gate = self
            .share_gate
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(gate) = gate else {
            return;
        };
        let cancelled = gate.cancel_matching(filter);
        if cancelled > 0 {
            tracing::info!(
                cancelled,
                "cancelled MCP approvals invalidated by a share change"
            );
        }
    }

    /// The servers shared with `machine` by name, with the policy for each
    /// and its upstream revision (ADR-149), which the other computer binds
    /// its apps to and sends back with each of their requests.
    pub async fn grants_for(
        &self,
        machine: &HostId,
    ) -> Result<Vec<(String, McpSharePolicy, String)>, HubError> {
        let shares = self.registry.list_shares().await?;
        let records = self.registry.list().await?;
        let mut grants: Vec<(String, McpSharePolicy, String)> = shares
            .into_iter()
            .filter(|share| &share.machine == machine)
            .filter_map(|share| {
                records
                    .iter()
                    .find(|record| record.id == share.server_id)
                    .map(|record| (record.name.clone(), share.policy, record.revision.clone()))
            })
            .collect();
        grants.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(grants)
    }

    /// Every server the scope may see, honouring the enable matrix.
    pub async fn visible_records(&self, scope: &McpScope) -> Result<Vec<ServerRecord>, HubError> {
        let all = self.registry.list().await?;
        // A server here holds its name whether or not this scope may use it:
        // a share still bound under that name (until the next grant update
        // moves it to an alias) never stands in for a disabled one.
        let local: BTreeSet<String> = all.iter().map(|record| record.name.clone()).collect();
        let mut records: Vec<ServerRecord> = all
            .into_iter()
            .filter(|record| {
                record.enabled.is_enabled(scope.harness, &scope.machine)
                    && scope.permits_server(&record.name)
            })
            .collect();
        // A remote binding is configured on this machine but its record lives
        // on the owning machine. Present it as a synthetic record so tool,
        // resource and prompt discovery treat it like any other server.
        let remotes: Vec<(String, HostId)> = {
            let remotes = self
                .remotes
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remotes
                .iter()
                .map(|(name, binding)| (name.clone(), binding.machine.clone()))
                .collect()
        };
        for (name, machine) in remotes {
            if local.contains(&name) || !scope.permits_server(&name) {
                continue;
            }
            records.push(ServerRecord::new(
                name.clone(),
                StoredTransport::Http {
                    url: format!("rein-remote://{machine}/{name}"),
                    headers: Vec::new(),
                },
                Vec::new(),
                McpEnabledMatrix::default(),
                None,
            ));
        }
        Ok(records)
    }

    /// Lists every tool the scope can see, with names resolved.
    pub async fn resolved_tools(&self, scope: &McpScope) -> Result<Vec<ResolvedTool>, HubError> {
        self.resolve_until(scope, None).await
    }

    async fn resolve_until(
        &self,
        scope: &McpScope,
        wanted: Option<&str>,
    ) -> Result<Vec<ResolvedTool>, HubError> {
        let mut used = BTreeSet::new();
        let mut tools = Vec::new();
        for (namespace, index, provider) in self.provider_snapshot() {
            for definition in provider.list_tools(scope).await {
                if !names::tool_name_is_addressable(&definition.name) {
                    continue;
                }
                let base = names::qualified(&namespace, &definition.name);
                if !scope.permits_tool(&namespace, &base) {
                    continue;
                }
                let qualified = names::allocate(&base, &mut used);
                tools.push(ResolvedTool {
                    qualified,
                    server: namespace.clone(),
                    tool: definition.name.clone(),
                    definition,
                    revision: None,
                    source: ToolSource::Provider {
                        namespace: namespace.clone(),
                        index,
                    },
                });
            }
        }
        // Providers allocate first. No upstream can displace a name they own.
        if wanted.is_some_and(|name| used.contains(name)) {
            return Ok(tools);
        }
        let records = self.visible_records(scope).await?;
        if records.is_empty() {
            return Ok(tools);
        }
        let reads = records
            .into_iter()
            .map(|record| async move {
                let revision = self.upstreams.revision(&record.name).await;
                let definitions = self.upstreams.list_tools(&record.name).await;
                (record, revision, definitions)
            })
            .collect();
        let found = discover(
            reads,
            crate::upstream::DEFAULT_REQUEST_TIMEOUT + std::time::Duration::from_secs(1),
        )
        .await;
        let visible = self
            .visible_records(scope)
            .await?
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect::<BTreeMap<_, _>>();
        for (record, revision, definitions) in found {
            let Some(live) = visible.get(&record.name) else {
                continue;
            };
            if revision != self.upstreams.revision(&record.name).await
                || (!self.is_remote(&record.name)
                    && local_identity(&record) != local_identity(live))
            {
                continue;
            }
            let definitions = match definitions {
                Ok(definitions) => definitions,
                Err(error) => {
                    tracing::debug!(server=%record.name,%error,"could not list tools");
                    continue;
                }
            };
            for definition in definitions {
                if !names::tool_name_is_addressable(&definition.name) {
                    continue;
                }
                let base = names::qualified(&record.name, &definition.name);
                if !scope.permits_tool(&record.name, &base) {
                    continue;
                }
                let qualified = names::allocate(&base, &mut used);
                tools.push(ResolvedTool {
                    qualified,
                    server: record.name.clone(),
                    tool: definition.name.clone(),
                    definition,
                    source: ToolSource::Upstream(record.name.clone()),
                    revision: revision.clone(),
                });
            }
        }
        Ok(tools)
    }

    /// Lists every tool in the UI contract shape.
    pub async fn list_tools(&self, scope: &McpScope) -> Result<Vec<McpToolInfo>, HubError> {
        Ok(self
            .resolved_tools(scope)
            .await?
            .into_iter()
            .map(|tool| {
                let read_only = tool.definition.read_only();
                McpToolInfo {
                    name: tool.qualified,
                    server: tool.server,
                    tool: tool.tool,
                    description: tool.definition.description,
                    input_schema: tool.definition.input_schema,
                    read_only,
                }
            })
            .collect())
    }

    /// Calls one qualified tool.
    pub async fn call_tool(
        &self,
        scope: &McpScope,
        qualified: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, HubError> {
        let tools = self.resolve_until(scope, Some(qualified)).await?;
        let Some(tool) = tools.into_iter().find(|tool| tool.qualified == qualified) else {
            return Err(HubError::Invalid(format!(
                "no tool named \"{qualified}\" is available to this session"
            )));
        };
        if !scope.permits_tool(&tool.server, &tool.qualified) {
            return Err(HubError::Invalid(format!(
                "\"{qualified}\" is not permitted for this session"
            )));
        }
        // An app-only tool (MCP Apps `visibility: ["app"]`) is left out of a
        // harness's tool list, and a harness cannot call it by name either.
        if matches!(scope.caller, McpCaller::Harness { .. })
            && !crate::apps::visible_to_model(&tool.definition)
        {
            return Err(HubError::Invalid(format!(
                "\"{qualified}\" can only be called by its MCP App"
            )));
        }
        let built_in = matches!(tool.source, ToolSource::Provider { .. });
        // Only a tool with an MCP App keeps a copy of its arguments.
        let app_arguments = crate::apps::tool_resource_uri(tool.definition.meta.as_ref())
            .map(|_| crate::apps::bounded_arguments(&arguments));
        let input = if built_in || app_arguments.is_some() {
            crate::apps::input_digest(&arguments)
        } else {
            String::new()
        };
        let mut result = self.run_tool(scope, &tool, arguments, context).await;
        if built_in {
            // One of rein's own tools shows a page by naming it in its
            // result (ADR-277); a server's result never can.
            if let Ok((result, _)) = &mut result
                && let Some(page) = crate::apps::take_result_page(result)
                && !result.is_error
            {
                self.remember_page(scope, &tool, page, input, result);
            }
        } else if let (Ok((result, Some(revision))), Some(arguments)) = (&result, app_arguments) {
            self.remember_app_call(scope, &tool, revision, arguments, input, result)
                .await;
        }
        result.map(|(result, _)| result)
    }

    /// Runs one resolved tool and reports it on the event bus. An upstream's
    /// result comes with the upstream revision that ran it (ADR-149).
    async fn run_tool(
        &self,
        scope: &McpScope,
        tool: &ResolvedTool,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<(CallToolResult, Option<String>), HubError> {
        let started = Instant::now();
        let result = match &tool.source {
            ToolSource::Provider { namespace, index } => {
                let provider = self
                    .provider(namespace, *index)
                    .ok_or_else(|| HubError::NotFound(namespace.clone()))?;
                let result = match provider.call_tool(&tool.tool, arguments, context).await {
                    Ok(result) => Ok(result),
                    Err(error) if error.is_tool_error => Ok(CallToolResult::error(error.message)),
                    Err(error) => Err(HubError::Tool(error)),
                };
                result.map(|mut result| {
                    cap_provider_output(&mut result);
                    (result, None)
                })
            }
            ToolSource::Upstream(server) => self
                .upstreams
                .call_tool_at(
                    server,
                    &tool.tool,
                    arguments,
                    context,
                    tool.revision.as_deref(),
                )
                .await
                .map_err(|error| app_upstream_error(server, error)),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        let _ = self.events.send(HubEvent::ToolCalled {
            server: tool.server.clone(),
            tool: tool.tool.clone(),
            qualified_name: tool.qualified.clone(),
            caller: scope.caller.clone(),
            ok: result
                .as_ref()
                .map(|(result, _)| !result.is_error)
                .unwrap_or(false),
            duration_ms,
            error: result.as_ref().err().map(ToString::to_string),
            at: Utc::now(),
        });
        result
    }

    /// The key the MCP Apps switch of the server reached under `name` is
    /// saved under ([`local_switch`], [`remote_switch`]). A local record
    /// wins over a remote binding of the same name, as it does when tools
    /// are resolved.
    async fn apps_switch(&self, name: &str) -> Result<Option<String>, HubError> {
        if let Some(record) = self.registry.get(name).await? {
            return Ok(Some(local_switch(&record)));
        }
        Ok(self
            .remote_owner(name)
            .map(|(machine, remote)| remote_switch(&machine, &remote)))
    }

    /// Whether the switch saved under `key` lets apps render.
    async fn switch_on(&self, key: &str) -> bool {
        match self.registry.apps_off().await {
            Ok(off) => !off.contains(key),
            Err(error) => {
                tracing::warn!(%error, "could not read the MCP Apps switches");
                true
            }
        }
    }

    /// Whether the MCP Apps of the server reached under `server` render on
    /// this computer (ADR-149).
    pub async fn apps_enabled(&self, server: &str) -> bool {
        match self.apps_switch(server).await {
            Ok(Some(key)) => self.switch_on(&key).await,
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(%error, "could not read the MCP Apps switches");
                true
            }
        }
    }

    /// Turns one server's MCP Apps on or off on this computer (ADR-149).
    pub async fn set_apps_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<McpServerView, HubError> {
        let name = names::normalise_server_name(name);
        let Some(key) = self.apps_switch(&name).await? else {
            return Err(HubError::NotFound(name));
        };
        self.registry.set_apps_off(&key, !enabled).await?;
        let identity = self.server_identity(&name).await;
        if !enabled && let Some(identity) = &identity {
            self.app_documents.forget_server(identity);
        }
        let _ = self.events.send(HubEvent::AppsChanged {
            server: name.clone(),
            server_id: identity,
            enabled,
        });
        self.list_servers()
            .await?
            .into_iter()
            .find(|view| view.name == name)
            .ok_or(HubError::NotFound(name))
    }

    /// Remembers the page a built-in tool showed (ADR-277), so the daemon can
    /// attach it like an MCP App. It belongs to no server, and its arguments
    /// are not kept with it: they hold the page itself.
    fn remember_page(
        &self,
        scope: &McpScope,
        tool: &ResolvedTool,
        page: String,
        input: String,
        result: &CallToolResult,
    ) {
        let McpCaller::Harness {
            thread_id: Some(thread_id),
            ..
        } = &scope.caller
        else {
            return;
        };
        self.app_calls.record(
            thread_id,
            crate::apps::AppCall {
                server: tool.server.clone(),
                server_id: crate::apps::BUILT_IN_ID.to_owned(),
                tool: tool.tool.clone(),
                qualified: tool.qualified.clone(),
                resource_uri: page,
                arguments: json!({}),
                result: crate::apps::bounded_result(result),
                input,
            },
        );
    }

    /// Remembers a harness's call of a tool with an MCP App, so the daemon
    /// can attach the app when the harness reports the call (ADR-149).
    ///
    /// The app is bound to `revision`, the upstream revision that ran the
    /// call, so an app never outlives the upstream that showed it.
    async fn remember_app_call(
        &self,
        scope: &McpScope,
        tool: &ResolvedTool,
        revision: &str,
        arguments: Value,
        input: String,
        result: &CallToolResult,
    ) {
        let McpCaller::Harness {
            thread_id: Some(thread_id),
            ..
        } = &scope.caller
        else {
            return;
        };
        if !matches!(tool.source, ToolSource::Upstream(_)) {
            return;
        }
        let Some(resource_uri) = crate::apps::tool_resource_uri(tool.definition.meta.as_ref())
        else {
            return;
        };
        if !self.apps_enabled(&tool.server).await {
            return;
        }
        let server_id = if let Ok(Some(record)) = self.registry.get(&tool.server).await {
            format!("{}#{revision}", record.id)
        } else if let Some((machine, remote)) = self.remote_owner(&tool.server) {
            remote_identity_of(&machine, &remote, revision)
        } else {
            return;
        };
        self.app_calls.record(
            thread_id,
            crate::apps::AppCall {
                server: tool.server.clone(),
                server_id,
                tool: tool.tool.clone(),
                qualified: tool.qualified.clone(),
                resource_uri,
                arguments,
                result: crate::apps::bounded_result(result),
                input,
            },
        );
    }

    /// The app a harness's finished tool call rendered, if the hub ran it
    /// for that thread (ADR-149). Each call is handed out once.
    pub fn take_app_call(
        &self,
        thread_id: &rein_protocol::ThreadId,
        name: &str,
        input: Option<&Value>,
    ) -> Option<rein_protocol::McpAppRef> {
        self.app_calls
            .take(thread_id, name, input)
            .map(|call| call.to_ref())
    }

    /// The identity of the server a call under `name` reaches now: its
    /// registry id, or `remote:<computer>/<name there>` for another
    /// computer's share, then `#` and the upstream revision (see
    /// [`ServerRecord::revision`]). A local record wins over a remote binding
    /// of the same name, as it does when tools are resolved.
    ///
    /// A rename keeps the identity. Another endpoint, a server removed and
    /// added again, or an owner sharing another server under the name each
    /// make a new one, so an app shown before never reaches the replacement.
    pub async fn server_identity(&self, name: &str) -> Option<String> {
        if let Ok(Some(record)) = self.registry.get(name).await {
            return Some(local_identity(&record));
        }
        self.remote_identity(name)
    }

    fn remote_identity(&self, name: &str) -> Option<String> {
        self.remotes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .map(|binding| remote_identity_of(&binding.machine, &binding.remote, &binding.revision))
    }

    /// The server an app may reach now (ADR-149), by the identity journaled
    /// with the call that rendered it.
    ///
    /// The name comes from the journal, never the client. A local server is
    /// found by its registry id, so a rename keeps the app; a server removed
    /// and added again under the name is another id and does not inherit it.
    /// A shared server must still be bound from the same computer under the
    /// same name there, under any alias here. The thread's scope must still
    /// reach the server, and its own apps switch must be on: the one saved
    /// under its id, or under its owner and name there, never under the name
    /// or alias it has here now, which another server may have taken.
    ///
    /// The upstream revision is not trusted from here: every request the app
    /// then makes carries it, and the upstream that serves it refuses it
    /// under another revision, here or, for a shared server, on its owner.
    /// A revision already known to differ is refused at once.
    ///
    /// The refusals are typed ([`HubError::AppGone`], [`HubError::AppsOff`]),
    /// so the client shows a quiet line rather than a failure to retry.
    async fn app_server(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
    ) -> Result<AppServer, HubError> {
        let gone = || HubError::AppGone(app.server.clone());
        let Some(identity) = app.server_id.as_deref() else {
            return Err(gone());
        };
        let Some(revision) = identity_revision(identity) else {
            return Err(gone());
        };
        // The switch is looked up by the server's own key, never by the
        // name it is reached under now, which a share's alias may pass on.
        let (name, switch) = if let Some(owner) = identity.strip_prefix("remote:") {
            let owner = owner.rsplit_once('#').map_or(owner, |(owner, _)| owner);
            let bound = self
                .remotes
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .find(|(_, binding)| format!("{}/{}", binding.machine, binding.remote) == owner)
                .map(|(name, _)| name.clone());
            let name = match bound {
                Some(name) if !matches!(self.registry.get(&name).await, Ok(Some(_))) => Some(name),
                _ => None,
            };
            (name, format!("remote:{owner}"))
        } else {
            let id = identity.rsplit_once('#').map_or(identity, |(id, _)| id);
            let record = self
                .registry
                .list()
                .await?
                .into_iter()
                .find(|record| record.id == id);
            (
                record.as_ref().map(|record| record.name.clone()),
                record.as_ref().map_or_else(String::new, local_switch),
            )
        };
        let Some(name) = name else {
            return Err(gone());
        };
        if self.upstreams.revision(&name).await.as_deref() != Some(revision) {
            return Err(gone());
        }
        if !self
            .visible_records(scope)
            .await?
            .iter()
            .any(|record| record.name == name)
        {
            return Err(HubError::Invalid(format!(
                "this thread cannot reach \"{name}\""
            )));
        }
        if !self.switch_on(&switch).await {
            return Err(HubError::AppsOff(name));
        }
        Ok(AppServer {
            name,
            identity: identity.to_owned(),
            revision: revision.to_owned(),
        })
    }

    /// The upstream tool `tool` of the app's own server under `scope`.
    ///
    /// The tool is one of that server's own (never a provider's or another
    /// server's), so an app can only drive the server that rendered it.
    ///
    /// The definition is the one the upstream running the app's revision
    /// gives now (a shared server's owner checks the revision too), so an
    /// app never learns a replacement's tools.
    async fn app_tool(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
        tool: &str,
    ) -> Result<(AppServer, ResolvedTool), HubError> {
        let server = self.app_server(scope, app).await?;
        let missing = || {
            HubError::Invalid(format!(
                "\"{}\" has no tool \"{tool}\" this thread may use",
                server.name
            ))
        };
        let mut resolved = self
            .server_tool(scope, &server.name, tool)
            .await?
            .ok_or_else(missing)?;
        resolved.definition = self
            .upstreams
            .tools_at(&server.name, &server.revision)
            .await
            .map_err(|error| app_upstream_error(&server.name, error))?
            .into_iter()
            .find(|definition| definition.name == tool)
            .ok_or_else(missing)?;
        Ok((server, resolved))
    }

    async fn server_tool(
        &self,
        scope: &McpScope,
        server: &str,
        tool: &str,
    ) -> Result<Option<ResolvedTool>, HubError> {
        Ok(self
            .resolved_tools(scope)
            .await?
            .into_iter()
            .find(|candidate| {
                candidate.server == server
                    && candidate.tool == tool
                    && matches!(&candidate.source, ToolSource::Upstream(name) if name == server)
            }))
    }

    /// What an app may do with one of its server's tools (ADR-149).
    pub async fn app_tool_info(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
        tool: &str,
    ) -> Result<rein_protocol::McpAppToolInfo, HubError> {
        Ok(match self.app_tool(scope, app, tool).await {
            Ok((_, resolved)) => rein_protocol::McpAppToolInfo {
                callable: crate::apps::callable_by_app(&resolved.definition),
                read_only: resolved.definition.read_only(),
                title: resolved
                    .definition
                    .annotations
                    .as_ref()
                    .and_then(|annotations| annotations.title.clone()),
            },
            Err(HubError::Invalid(_)) => rein_protocol::McpAppToolInfo {
                callable: false,
                read_only: false,
                title: None,
            },
            Err(error) => return Err(error),
        })
    }

    /// Runs one of an app's own server's tools for it (ADR-149).
    ///
    /// The thread's scope applies as it does to the harness, the tool must
    /// let apps call it (its `visibility` includes `app`; a tool without a
    /// list is visible to both, as the spec and T3 Code read it), and the
    /// result is bounded to one transport frame. The client asks the person
    /// first for a tool that is not read-only; the call is not remembered as
    /// a new app.
    pub async fn call_app_tool(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, HubError> {
        let (server, resolved) = self.app_tool(scope, app, tool).await?;
        if !crate::apps::callable_by_app(&resolved.definition) {
            return Err(HubError::Invalid(format!(
                "\"{}\" does not let its MCP App call \"{tool}\"",
                resolved.server
            )));
        }
        if !arguments.is_object() {
            return Err(HubError::Invalid("tool arguments must be an object".into()));
        }
        // The upstream that would run it refuses it under another revision.
        let context = ToolCallContext::new(
            scope.clone(),
            resolved.server.clone(),
            crate::upstream::DEFAULT_TOOL_TIMEOUT,
        )
        .for_app_revision(server.revision);
        let (mut result, _) = self.run_tool(scope, &resolved, arguments, &context).await?;
        let fits = |result: &CallToolResult| {
            serde_json::to_vec(result)
                .is_ok_and(|bytes| bytes.len() <= crate::apps::MAX_APP_REPLY_BYTES)
        };
        if !fits(&result) {
            result.structured_content = None;
            result.cap_output(crate::apps::MAX_APP_REPLY_BYTES / 2);
        }
        if !fits(&result) {
            result = CallToolResult::error("the tool's result is too large for its app");
        }
        serde_json::to_value(result).map_err(|error| HubError::Invalid(error.to_string()))
    }

    /// Reads an app's own `ui://` resource for it (ADR-149).
    ///
    /// Only the one journaled with the call: an app never reaches its
    /// server's other resources (files, databases, other apps) through the
    /// host.
    pub async fn read_app_resource(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
        uri: &str,
    ) -> Result<Vec<Value>, HubError> {
        // Only the app's own document, exactly as journaled: never another
        // of its server's resources, `ui://` or not.
        if !crate::apps::is_app_resource_uri(uri) || uri != app.resource_uri {
            return Err(HubError::Invalid(
                "an app may read only its own ui:// resource".into(),
            ));
        }
        let server = self.app_server(scope, app).await?;
        let contents = self
            .upstreams
            .read_resource_at(&server.name, uri, &server.revision)
            .await
            .map_err(|error| app_upstream_error(&server.name, error))?;
        let contents = contents
            .into_iter()
            .filter(|content| content.uri == uri)
            .map(|content| serde_json::to_value(content).unwrap_or(Value::Null))
            .collect::<Vec<_>>();
        let size = serde_json::to_vec(&contents).map_or(usize::MAX, |bytes| bytes.len());
        if size > crate::apps::MAX_APP_REPLY_BYTES {
            return Err(HubError::Invalid(
                "the resource is too large to send to its app".into(),
            ));
        }
        Ok(contents)
    }

    /// One part of an app's document (ADR-149).
    ///
    /// The resource is the one journaled with the call, and a tool of the
    /// app's server must still declare it. Offset `0` fetches it from the
    /// server; later parts come from the copy fetched then, and are refused
    /// when `digest` no longer names that copy. The first part carries the
    /// rendering tool's full definition for the app's `toolInfo`.
    pub async fn read_app_document(
        &self,
        scope: &McpScope,
        app: &rein_protocol::McpAppRef,
        offset: u64,
        digest: Option<&str>,
    ) -> Result<rein_protocol::McpAppDocument, HubError> {
        if app.server_id.as_deref() == Some(crate::apps::BUILT_IN_ID) {
            return self
                .read_page_document(scope, &app.resource_uri, offset, digest)
                .await;
        }
        let server = self.app_server(scope, app).await?;
        let mut part = self
            .document_part(
                scope,
                &server.name,
                &server.identity,
                &server.revision,
                &app.resource_uri,
                offset,
                digest,
            )
            .await?;
        if offset == 0 {
            // The rendering tool as the upstream that runs the app's
            // revision gives it now; the app sees it under its own name.
            part.tool = match self.app_tool(scope, app, &app.tool).await {
                Ok((_, tool)) => serde_json::to_value(tool.definition).ok(),
                Err(HubError::Invalid(_)) => None,
                Err(error) => return Err(error),
            };
        }
        Ok(part)
    }

    /// One part of a page a built-in tool showed (ADR-277), from the provider
    /// that keeps it. It never has an origin or a device feature: whatever
    /// its `_meta` might say is not read. A page that is no longer kept is
    /// [`HubError::AppGone`].
    async fn read_page_document(
        &self,
        scope: &McpScope,
        uri: &str,
        offset: u64,
        digest: Option<&str>,
    ) -> Result<rein_protocol::McpAppDocument, HubError> {
        let gone = || HubError::AppGone(crate::HUB_SERVER_NAME.to_owned());
        if !crate::apps::is_app_resource_uri(uri) {
            return Err(gone());
        }
        let mut html = None;
        for (_namespace, _index, provider) in self.provider_snapshot() {
            if let Ok(contents) = provider.read_resource(uri, scope).await {
                html = contents
                    .into_iter()
                    .find(|content| {
                        content.uri == uri && crate::apps::is_app_mime(content.mime_type.as_deref())
                    })
                    .and_then(|content| content.text);
                break;
            }
        }
        let page = crate::apps::CachedDocument::new(
            html.ok_or_else(gone)?,
            rein_protocol::McpAppCsp::default(),
            rein_protocol::McpAppPermissions::default(),
            None,
        )
        .map_err(HubError::Invalid)?;
        if offset != 0 && digest != Some(page.digest.as_str()) {
            return Err(HubError::Invalid(
                "the page changed while it was loading; open it again".into(),
            ));
        }
        let start = usize::try_from(offset)
            .map_err(|_| HubError::Invalid("offset is out of range".into()))?;
        let (html, next) = crate::apps::document_part(&page.html, start, crate::apps::PART_BUDGET)
            .ok_or_else(|| HubError::Invalid("offset is not a part boundary".into()))?;
        Ok(rein_protocol::McpAppDocument {
            resource_uri: uri.to_owned(),
            html: html.to_owned(),
            offset,
            next_offset: next.map(|next| next as u64),
            total_bytes: page.html.len() as u64,
            digest: page.digest.clone(),
            csp: page.csp.clone(),
            permissions: page.permissions,
            prefers_border: None,
            tool: None,
        })
    }

    /// One part of a shared server's app document, for the computer it is
    /// shared with (ADR-149). Its tunnel carries one 512 KiB frame per
    /// message, so a large app crosses it in parts too.
    ///
    /// `revision` is the upstream revision the app was shown by. This
    /// computer owns the server and checks it: another revision is refused
    /// ([`HubError::AppGone`]) whatever the other computer last heard. A
    /// caller from before revisions sends none and is checked against the
    /// one running now.
    pub async fn read_shared_app_document(
        &self,
        scope: &McpScope,
        server: &str,
        resource_uri: &str,
        offset: u64,
        digest: Option<&str>,
        revision: Option<&str>,
    ) -> Result<rein_protocol::McpAppDocument, HubError> {
        let server = names::normalise_server_name(server);
        let Some(record) = self.registry.get(&server).await? else {
            return Err(HubError::NotFound(server));
        };
        let revision = match revision {
            Some(revision) => revision.to_owned(),
            None => self
                .upstreams
                .revision(&server)
                .await
                .ok_or_else(|| HubError::AppGone(server.clone()))?,
        };
        let identity = format!("{}#{revision}", record.id);
        if !self
            .visible_records(scope)
            .await?
            .iter()
            .any(|record| record.name == server)
        {
            return Err(HubError::Invalid(format!(
                "\"{server}\" is not shared with this computer"
            )));
        }
        self.document_part(
            scope,
            &server,
            &identity,
            &revision,
            resource_uri,
            offset,
            digest,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn document_part(
        &self,
        scope: &McpScope,
        server: &str,
        identity: &str,
        revision: &str,
        resource_uri: &str,
        offset: u64,
        digest: Option<&str>,
    ) -> Result<rein_protocol::McpAppDocument, HubError> {
        let offset = usize::try_from(offset)
            .map_err(|_| HubError::Invalid("offset is out of range".into()))?;
        // A later part comes from the copy fetched with the first, and only
        // while the server still runs the revision it was fetched from.
        if self.upstreams.revision(server).await.as_deref() != Some(revision) {
            return Err(HubError::AppGone(server.to_owned()));
        }
        let cached = if offset == 0 {
            None
        } else {
            self.app_documents
                .get(identity, resource_uri)
                .filter(|cached| Some(cached.digest.as_str()) == digest)
        };
        let document = match cached {
            Some(document) => document,
            None if offset != 0 => {
                return Err(HubError::Invalid(
                    "the app changed while it was loading; open it again".into(),
                ));
            }
            None => {
                let document = self
                    .fetch_app_document(scope, server, revision, resource_uri)
                    .await?;
                self.app_documents
                    .put(identity, resource_uri, document.clone());
                document
            }
        };
        let (html, next) =
            crate::apps::document_part(&document.html, offset, crate::apps::PART_BUDGET)
                .ok_or_else(|| HubError::Invalid("offset is not a part boundary".into()))?;
        Ok(rein_protocol::McpAppDocument {
            resource_uri: resource_uri.to_owned(),
            html: html.to_owned(),
            offset: offset as u64,
            next_offset: next.map(|next| next as u64),
            total_bytes: document.html.len() as u64,
            digest: document.digest.clone(),
            csp: document.csp.clone(),
            permissions: document.permissions,
            prefers_border: document.prefers_border,
            tool: None,
        })
    }

    async fn fetch_app_document(
        &self,
        scope: &McpScope,
        server: &str,
        revision: &str,
        resource_uri: &str,
    ) -> Result<crate::apps::CachedDocument, HubError> {
        if !crate::apps::is_app_resource_uri(resource_uri) {
            return Err(HubError::Invalid(
                "an app document is a ui:// resource".into(),
            ));
        }
        let declared = self.resolved_tools(scope).await?.iter().any(|tool| {
            tool.server == server
                && matches!(tool.source, ToolSource::Upstream(_))
                && crate::apps::tool_resource_uri(tool.definition.meta.as_ref()).as_deref()
                    == Some(resource_uri)
        });
        if !declared {
            return Err(HubError::Invalid(format!(
                "no tool of \"{server}\" declares {resource_uri}"
            )));
        }
        let local = matches!(self.registry.get(server).await, Ok(Some(_)));
        if !local && self.is_remote(server) {
            match self
                .fetch_shared_app_document(server, revision, resource_uri)
                .await
            {
                Ok(document) => return Ok(document),
                // An owner from before ADR-149's peer parts answers only
                // `resources/read`; a small app still fits one frame.
                Err(HubError::Upstream(UpstreamError::Rpc(error)))
                    if error.code == crate::jsonrpc::METHOD_NOT_FOUND => {}
                Err(error) => return Err(error),
            }
        }
        let contents = self
            .upstreams
            .read_resource_at(server, resource_uri, revision)
            .await
            .map_err(|error| app_upstream_error(server, error))?;
        // Only the resource asked for, in the app profile: never another
        // resource the answer happens to carry, and never plain HTML.
        let content = contents
            .iter()
            .find(|content| content.uri == resource_uri)
            .ok_or_else(|| {
                HubError::Invalid(format!("the server did not return {resource_uri}"))
            })?;
        if !crate::apps::is_app_mime(content.mime_type.as_deref()) {
            return Err(HubError::Invalid(format!(
                "{resource_uri} is not an MCP App document"
            )));
        }
        let html = match (&content.text, &content.blob) {
            (Some(text), _) => text.clone(),
            (None, Some(blob)) => {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(blob.trim())
                    .map_err(|_| {
                        HubError::Invalid(format!("{resource_uri} is not valid base64"))
                    })?;
                String::from_utf8(bytes)
                    .map_err(|_| HubError::Invalid(format!("{resource_uri} is not UTF-8")))?
            }
            (None, None) => {
                return Err(HubError::Invalid(format!("{resource_uri} has no contents")));
            }
        };
        let meta = content.meta.as_ref();
        crate::apps::CachedDocument::new(
            html,
            crate::apps::parse_csp(meta),
            crate::apps::parse_permissions(meta),
            crate::apps::prefers_border(meta),
        )
        .map_err(HubError::Invalid)
    }

    /// Reads a shared server's app document from its owner a part at a time
    /// (`rein/readAppDocument`), and puts it back together.
    async fn fetch_shared_app_document(
        &self,
        server: &str,
        revision: &str,
        resource_uri: &str,
    ) -> Result<crate::apps::CachedDocument, HubError> {
        let mut html = String::new();
        let mut offset = 0u64;
        let mut first: Option<rein_protocol::McpAppDocument> = None;
        for _ in 0..crate::apps::MAX_DOCUMENT_PARTS {
            let digest = first.as_ref().map(|first| first.digest.clone());
            let value = self
                .upstreams
                .request(
                    server,
                    crate::apps::PEER_DOCUMENT_METHOD,
                    json!({"uri": resource_uri, "offset": offset, "digest": digest}),
                    Some(revision),
                )
                .await
                .map_err(|error| app_upstream_error(server, error))?;
            let part: rein_protocol::McpAppDocument = serde_json::from_value(value)
                .map_err(|error| HubError::Invalid(format!("a bad app part: {error}")))?;
            if part.offset != offset
                || part.resource_uri != resource_uri
                || first
                    .as_ref()
                    .is_some_and(|first| first.digest != part.digest)
            {
                return Err(HubError::Invalid(
                    "the app changed while it was loading; open it again".into(),
                ));
            }
            html.push_str(&part.html);
            if html.len() > crate::apps::MAX_APP_HTML_BYTES {
                return Err(HubError::Invalid(format!(
                    "{resource_uri} is larger than {} MiB",
                    crate::apps::MAX_APP_HTML_BYTES / 1_048_576
                )));
            }
            let next = part.next_offset;
            let first = first.get_or_insert(part);
            match next {
                None => {
                    if crate::apps::document_digest(&html) != first.digest {
                        return Err(HubError::Invalid(
                            "the app arrived damaged; open it again".into(),
                        ));
                    }
                    return crate::apps::CachedDocument::new(
                        html,
                        first.csp.clone(),
                        first.permissions,
                        first.prefers_border,
                    )
                    .map_err(HubError::Invalid);
                }
                Some(next) if next > offset => offset = next,
                Some(_) => return Err(HubError::Invalid("a bad app part".into())),
            }
        }
        Err(HubError::Invalid("the app has too many parts".into()))
    }

    /// Lists resources with upstream URIs namespaced so two servers cannot
    /// collide on the same URI.
    pub async fn list_resources(
        &self,
        scope: &McpScope,
    ) -> Result<Vec<crate::types::ResourceDefinition>, HubError> {
        let mut resources = Vec::new();
        for (_namespace, _index, provider) in self.provider_snapshot() {
            resources.extend(provider.list_resources(scope).await);
        }
        for record in self.visible_records(scope).await? {
            if let Ok(mut listed) = self.upstreams.list_resources(&record.name).await {
                for resource in &mut listed {
                    resource.uri = encode_resource_uri(&record.name, &resource.uri);
                }
                resources.extend(listed);
            }
        }
        Ok(resources)
    }

    /// Reads one resource.
    pub async fn read_resource(
        &self,
        scope: &McpScope,
        uri: &str,
    ) -> Result<Vec<ResourceContents>, HubError> {
        self.read_resource_at(scope, uri, None).await
    }

    /// Reads a resource; with `revision`, for an MCP App shown by that
    /// upstream revision (ADR-149), refused ([`HubError::AppGone`]) unless
    /// the server runs it. A shared server's owner answers its peers' app
    /// reads with this.
    pub async fn read_resource_at(
        &self,
        scope: &McpScope,
        uri: &str,
        revision: Option<&str>,
    ) -> Result<Vec<ResourceContents>, HubError> {
        if let Some((server, original)) = decode_resource_uri(uri) {
            if !scope.permits_server(&server) {
                return Err(HubError::Invalid(format!(
                    "\"{server}\" is not permitted for this session"
                )));
            }
            return match revision {
                Some(revision) => self
                    .upstreams
                    .read_resource_at(&server, &original, revision)
                    .await
                    .map_err(|error| app_upstream_error(&server, error)),
                None => self
                    .upstreams
                    .read_resource(&server, &original)
                    .await
                    .map_err(HubError::Upstream),
            };
        }
        if revision.is_some() {
            return Err(HubError::NotFound(uri.to_owned()));
        }
        for (_namespace, _index, provider) in self.provider_snapshot() {
            if let Ok(contents) = provider.read_resource(uri, scope).await {
                return Ok(contents);
            }
        }
        Err(HubError::NotFound(uri.to_owned()))
    }

    /// Lists prompts, qualifying upstream prompt names with their server.
    pub async fn list_prompts(
        &self,
        scope: &McpScope,
    ) -> Result<Vec<crate::types::PromptDefinition>, HubError> {
        let mut prompts = Vec::new();
        for (_namespace, _index, provider) in self.provider_snapshot() {
            prompts.extend(provider.list_prompts(scope).await);
        }
        for record in self.visible_records(scope).await? {
            if let Ok(mut listed) = self.upstreams.list_prompts(&record.name).await {
                for prompt in &mut listed {
                    prompt.name = names::qualified(&record.name, &prompt.name);
                }
                prompts.extend(listed);
            }
        }
        Ok(prompts)
    }

    /// Renders one prompt.
    pub async fn get_prompt(
        &self,
        scope: &McpScope,
        name: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<Vec<PromptMessage>, HubError> {
        if let Some((server, prompt)) = names::split_qualified(name) {
            if !scope.permits_server(server) {
                return Err(HubError::Invalid(format!(
                    "\"{server}\" is not permitted for this session"
                )));
            }
            return self
                .upstreams
                .get_prompt(server, prompt, arguments)
                .await
                .map_err(HubError::Upstream);
        }
        for (_namespace, _index, provider) in self.provider_snapshot() {
            if let Ok(messages) = provider.get_prompt(name, arguments, scope).await {
                return Ok(messages);
            }
        }
        Err(HubError::NotFound(name.to_owned()))
    }

    /// The owner-side check for one remote call.
    pub async fn share_record(
        &self,
        name: &str,
        machine: &HostId,
    ) -> Result<Option<(ServerRecord, ShareRecord)>, HubError> {
        let name = names::normalise_server_name(name);
        let Some(record) = self.registry.get(&name).await? else {
            return Ok(None);
        };
        let shares = self.registry.list_shares().await?;
        Ok(shares
            .into_iter()
            .find(|share| share.server_id == record.id && &share.machine == machine)
            .map(|share| (record, share)))
    }

    /// Records a remote tool call in the hub's transient event stream.
    pub fn audit_remote(
        &self,
        call: &ShareCall,
        result: &Result<CallToolResult, crate::sharing::ShareError>,
    ) {
        let _ = self.events.send(HubEvent::ToolCalled {
            server: call.server.clone(),
            tool: call.tool.clone(),
            qualified_name: names::qualified(&call.server, &call.tool),
            caller: McpCaller::Remote {
                device_id: call.device_id.clone(),
                machine: Some(call.machine.clone()),
            },
            ok: result.as_ref().is_ok_and(|result| !result.is_error),
            duration_ms: 0,
            error: result.as_ref().err().map(ToString::to_string),
            at: Utc::now(),
        });
    }

    /// Dispatches one UI request; used by the daemon protocol handler.
    pub async fn handle_request(&self, request: McpRequest) -> Result<McpReply, HubError> {
        match request {
            McpRequest::ListServers => Ok(McpReply::Servers(self.list_servers().await?)),
            McpRequest::Upsert { input } => Ok(McpReply::Server(self.upsert(input).await?)),
            McpRequest::Create { input } => Ok(McpReply::Server(self.create(input).await?)),
            McpRequest::Update {
                id,
                expected,
                patch,
            } => Ok(McpReply::Server(self.update(&id, &expected, patch).await?)),
            McpRequest::Remove { name } => {
                self.remove(&name).await?;
                Ok(McpReply::Ack)
            }
            McpRequest::SetEnabled {
                name,
                harness,
                machine,
                enabled,
            } => Ok(McpReply::Server(
                self.set_enabled(&name, harness, machine, enabled).await?,
            )),
            McpRequest::Import { harness, workspace } => {
                Ok(McpReply::Preview(self.import(harness, workspace).await?))
            }
            McpRequest::ApplyImport {
                harness,
                workspace,
                names,
            } => {
                let servers = self.apply_import(harness, workspace, names).await?;
                Ok(McpReply::Imported(servers))
            }
            McpRequest::ResolveConflict {
                harness,
                name,
                resolution,
                workspace,
            } => {
                let server = self
                    .resolve_import(harness, &name, resolution, workspace)
                    .await?;
                Ok(McpReply::Resolved(server))
            }
            McpRequest::Share {
                name,
                to_machine,
                policy,
            } => Ok(McpReply::Server(
                self.share(&name, to_machine, policy).await?,
            )),
            McpRequest::Unshare { name, machine } => {
                self.unshare(&name, machine).await?;
                Ok(McpReply::Ack)
            }
            McpRequest::ListTools { name } => {
                let scope = McpScope::client(self.local_host.clone());
                let name = names::normalise_server_name(&name);
                let tools = self.list_tools(&scope).await?;
                Ok(McpReply::Tools {
                    server: name.clone(),
                    tools: tools
                        .into_iter()
                        .filter(|tool| tool.server == name)
                        .collect(),
                })
            }
            // Share approvals live on the daemon's confirmation gate, not in
            // the hub; `McpService::handle` answers these before dispatch.
            McpRequest::PendingApprovals | McpRequest::RespondApproval { .. } => Err(
                HubError::Invalid("share approvals are handled by the daemon".into()),
            ),
            // Outside-agent grants and rein's own per-harness switches belong
            // to the daemon, which answers them before dispatch.
            McpRequest::ListOutsideAgents
            | McpRequest::RevokeOutsideAgent { .. }
            | McpRequest::OutsideAgentSettings
            | McpRequest::SetOutsideAgentSettingsEnabled { .. }
            | McpRequest::AgentTools
            | McpRequest::SetAgentToolsEnabled { .. }
            | McpRequest::SetAgentCapability { .. }
            | McpRequest::SetCouncilSettings { .. } => Err(HubError::Invalid(
                "outside-agent grants are held by the daemon".into(),
            )),
            McpRequest::TestCall {
                name,
                tool,
                arguments,
            } => {
                let scope = McpScope::client(self.local_host.clone());
                let qualified = names::qualified(&names::normalise_server_name(&name), &tool);
                let context = ToolCallContext::new(
                    scope.clone(),
                    name,
                    crate::upstream::DEFAULT_TOOL_TIMEOUT,
                );
                let started = Instant::now();
                let result = self
                    .call_tool(&scope, &qualified, arguments, &context)
                    .await?;
                Ok(McpReply::Call(rein_protocol::McpTestCallResult {
                    content: result.text_output(),
                    is_error: result.is_error,
                    truncated: false,
                    duration_ms: started.elapsed().as_millis() as u64,
                }))
            }
            McpRequest::SyncStatus => match self.sync_hook() {
                Some(hook) => Ok(McpReply::SyncStatus(hook.status().await)),
                None => Ok(McpReply::SyncStatus(rein_protocol::McpSyncStatus {
                    state: rein_protocol::McpSyncState::SignedOut,
                    ..rein_protocol::McpSyncStatus::idle()
                })),
            },
            McpRequest::ConfirmSyncMachine {
                device_id,
                fingerprint,
                send,
            } => {
                let hook = self
                    .sync_hook()
                    .ok_or_else(|| HubError::NotFound(device_id.clone()))?;
                hook.confirm(&device_id, &fingerprint, send).await?;
                Ok(McpReply::SyncStatus(hook.status().await))
            }
            McpRequest::ResolveSync {
                conflict_id,
                resolution,
            } => {
                let hook = self
                    .sync_hook()
                    .ok_or_else(|| HubError::NotFound(conflict_id.clone()))?;
                hook.resolve(&conflict_id, resolution).await?;
                Ok(McpReply::SyncStatus(hook.status().await))
            }
            McpRequest::SetAppsEnabled { name, enabled } => Ok(McpReply::Server(
                self.set_apps_enabled(&name, enabled).await?,
            )),
            McpRequest::SignIn { name } => Ok(McpReply::SignIn(self.sign_in(&name).await?)),
            McpRequest::FinishSignIn { name, address } => Ok(McpReply::Server(
                self.finish_sign_in(&name, &address).await?,
            )),
            McpRequest::SignOut { name } => Ok(McpReply::Server(self.sign_out(&name).await?)),
            // An app's requests run under its thread's scope, which only the
            // daemon can build (it knows the thread's harness).
            McpRequest::ReadAppDocument { .. }
            | McpRequest::GetAppTool { .. }
            | McpRequest::CallAppTool { .. }
            | McpRequest::ReadAppResource { .. } => Err(HubError::Invalid(
                "MCP App requests are answered by the daemon".into(),
            )),
            // Outside-agent sign-ins are a daemon-level decision (they grant an
            // OAuth token), so the hub never answers them; the daemon's MCP
            // service handles both before the request reaches this match.
            McpRequest::ListOutsideAgentSignIns | McpRequest::RespondOutsideAgentSignIn { .. } => {
                Err(HubError::Invalid(
                    "outside-agent sign-ins are answered by the daemon, not the hub".into(),
                ))
            }
        }
    }

    /// One background pass: upstream health and token expiry.
    pub async fn health_tick(&self) {
        self.upstreams.health_tick().await;
        self.sessions.prune_expired();
    }

    /// Stops every upstream and the event bridge.
    pub async fn shutdown(&self) {
        let bridge = self
            .bridge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(bridge) = bridge {
            bridge.abort();
        }
        self.upstreams.shutdown().await;
    }
}

/// A successful reply to a UI request.
#[derive(Debug)]
pub enum McpReply {
    /// Every server.
    Servers(Vec<McpServerView>),
    /// One server.
    Server(McpServerView),
    /// An import preview.
    Preview(McpImportPreview),
    /// Servers created by an import.
    Imported(Vec<McpServerView>),
    /// One conflict resolution's result.
    Resolved(Option<McpServerView>),
    /// Tools.
    Tools {
        /// Server name.
        server: String,
        /// Qualified tools.
        tools: Vec<McpToolInfo>,
    },
    /// One diagnostic call.
    Call(rein_protocol::McpTestCallResult),
    /// Where MCP sync stands (ADR-136).
    SyncStatus(rein_protocol::McpSyncStatus),
    /// A sign-in waiting for the person (ADR-265).
    SignIn(McpSignIn),
    /// The request changed state but returns nothing.
    Ack,
}

/// Refuses secret values sync could not seal whole (ADR-136): one server's
/// must fit a packet.
fn check_values_size(transport: &McpTransportInput) -> Result<(), HubError> {
    let size: usize = match transport {
        McpTransportInput::Stdio { env, .. } => env.as_slice(),
        McpTransportInput::Http { headers, .. } | McpTransportInput::Sse { headers, .. } => {
            headers.as_slice()
        }
    }
    .iter()
    .map(|secret| secret.name.len() + secret.value.as_deref().map_or(0, str::len))
    .sum();
    if size > crate::seal::MAX_VALUES {
        return Err(HubError::Invalid(format!(
            "this server's secret values are too large ({} KiB at most)",
            crate::seal::MAX_VALUES / 1024
        )));
    }
    Ok(())
}

/// The secret kind a transport's values are stored under: `env` for a
/// child process, `header` for HTTP.
pub fn secret_kind(transport: &StoredTransport) -> &'static str {
    match transport {
        StoredTransport::Stdio { .. } => "env",
        StoredTransport::Http { .. } | StoredTransport::Sse { .. } => "header",
    }
}

/// Where a server with this transport signs in (ADR-265), or `None` when it
/// does not: a local command, or one with its own `Authorization` header.
fn sign_in_url(transport: &StoredTransport) -> Option<&str> {
    match transport {
        StoredTransport::Stdio { .. } => None,
        StoredTransport::Http { url, headers } | StoredTransport::Sse { url, headers } => headers
            .iter()
            .all(|header| !header.name.eq_ignore_ascii_case("authorization"))
            .then_some(url),
    }
}

/// The upstream configuration of `record`, its secret values given by
/// `resolve` (name to value, for the references it is handed), and its
/// sign-in from `sign_ins`.
fn config_of(
    record: &ServerRecord,
    resolve: impl Fn(&[StoredSecret]) -> Result<BTreeMap<String, String>, HubError>,
    sign_ins: &SignIns,
) -> Result<UpstreamConfig, HubError> {
    // First, for every transport and also when a value is missing: a sign-in
    // never outlives the server it was made for.
    let auth = sign_ins.for_server(&record.id, sign_in_url(&record.transport));
    Ok(match &record.transport {
        StoredTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => UpstreamConfig::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone().map(PathBuf::from),
            env: resolve(env)?,
        },
        StoredTransport::Http { url, headers } => UpstreamConfig::Http {
            url: url.clone(),
            headers: resolve(headers)?,
            auth,
        },
        StoredTransport::Sse { url, headers } => UpstreamConfig::Sse {
            url: url.clone(),
            headers: resolve(headers)?,
            auth,
        },
    })
}

fn required_url(url: &str) -> Result<String, HubError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(HubError::Invalid("the URL must not be empty".into()));
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(HubError::Invalid(
            "the URL must start with http:// or https://".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// The resource link prefix a 1.x hub handed out.
const LEGACY_RESOURCE_SCHEME: &str = "h4rn-resource://";

/// Encodes an upstream resource URI so it is unambiguous in the flat list.
pub fn encode_resource_uri(server: &str, uri: &str) -> String {
    format!("rein-resource://{server}/{}", hex::encode(uri))
}

/// Reverses [`encode_resource_uri`].
pub fn decode_resource_uri(qualified: &str) -> Option<(String, String)> {
    // A resource link an agent got from a 1.x hub keeps resolving (ADR-066).
    let rest = qualified
        .strip_prefix("rein-resource://")
        .or_else(|| qualified.strip_prefix(LEGACY_RESOURCE_SCHEME))?;
    let (server, encoded) = rest.split_once('/')?;
    let uri = String::from_utf8(hex::decode(encoded).ok()?).ok()?;
    Some((server.to_owned(), uri))
}

/// The input that adds `server` under `name`. One its harness had switched
/// off is off on this computer (`host`), the switch on the server's row.
fn import_input(name: &str, server: &ImportedServer, host: &HostId) -> McpServerInput {
    let transport = match &server.transport {
        ImportedTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => McpTransportInput::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
            env: env
                .iter()
                .map(|secret| McpSecretInput {
                    name: secret.name.clone(),
                    value: Some(secret.value.clone()),
                })
                .collect(),
        },
        ImportedTransport::Http { url, headers } => McpTransportInput::Http {
            url: url.clone(),
            headers: headers
                .iter()
                .map(|secret| McpSecretInput {
                    name: secret.name.clone(),
                    value: Some(secret.value.clone()),
                })
                .collect(),
        },
        ImportedTransport::Sse { url, headers } => McpTransportInput::Sse {
            url: url.clone(),
            headers: headers
                .iter()
                .map(|secret| McpSecretInput {
                    name: secret.name.clone(),
                    value: Some(secret.value.clone()),
                })
                .collect(),
        },
    };
    let mut enabled = McpEnabledMatrix::default();
    if !server.enabled {
        enabled.set_machine(host.clone(), false);
    }
    McpServerInput {
        name: name.to_owned(),
        transport,
        tags: Vec::new(),
        enabled,
    }
}

/// The most a built-in `rein__` tool hands a client in one result (ADR-224).
/// Claude Code refuses an MCP result over about 25,000 tokens, so a long
/// subagent report or thread read became an error the agent could not read,
/// and asking again returned the same error. 80 KiB stays under that.
pub const PROVIDER_MAX_OUTPUT_BYTES: usize = 80 * 1024;

/// Fits a built-in tool's text in [`PROVIDER_MAX_OUTPUT_BYTES`]. Only text
/// and the structured copy count: image, audio and blob blocks (a
/// `device_screenshot` or browser screenshot) have their own limits where
/// they are made and are never cut, because a base64 image cut short is a
/// corrupt file the model API refuses. The structured copy usually repeats
/// the text, so it goes first; the text is then cut with one note that says
/// how to read the rest.
fn cap_provider_output(result: &mut CallToolResult) {
    let structured = result.structured_content.as_ref().map_or(0, |value| {
        serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
    });
    if structured.saturating_add(result.text_bytes()) <= PROVIDER_MAX_OUTPUT_BYTES {
        return;
    }
    result.structured_content = None;
    result.cap_text_output(
        PROVIDER_MAX_OUTPUT_BYTES,
        "[rein: this result was too long to send whole. Ask for less at a time \
         (a smaller page, a later offset or a narrower question) to read the rest.]",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::EchoProvider;
    use crate::registry::{MemoryRegistry, SqliteRegistry};
    use crate::secrets::MemorySecretStore;
    use rein_protocol::ThreadId;
    use serde_json::json;
    use std::time::Duration;

    async fn hub() -> Arc<McpHub> {
        let hub = Arc::new(
            McpHub::open(
                HostId::new("host_a"),
                Arc::new(MemoryRegistry::new()),
                Arc::new(MemorySecretStore::new()),
                UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        );
        hub.register_provider(Arc::new(EchoProvider::new("test")));
        hub
    }

    fn scope() -> McpScope {
        McpScope::harness(
            HarnessKind::ClaudeCode,
            HostId::new("host_a"),
            Some(ThreadId::new("th_1")),
        )
    }

    /// Regression: built-in tool results had no size cap, so a long one
    /// went to the harness whole and Claude Code refused it as too large.
    #[tokio::test]
    async fn a_long_built_in_tool_result_is_cut_with_a_note() {
        let hub = hub().await;
        let message = "é".repeat(PROVIDER_MAX_OUTPUT_BYTES);
        let context = ToolCallContext::new(scope(), "rein", Duration::from_secs(30));
        let result = hub
            .call_tool(
                &scope(),
                "rein__echo",
                json!({"message": message}),
                &context,
            )
            .await
            .unwrap();
        let size: usize = result
            .content
            .iter()
            .map(crate::types::Content::size_bytes)
            .sum();
        assert!(size <= PROVIDER_MAX_OUTPUT_BYTES + 512, "{size} bytes");
        let text = result.text_output();
        assert!(text.starts_with("éé"), "the start is kept");
        assert!(
            text.contains("Ask for less at a time"),
            "and says how to read on"
        );

        // A short one is untouched.
        let short = hub
            .call_tool(&scope(), "rein__echo", json!({"message": "hi"}), &context)
            .await
            .unwrap();
        assert_eq!(short.text_output(), "hi");
    }

    /// Regression (WP44 r1 P0): the cap counted and cut image data, so a
    /// `device_screenshot` JPEG became a corrupt base64 prefix and its
    /// "W×H pixels" text was dropped.
    #[test]
    fn images_are_never_cut_and_their_text_survives() {
        let image = "A".repeat(200 * 1024);
        let mut result = CallToolResult {
            content: vec![
                crate::types::Content::Image {
                    data: image.clone(),
                    mime_type: "image/jpeg".into(),
                },
                crate::types::Content::text("1280×720 pixels"),
            ],
            structured_content: None,
            is_error: false,
            meta: None,
        };
        let before = result.clone();
        cap_provider_output(&mut result);
        assert_eq!(result, before, "nothing to cut: the text is small");
        match &result.content[0] {
            crate::types::Content::Image { data, .. } => assert_eq!(data, &image),
            other => panic!("image moved: {other:?}"),
        }
        assert_eq!(result.text_output(), "1280×720 pixels");
    }

    #[test]
    fn huge_text_is_cut_on_a_char_boundary_with_one_note_and_images_kept() {
        let image = "B".repeat(200 * 1024);
        let mut result = CallToolResult {
            content: vec![
                crate::types::Content::text("é".repeat(PROVIDER_MAX_OUTPUT_BYTES)),
                crate::types::Content::Image {
                    data: image.clone(),
                    mime_type: "image/png".into(),
                },
                crate::types::Content::text("dropped"),
            ],
            structured_content: None,
            is_error: false,
            meta: None,
        };
        cap_provider_output(&mut result);
        let texts: Vec<&str> = result
            .content
            .iter()
            .filter_map(crate::types::Content::as_text)
            .collect();
        assert_eq!(texts.len(), 2, "the cut text and ONE note: {texts:?}");
        assert!(texts[0].len() <= PROVIDER_MAX_OUTPUT_BYTES);
        assert!(texts[0].chars().all(|c| c == 'é'), "cut on a char boundary");
        assert!(texts[1].contains("Ask for less at a time"));
        assert!(!texts.iter().any(|t| t.contains("truncated at")));
        assert!(
            result
                .content
                .iter()
                .any(|c| matches!(c, crate::types::Content::Image { data, .. } if data == &image))
        );
    }

    #[test]
    fn a_long_structured_copy_is_left_out_first() {
        let mut result = CallToolResult {
            content: vec![crate::types::Content::text("summary")],
            structured_content: Some(json!({"report": "x".repeat(PROVIDER_MAX_OUTPUT_BYTES)})),
            is_error: false,
            meta: None,
        };
        cap_provider_output(&mut result);
        assert!(result.structured_content.is_none());
        assert_eq!(result.text_output(), "summary", "the text fit, so no note");

        let mut small = CallToolResult {
            content: vec![crate::types::Content::text("summary")],
            structured_content: Some(json!({"n": 1})),
            is_error: false,
            meta: None,
        };
        cap_provider_output(&mut small);
        assert_eq!(small.structured_content, Some(json!({"n": 1})));
    }

    #[tokio::test]
    async fn discovery_starts_independent_reads_and_restores_order_even_with_a_stall() {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let reads = (0..3)
            .map(|index| {
                let barrier = Arc::clone(&barrier);
                async move {
                    if index == 1 {
                        std::future::pending::<()>().await;
                    }
                    barrier.wait().await;
                    if index == 0 {
                        tokio::task::yield_now().await;
                    }
                    index
                }
            })
            .collect();
        assert_eq!(discover(reads, Duration::from_millis(200)).await, [0, 2]);
    }

    #[tokio::test]
    async fn providers_and_upstreams_share_one_namespace() {
        let hub = hub().await;
        let tools = hub.list_tools(&scope()).await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "rein__echo"));
    }

    #[tokio::test]
    async fn upsert_persists_only_secret_references() {
        let registry = Arc::new(SqliteRegistry::open_memory().await.unwrap());
        let secrets = Arc::new(MemorySecretStore::new());
        let hub = Arc::new(
            McpHub::open(
                HostId::new("host_a"),
                registry.clone(),
                secrets.clone(),
                UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        );
        let view = hub
            .upsert(McpServerInput {
                name: "GitHub".into(),
                transport: McpTransportInput::Stdio {
                    command: "npx".into(),
                    args: vec!["-y".into(), "server".into()],
                    cwd: None,
                    env: vec![McpSecretInput {
                        name: "GITHUB_TOKEN".into(),
                        value: Some("ghp_secret".into()),
                    }],
                },
                tags: Vec::new(),
                enabled: McpEnabledMatrix::default(),
            })
            .await
            .unwrap();
        assert_eq!(view.name, "github");
        let record = registry.get("github").await.unwrap().unwrap();
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("ghp_secret"));
        assert!(json.contains("mcp/srv_"));
        assert!(
            secrets
                .get(&record.transport.secrets()[0].secret_id)
                .unwrap()
                .is_some()
        );
    }

    /// ADR-151: an `op://` value is stored as the reference; one 1Password
    /// could never read is refused when it is saved.
    #[tokio::test]
    async fn op_references_are_kept_and_malformed_ones_refused() {
        let secrets = Arc::new(MemorySecretStore::new());
        let hub = Arc::new(
            McpHub::open(
                HostId::new("host_a"),
                Arc::new(MemoryRegistry::new()),
                secrets.clone(),
                UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        );
        let input = |value: &str| McpServerInput {
            name: "vaulted".into(),
            transport: McpTransportInput::Http {
                url: "https://example.invalid/mcp".into(),
                headers: vec![McpSecretInput {
                    name: "Authorization".into(),
                    value: Some(value.into()),
                }],
            },
            tags: Vec::new(),
            enabled: McpEnabledMatrix::default(),
        };
        let error = hub.upsert(input("op://Private/item")).await.unwrap_err();
        assert!(error.to_string().contains("1Password reference"), "{error}");
        hub.upsert(input("op://Private/GitHub/token"))
            .await
            .unwrap();
        let record = hub.registry().get("vaulted").await.unwrap().unwrap();
        assert_eq!(
            secrets
                .get(&record.transport.secrets()[0].secret_id)
                .unwrap()
                .as_deref(),
            Some("op://Private/GitHub/token")
        );
    }

    /// Review round 3: a synced packet that lacks one of the server's values
    /// overwrites none of them.
    #[tokio::test]
    async fn a_synced_packet_missing_a_value_overwrites_nothing() {
        let secrets = Arc::new(MemorySecretStore::new());
        let hub = Arc::new(
            McpHub::open(
                HostId::new("host_a"),
                Arc::new(MemoryRegistry::new()),
                secrets.clone(),
                UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        );
        let value = |tag: &str| format!("{tag}-{}", "k7".repeat(10));
        let input = |name: &str| McpSecretInput {
            name: name.into(),
            value: Some(value(&format!("old-{name}"))),
        };
        hub.upsert(McpServerInput {
            name: "two".into(),
            transport: McpTransportInput::Stdio {
                command: "npx".into(),
                args: Vec::new(),
                cwd: None,
                env: vec![input("A_TOKEN"), input("B_TOKEN")],
            },
            tags: Vec::new(),
            enabled: McpEnabledMatrix::default(),
        })
        .await
        .unwrap();
        let record = hub.registry().get("two").await.unwrap().unwrap();
        let before: Vec<Option<String>> = record
            .transport
            .secrets()
            .iter()
            .map(|secret| secrets.get(&secret.secret_id).unwrap())
            .collect();
        // Only A_TOKEN in the packet (the first value the record names).
        let packet: BTreeMap<String, String> =
            [("env/A_TOKEN".to_owned(), value("new-A_TOKEN"))].into();
        assert!(hub.stage_synced(&record, &packet).is_err());
        let after: Vec<Option<String>> = record
            .transport
            .secrets()
            .iter()
            .map(|secret| secrets.get(&secret.secret_id).unwrap())
            .collect();
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn secret_values_never_reach_the_view() {
        let hub = hub().await;
        let view = hub
            .upsert(McpServerInput {
                name: "remote".into(),
                transport: McpTransportInput::Http {
                    url: "https://example.test/mcp".into(),
                    headers: vec![McpSecretInput {
                        name: "Authorization".into(),
                        value: Some("Bearer super-secret".into()),
                    }],
                },
                tags: Vec::new(),
                enabled: McpEnabledMatrix::default(),
            })
            .await
            .unwrap();
        let json = serde_json::to_string(&view).unwrap();
        assert!(json.contains("Authorization"));
        assert!(!json.contains("super-secret"));
    }

    #[tokio::test]
    async fn a_disabled_harness_does_not_see_the_server() {
        let hub = hub().await;
        hub.upsert(McpServerInput {
            name: "local".into(),
            transport: McpTransportInput::Stdio {
                command: "true".into(),
                args: Vec::new(),
                cwd: None,
                env: Vec::new(),
            },
            tags: Vec::new(),
            enabled: McpEnabledMatrix::default(),
        })
        .await
        .unwrap();
        hub.set_enabled("local", Some(HarnessKind::ClaudeCode), None, false)
            .await
            .unwrap();
        let scope = scope();
        assert!(
            !hub.visible_records(&scope)
                .await
                .unwrap()
                .iter()
                .any(|record| record.name == "local")
        );
    }

    #[tokio::test]
    async fn tool_calls_go_through_the_provider() {
        let hub = hub().await;
        let context = ToolCallContext::new(scope(), "rein", Duration::from_secs(1));
        let result = hub
            .call_tool(&scope(), "rein__echo", json!({"message": "hi"}), &context)
            .await
            .unwrap();
        assert_eq!(result.text_output(), "hi");
    }

    #[test]
    fn resource_uris_round_trip() {
        let uri = "file:///tmp/a b.txt";
        let encoded = encode_resource_uri("files", uri);
        assert_eq!(
            decode_resource_uri(&encoded),
            Some(("files".into(), uri.into()))
        );
        assert_eq!(decode_resource_uri("file:///tmp/x"), None);
        // A link a 1.x hub handed out still resolves.
        let legacy = encoded.replacen("rein-resource://", "h4rn-resource://", 1);
        assert_eq!(
            decode_resource_uri(&legacy),
            Some(("files".into(), uri.into()))
        );
    }

    #[test]
    fn import_input_keeps_secret_values_for_the_store_only() {
        let server = ImportedServer {
            name: "x".into(),
            origin: "test".into(),
            enabled: true,
            reads: Vec::new(),
            missing: Vec::new(),
            transport: ImportedTransport::Http {
                url: "https://x".into(),
                headers: vec![import::ImportedSecret {
                    name: "Authorization".into(),
                    value: "secret".into(),
                }],
            },
        };
        let input = import_input("x", &server, &HostId::new("host_a"));
        let json = serde_json::to_string(&input).unwrap();
        assert!(json.contains("secret"));
    }

    /// Importing with names applies only the entries the user checked.
    #[tokio::test]
    async fn apply_import_applies_only_the_named_candidates() {
        let hub = hub().await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join(".mcp.json"),
            json!({
                "mcpServers": {
                    "rein-import-keep": { "command": "npx", "args": ["keep"] },
                    "rein-import-skip": { "command": "npx", "args": ["skip"] }
                }
            })
            .to_string(),
        )
        .unwrap();
        let root = Some(workspace.path().display().to_string());
        let applied = hub
            .apply_import(
                HarnessKind::ClaudeCode,
                root,
                Some(vec!["rein-import-keep".into()]),
            )
            .await
            .unwrap();
        let names: Vec<&str> = applied.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, ["rein-import-keep"]);
        assert!(
            hub.registry
                .get("rein-import-skip")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// A server its harness had off arrives off here, and one whose variable
    /// is not set says so instead of keeping the reference as the value.
    #[tokio::test]
    async fn an_import_keeps_a_server_off_and_names_an_unset_variable() {
        let hub = hub().await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join(".mcp.json"),
            json!({ "mcpServers": {
                "rein-import-off": { "command": "npx", "disabled": true },
                "rein-import-unset": {
                    "command": "npx",
                    "env": { "TOKEN": "${REIN_TEST_IMPORT_NEVER_SET}" }
                }
            } })
            .to_string(),
        )
        .unwrap();
        let applied = hub
            .apply_import(
                HarnessKind::ClaudeCode,
                Some(workspace.path().display().to_string()),
                Some(vec!["rein-import-off".into(), "rein-import-unset".into()]),
            )
            .await
            .unwrap();
        let host = HostId::new("host_a");
        let [off, unset] = applied.as_slice() else {
            panic!("expected two servers: {applied:?}");
        };
        assert_eq!(off.name, "rein-import-off");
        assert!(!off.enabled.is_enabled(HarnessKind::ClaudeCode, &host));
        assert!(!off.enabled.is_enabled(HarnessKind::Codex, &host));
        assert_eq!(off.last_error, None);

        assert!(unset.enabled.is_enabled(HarnessKind::ClaudeCode, &host));
        assert!(matches!(
            &unset.transport,
            rein_protocol::McpTransportView::Stdio { env_keys, .. } if env_keys.is_empty()
        ));
        let listed = hub.server("rein-import-unset").await.unwrap();
        for view in [unset, &listed] {
            let error = view.last_error.as_deref().unwrap_or_default();
            assert!(error.contains("not set"), "{error}");
            assert!(error.contains("REIN_TEST_IMPORT_NEVER_SET"), "{error}");
        }
    }

    /// A rename makes a new server and never replaces one rein already has.
    #[tokio::test]
    async fn resolve_import_refuses_a_rename_onto_a_taken_name() {
        let hub = hub().await;
        for name in ["rein-import-dup", "rein-import-taken"] {
            hub.upsert(McpServerInput {
                name: name.into(),
                transport: McpTransportInput::Stdio {
                    command: "npx".into(),
                    args: vec!["mine".into()],
                    cwd: None,
                    env: Vec::new(),
                },
                tags: Vec::new(),
                enabled: McpEnabledMatrix::default(),
            })
            .await
            .unwrap();
        }
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join(".mcp.json"),
            json!({ "mcpServers": { "rein-import-dup": { "command": "npx", "args": ["theirs"] } } })
                .to_string(),
        )
        .unwrap();
        let error = hub
            .resolve_import(
                HarnessKind::ClaudeCode,
                "rein-import-dup",
                McpConflictResolution::Rename {
                    name: "Rein-Import-Taken".into(),
                },
                Some(workspace.path().display().to_string()),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Conflict(name) if name == "rein-import-taken"));
    }

    /// Two renames racing onto one free name: one creates it, the other is refused.
    #[tokio::test]
    async fn concurrent_renames_onto_one_name_create_it_once() {
        let hub = hub().await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join(".mcp.json"),
            json!({ "mcpServers": {
                "rein-race-a": { "command": "npx", "args": ["a"] },
                "rein-race-b": { "command": "npx", "args": ["b"] }
            } })
            .to_string(),
        )
        .unwrap();
        let root = Some(workspace.path().display().to_string());
        let rename = |name: &'static str| {
            let hub = hub.clone();
            let root = root.clone();
            async move {
                hub.resolve_import(
                    HarnessKind::ClaudeCode,
                    name,
                    McpConflictResolution::Rename {
                        name: "rein-race-target".into(),
                    },
                    root,
                )
                .await
            }
        };
        let (first, second) = tokio::join!(rename("rein-race-a"), rename("rein-race-b"));
        let refused = [&first, &second]
            .iter()
            .filter(|result| matches!(result, Err(HubError::Conflict(_))))
            .count();
        assert_eq!(refused, 1, "{first:?} / {second:?}");
        assert!(first.is_ok() || second.is_ok());
    }

    // ---- The MCP editor: create, update and rename (WP57) ----------------

    /// A secret-shaped value made at run time, never a literal.
    fn secret_value(tag: &str) -> String {
        format!("tok-{tag}-{}", "q9".repeat(10))
    }

    fn stdio(name: &str, command: &str, token: Option<String>) -> McpServerInput {
        McpServerInput {
            name: name.into(),
            transport: McpTransportInput::Stdio {
                command: command.into(),
                args: vec!["--stdio".into()],
                cwd: None,
                env: token
                    .map(|value| {
                        vec![McpSecretInput {
                            name: "TOKEN".into(),
                            value: Some(value),
                        }]
                    })
                    .unwrap_or_default(),
            },
            tags: vec!["work".into()],
            enabled: McpEnabledMatrix::default(),
        }
    }

    fn command_change(command: &str) -> McpTransportInput {
        McpTransportInput::Stdio {
            command: command.into(),
            args: vec!["--stdio".into()],
            cwd: None,
            env: vec![McpSecretInput {
                name: "TOKEN".into(),
                value: None,
            }],
        }
    }

    fn expected_of(view: &McpServerView) -> rein_protocol::McpServerExpected {
        rein_protocol::McpServerExpected {
            name: view.name.clone(),
            transport: view.transport.clone(),
            revision: view.revision.clone(),
        }
    }

    async fn editor_hub() -> (Arc<McpHub>, Arc<MemorySecretStore>) {
        let secrets = Arc::new(MemorySecretStore::new());
        let hub = Arc::new(
            McpHub::open(
                HostId::new("host_a"),
                Arc::new(SqliteRegistry::open_memory().await.unwrap()),
                secrets.clone(),
                UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        );
        (hub, secrets)
    }

    async fn token_of(hub: &McpHub, secrets: &MemorySecretStore, name: &str) -> Option<String> {
        let record = hub.registry().get(name).await.unwrap()?;
        let secret = record.transport.secrets().first()?.secret_id.clone();
        secrets.get(&secret).unwrap()
    }

    async fn command_of(hub: &McpHub, name: &str) -> Option<String> {
        match hub.registry().get(name).await.unwrap()?.transport {
            StoredTransport::Stdio { command, .. } => Some(command),
            _ => None,
        }
    }

    /// Bug (b): Add with a taken name replaced that server's transport and
    /// secrets. `create` refuses and writes nothing.
    #[tokio::test]
    async fn create_never_replaces_a_server_with_the_same_name() {
        let (hub, secrets) = editor_hub().await;
        hub.create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        let refused = hub
            .handle_request(McpRequest::Create {
                input: stdio("GitHub", "other", Some(secret_value("b"))),
            })
            .await;
        let error = match refused {
            Err(error) => error,
            Ok(_) => panic!("a taken name must be refused"),
        };
        assert!(matches!(error, HubError::Conflict(ref name) if name == "github"));
        assert_eq!(error.into_proto().code, ProtoErrorCode::Conflict);
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some("npx"));
        assert_eq!(
            token_of(&hub, &secrets, "github").await,
            Some(secret_value("a"))
        );
    }

    /// Bug (a): a save from an editor opened before the server was removed
    /// elsewhere brought it back. `update` refuses with `NotFound`.
    #[tokio::test]
    async fn update_never_brings_back_a_removed_server() {
        let (hub, _) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        hub.remove("github").await.unwrap();
        let error = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("uvx")),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::NotFound(_)), "{error:?}");
        assert!(hub.list_servers().await.unwrap().is_empty());

        // A new server added under the same name since is another server:
        // the old editor is refused, not pointed at it (t3code #52388).
        let replacement = hub
            .create(stdio("github", "docker", Some(secret_value("c"))))
            .await
            .unwrap();
        assert_ne!(replacement.id, view.id);
        let error = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("uvx")),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::NotFound(_)), "{error:?}");
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some("docker"));
    }

    /// Bug (d): an enable switch flipped elsewhere while the editor was open
    /// was reverted by its save. A patch never carries the switches or tags.
    #[tokio::test]
    async fn update_keeps_switches_and_tags_changed_elsewhere() {
        let (hub, secrets) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        hub.set_enabled("github", Some(HarnessKind::Codex), None, false)
            .await
            .unwrap();
        let saved = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("uvx")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(saved.id, view.id);
        assert!(
            !saved
                .enabled
                .is_enabled(HarnessKind::Codex, &HostId::new("host_a")),
            "the switch flipped elsewhere stays off"
        );
        assert_eq!(saved.tags, vec!["work".to_owned()]);
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some("uvx"));
        assert_eq!(
            token_of(&hub, &secrets, "github").await,
            Some(secret_value("a")),
            "a secret given no value keeps the stored one"
        );
    }

    /// Counts the changes the hub reports to sync.
    #[derive(Default)]
    struct CountingSync(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl SyncHook for CountingSync {
        async fn local_change(&self, _server_id: &str) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        async fn annotate(&self, _views: &mut Vec<McpServerView>) {}
        async fn status(&self) -> rein_protocol::McpSyncStatus {
            unimplemented!("not used by the editor tests")
        }
        async fn confirm(&self, _: &str, _: &str, _: bool) -> Result<(), HubError> {
            unimplemented!("not used by the editor tests")
        }
        async fn resolve(
            &self,
            _: &str,
            _: rein_protocol::McpSyncResolution,
        ) -> Result<(), HubError> {
            unimplemented!("not used by the editor tests")
        }
    }

    /// Save on an unchanged form sends an empty patch: the server is not
    /// written again and sync is not told it changed.
    #[tokio::test]
    async fn an_empty_patch_writes_and_syncs_nothing() {
        let (hub, _) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        let sync = Arc::new(CountingSync::default());
        let hook: Arc<dyn SyncHook> = sync.clone();
        hub.set_sync(Arc::downgrade(&hook));
        let before = hub.registry().get("github").await.unwrap().unwrap();

        let saved = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch::default(),
            )
            .await
            .unwrap();

        assert_eq!(saved.id, view.id);
        assert_eq!(saved.revision, view.revision);
        let after = hub.registry().get("github").await.unwrap().unwrap();
        assert_eq!(
            after.updated_at, before.updated_at,
            "the row is not rewritten"
        );
        assert_eq!(sync.0.load(std::sync::atomic::Ordering::SeqCst), 0);

        // A real change is still written and reported.
        hub.update(
            &view.id,
            &expected_of(&saved),
            rein_protocol::McpServerPatch {
                transport: Some(command_change("uvx")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(sync.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Two editors open on one server, or one open while another computer
    /// changes it: the later save is refused and the first change stays.
    #[tokio::test]
    async fn update_refuses_a_server_changed_elsewhere() {
        let (hub, secrets) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        let first = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("uvx")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let error = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("docker")),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Changed(ref name) if name == "github"));
        assert_eq!(error.into_proto().code, ProtoErrorCode::Conflict);
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some("uvx"));

        // Only a secret value changed elsewhere (the transport reads the
        // same): the revision tells, and the value set there is kept.
        let mut changed = stdio("github", "uvx", Some(secret_value("b")));
        changed.tags = vec!["work".into()];
        hub.upsert(changed).await.unwrap();
        let error = hub
            .update(
                &first.id,
                &expected_of(&first),
                rein_protocol::McpServerPatch {
                    name: Some("gh".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Changed(_)), "{error:?}");
        assert_eq!(
            token_of(&hub, &secrets, "github").await,
            Some(secret_value("b"))
        );
        assert!(hub.registry().get("gh").await.unwrap().is_none());

        // Renamed elsewhere: refused too.
        let current = hub.server("github").await.unwrap();
        hub.update(
            &current.id,
            &expected_of(&current),
            rein_protocol::McpServerPatch {
                name: Some("gh".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let error = hub
            .update(
                &current.id,
                &expected_of(&current),
                rein_protocol::McpServerPatch {
                    transport: Some(command_change("docker")),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Changed(ref name) if name == "gh"));
    }

    /// Two saves from the same snapshot at once: the edit lock lets one
    /// through and refuses the other, so neither overwrites the other.
    #[tokio::test]
    async fn concurrent_saves_from_one_snapshot_let_exactly_one_through() {
        let (hub, _) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        let expected = expected_of(&view);
        let patch = |command: &str| rein_protocol::McpServerPatch {
            transport: Some(command_change(command)),
            ..Default::default()
        };
        let (left, right) = tokio::join!(
            hub.update(&view.id, &expected, patch("uvx")),
            hub.update(&view.id, &expected, patch("docker")),
        );
        let winner = match (&left, &right) {
            (Ok(_), Err(HubError::Changed(_))) => "uvx",
            (Err(HubError::Changed(_)), Ok(_)) => "docker",
            other => panic!("exactly one save goes through: {other:?}"),
        };
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some(winner));
        assert_eq!(hub.list_servers().await.unwrap().len(), 1);

        // Two Adds of one name at once: one server, never a replaced one.
        let (left, right) = tokio::join!(
            hub.create(stdio("linear", "npx", Some(secret_value("l")))),
            hub.create(stdio("linear", "uvx", Some(secret_value("r")))),
        );
        assert_eq!(
            [left.is_ok(), right.is_ok()]
                .iter()
                .filter(|ok| **ok)
                .count(),
            1
        );
        assert_eq!(hub.list_servers().await.unwrap().len(), 2);
    }

    /// Bug (c): a rename wrote a new server and left the old one, or
    /// overwrote the server that had the name. Now it renames in place.
    #[tokio::test]
    async fn rename_keeps_the_id_secrets_and_shares_and_frees_the_old_name() {
        let (hub, secrets) = editor_hub().await;
        let view = hub
            .create(stdio("github", "npx", Some(secret_value("a"))))
            .await
            .unwrap();
        hub.share("github", HostId::new("host_b"), McpSharePolicy::default())
            .await
            .unwrap();
        let other = hub
            .create(stdio("gitlab", "glab", Some(secret_value("g"))))
            .await
            .unwrap();

        // Onto a taken name: refused, both untouched.
        let error = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    name: Some("GitLab".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Conflict(ref name) if name == "gitlab"));
        assert_eq!(command_of(&hub, "gitlab").await.as_deref(), Some("glab"));
        assert_eq!(command_of(&hub, "github").await.as_deref(), Some("npx"));
        assert_eq!(hub.server("gitlab").await.unwrap().id, other.id);

        // To a reserved name: refused.
        let error = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    name: Some("rein".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, HubError::Name(_)), "{error:?}");

        let renamed = hub
            .update(
                &view.id,
                &expected_of(&view),
                rein_protocol::McpServerPatch {
                    name: Some("GH".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(renamed.id, view.id);
        assert_eq!(renamed.name, "gh");
        assert_eq!(
            renamed.revision, view.revision,
            "a rename is the same upstream"
        );
        assert_eq!(renamed.shared_to, vec![HostId::new("host_b")]);
        let names: Vec<String> = hub
            .list_servers()
            .await
            .unwrap()
            .into_iter()
            .map(|server| server.name)
            .collect();
        assert_eq!(names, vec!["gh".to_owned(), "gitlab".to_owned()]);
        assert_eq!(
            token_of(&hub, &secrets, "gh").await,
            Some(secret_value("a"))
        );
        assert_eq!(
            token_of(&hub, &secrets, "gitlab").await,
            Some(secret_value("g"))
        );
    }
}
