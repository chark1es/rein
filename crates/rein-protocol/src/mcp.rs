//! The MCP hub contract (ADR-006).
//!
//! The daemon runs exactly one MCP hub per machine. These types are what the UI
//! and remote devices use to browse, configure, share and test the user's MCP
//! servers; they are deliberately **not** the MCP wire protocol itself. The
//! hub speaks MCP 2025-06-18 (and the two older revisions it negotiates) to
//! harnesses and upstream servers inside `rein-mcp`, where that protocol is an
//! implementation detail.
//!
//! Two rules shape the contract:
//!
//! - A secret value is **write-only**. It may be sent to the daemon when a
//!   server is added or updated, but it is never returned. Reads expose only
//!   the environment/header *names*.
//! - A server's transport is described by [`McpTransportView`] in every
//!   response. A shared server appears on the receiving machine with
//!   [`McpServerView::runs_on`] naming the machine that actually executes it,
//!   so a phone can tell "my laptop runs this" from "this phone proxies it".
//!
//! The types are append-only: new optional fields and new enum variants are
//! safe because the UI tolerates unknown variants (ADR-002).

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::common::HarnessKind;
use crate::ids::{HostId, ThreadId};
use crate::text_generation::TextGeneratorId;

/// How a configured MCP server is reached.
///
/// The view never contains a credential. `env_keys`/`header_keys` name the
/// values the daemon holds in its secret store, which is enough for the UI to
/// show "3 environment variables" without revealing any of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportView {
    /// A child process speaking MCP over stdin/stdout.
    Stdio {
        /// Executable path or command name.
        command: String,
        /// Arguments passed verbatim.
        args: Vec<String>,
        /// Working directory, when one was configured.
        cwd: Option<String>,
        /// Names of the environment variables whose values are stored as
        /// secrets.
        env_keys: Vec<String>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Names of the headers whose values are stored as secrets.
        header_keys: Vec<String>,
    },
    /// A legacy HTTP+SSE endpoint.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Names of the headers whose values are stored as secrets.
        header_keys: Vec<String>,
    },
}

impl McpTransportView {
    /// Short transport label (`stdio`, `http`, `sse`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "http",
            Self::Sse { .. } => "sse",
        }
    }
}

/// One secret-valued environment variable or header.
///
/// On an update, a `None` value keeps the stored secret; `Some("")` clears it.
/// The value is never echoed back in any response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSecretInput {
    /// Environment variable or header name.
    pub name: String,
    /// New value, or `None` to keep the stored one.
    pub value: Option<String>,
}

/// Transport configuration supplied when adding or updating a server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportInput {
    /// A child process.
    Stdio {
        /// Executable path or command name.
        command: String,
        /// Arguments passed verbatim.
        #[serde(default)]
        args: Vec<String>,
        /// Working directory.
        #[serde(default)]
        cwd: Option<String>,
        /// Environment variables; every value is stored as a secret.
        #[serde(default)]
        env: Vec<McpSecretInput>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Headers; every value is stored as a secret.
        #[serde(default)]
        headers: Vec<McpSecretInput>,
    },
    /// A legacy HTTP+SSE endpoint.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Headers; every value is stored as a secret.
        #[serde(default)]
        headers: Vec<McpSecretInput>,
    },
}

/// One per-harness enable switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpHarnessToggle {
    /// Harness adapter.
    pub harness: HarnessKind,
    /// Whether the server is visible to sessions of this harness.
    pub enabled: bool,
}

/// One per-machine enable switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpMachineToggle {
    /// Machine (a daemon host).
    pub machine: HostId,
    /// Whether the server is visible to sessions on this machine.
    pub enabled: bool,
}

/// The two-dimensional enable matrix: harness kind and machine.
///
/// A missing entry means **enabled**, so a newly added server appears
/// everywhere until the user turns it off somewhere. This is the behaviour the
/// hub's tool filtering implements.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpEnabledMatrix {
    /// Per-harness overrides.
    #[serde(default)]
    pub by_harness: Vec<McpHarnessToggle>,
    /// Per-machine overrides.
    #[serde(default)]
    pub by_machine: Vec<McpMachineToggle>,
}

impl McpEnabledMatrix {
    /// Whether `harness` on `machine` may see the server.
    pub fn is_enabled(&self, harness: HarnessKind, machine: &HostId) -> bool {
        let harness_enabled = self
            .by_harness
            .iter()
            .find(|toggle| toggle.harness == harness)
            .map(|toggle| toggle.enabled)
            .unwrap_or(true);
        let machine_enabled = self
            .by_machine
            .iter()
            .find(|toggle| &toggle.machine == machine)
            .map(|toggle| toggle.enabled)
            .unwrap_or(true);
        harness_enabled && machine_enabled
    }

    /// Sets one harness switch, replacing an existing one.
    pub fn set_harness(&mut self, harness: HarnessKind, enabled: bool) {
        match self
            .by_harness
            .iter_mut()
            .find(|toggle| toggle.harness == harness)
        {
            Some(toggle) => toggle.enabled = enabled,
            None => self.by_harness.push(McpHarnessToggle { harness, enabled }),
        }
    }

    /// Sets one machine switch, replacing an existing one.
    pub fn set_machine(&mut self, machine: HostId, enabled: bool) {
        match self
            .by_machine
            .iter_mut()
            .find(|toggle| toggle.machine == machine)
        {
            Some(toggle) => toggle.enabled = enabled,
            None => self.by_machine.push(McpMachineToggle { machine, enabled }),
        }
    }
}

/// Runtime state of one upstream server, as far as the hub knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpServerStatusKind {
    /// Turned off by the enable matrix; never started.
    Disabled,
    /// Configured but not started yet (lazy start).
    Stopped,
    /// The handshake is in flight or a restart is in progress.
    Starting,
    /// The initialize handshake succeeded and tools are cached.
    Ready,
    /// The last start or health check failed; the hub will retry with
    /// exponential backoff.
    Error,
    /// The server runs on another machine and is reached through that
    /// machine's hub over the encrypted transport.
    Remote,
    /// Synced from another machine, but its secrets have not arrived from
    /// one yet (ADR-136): it does not run until they do.
    Waiting,
}

/// Why a tool call was made, for the audit trail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpCaller {
    /// A harness session.
    Harness {
        /// Harness adapter that owns the session.
        harness: HarnessKind,
        /// Thread the session belongs to, when known.
        thread_id: Option<ThreadId>,
    },
    /// The local UI or CLI testing a tool.
    Client,
    /// Another machine's hub.
    Remote {
        /// Verified device id of the remote daemon, when connect supplied one.
        device_id: Option<String>,
        /// Machine that asked.
        machine: Option<HostId>,
    },
}

/// Sharing policy attached to one `server -> machine` grant.
///
/// The policy is enforced by the machine that runs the server. The least
/// privilege default is: every tool visible, nothing pre-confirmed, and only
/// the target machine admitted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSharePolicy {
    /// Tool names (unqualified, on this server) the remote machine may call.
    /// `None` allows every tool.
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Tools that need an explicit approval on the owning machine before each
    /// call. `confirm_all` forces the same for every tool.
    #[serde(default)]
    pub confirm_tools: Vec<String>,
    /// Require an approval for every call, regardless of `confirm_tools`.
    #[serde(default)]
    pub confirm_all: bool,
    /// Device ids allowed to use the grant. These are **connect device ids of
    /// peer daemons** (the daemon device in Settings → Devices), not ids of
    /// phones or other user devices, and never a value claimed in a handshake
    /// frame. `None` admits the target machine's own daemon only.
    #[serde(default)]
    pub allowed_devices: Option<Vec<String>>,
}

impl McpSharePolicy {
    /// Whether `tool` may be called at all.
    pub fn permits(&self, tool: &str) -> bool {
        self.allowed_tools
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|candidate| candidate == tool))
    }

    /// Whether `tool` needs an approval on the owning machine.
    pub fn requires_confirmation(&self, tool: &str) -> bool {
        self.confirm_all || self.confirm_tools.iter().any(|candidate| candidate == tool)
    }
}

/// One remote tool call waiting for the owner's decision.
///
/// The owner's daemon raises it when a `confirm_tools` / `confirm_all` policy
/// matches. It fails closed: when it expires, is cancelled or the owner
/// disconnects, the call is denied. `arguments_preview` is a bounded,
/// human-readable rendering for the approval card, never a secret value the
/// policy did not already send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpShareApproval {
    /// Opaque daemon-assigned id echoed back with the decision.
    pub approval_id: String,
    /// Machine that asked.
    pub machine: HostId,
    /// Server name.
    pub server: String,
    /// Unqualified tool name.
    pub tool: String,
    /// Bounded JSON rendering of the arguments.
    pub arguments_preview: String,
    /// When the request was raised.
    pub requested_at: DateTime<Utc>,
    /// When it stops waiting and the call is denied.
    pub expires_at: DateTime<Utc>,
}

/// One active share grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpShareView {
    /// Machine allowed to proxy this server.
    pub machine: HostId,
    /// Policy enforced on the owning machine.
    pub policy: McpSharePolicy,
    /// When the grant was created.
    pub created_at: DateTime<Utc>,
}

/// One configured MCP server as the UI sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct McpServerView {
    /// Stable daemon-owned id (`srv_...`).
    pub id: String,
    /// Unique server name; it is the tool namespace.
    pub name: String,
    /// Transport description with secrets redacted.
    pub transport: McpTransportView,
    /// Free-form tags used for filtering.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Harness/machine enable matrix.
    pub enabled: McpEnabledMatrix,
    /// Current runtime status.
    pub status: McpServerStatusKind,
    /// Number of tools the last successful handshake reported.
    pub tool_count: u32,
    /// Last start, health or call failure, redacted.
    pub last_error: Option<String>,
    /// Machine that executes the server. `None` means this daemon's machine;
    /// `Some` means this is a proxy to another machine's hub.
    pub runs_on: Option<HostId>,
    /// Machines this server is shared with.
    #[serde(default)]
    pub shared_to: Vec<HostId>,
    /// Where the configuration came from (`claude`, `codex`, `opencode`,
    /// `antigravity`, `user`), useful after an import.
    pub imported_from: Option<String>,
    /// Last configuration change.
    pub updated_at: DateTime<Utc>,
    /// How the server relates to sync between the account's machines
    /// (ADR-136); `None` when it does not sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sync: Option<crate::mcp_sync::McpServerSync>,
    /// Whether this server's MCP Apps render in threads on this computer
    /// (ADR-149). Older daemons omit it (clients read a missing value as
    /// on); they have no apps.
    #[serde(default = "apps_enabled_default")]
    pub apps_enabled: bool,
    /// Which upstream this is: an opaque id that changes whenever the
    /// endpoint or one of its secret values changes, and is kept by a rename
    /// (ADR-149). An editor sends it back in [`McpServerExpected`] so a save
    /// is refused when the server changed elsewhere since the editor opened.
    /// Older daemons omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub revision: Option<String>,
    /// Where signing in to the server stands on the computer it runs on
    /// (ADR-265). Absent when it asked for no sign-in, and from an older
    /// daemon, which knows none of the sign-in requests: a client offers them
    /// only where this is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sign_in: Option<McpSignInState>,
}

/// Whether a computer is signed in to an MCP server that needs it (ADR-265).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpSignInState {
    /// The server refused what the computer has; only the person can help.
    Needed,
    /// The computer holds a sign-in and renews it by itself.
    SignedIn,
}

/// A sign-in waiting for the person ([`McpRequest::SignIn`], ADR-265). It
/// holds no token: those never leave the computer the server runs on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpSignIn {
    /// Server name.
    pub server: String,
    /// The page to open, in any browser on any device.
    pub authorization_url: String,
    /// Its host, to show before it is opened: the server chose it.
    pub host: String,
    /// Where the browser is sent after. It is on the daemon's own computer,
    /// so a browser there finishes the sign-in by itself; anywhere else the
    /// page does not load, and its address goes into
    /// [`McpRequest::FinishSignIn`].
    pub redirect_uri: String,
    /// When the sign-in stops waiting.
    pub expires_at: DateTime<Utc>,
}

fn apps_enabled_default() -> bool {
    true
}

/// Request body for adding or updating an MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpServerInput {
    /// Unique name; the tool namespace. Must not contain `__`.
    pub name: String,
    /// Transport configuration.
    pub transport: McpTransportInput,
    /// Free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Enable matrix; missing entries default to enabled.
    #[serde(default)]
    pub enabled: McpEnabledMatrix,
}

/// The fields an editor changed on one server ([`McpRequest::Update`]).
///
/// A field left out keeps what the server has now, so a save never puts back
/// a value the editor only showed: tags and enable switches are not part of
/// it at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpServerPatch {
    /// New name. The server keeps its id, secrets, share grants and switches,
    /// and sync carries the change as a rename. Refused when another server
    /// has the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
    /// New transport. A secret given no value keeps the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub transport: Option<McpTransportInput>,
}

/// What an editor showed when it opened ([`McpRequest::Update`]). The update
/// is refused when the server no longer matches it: it was renamed, given
/// another transport or another secret value elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpServerExpected {
    /// The server's name then.
    pub name: String,
    /// Its transport then.
    pub transport: McpTransportView,
    /// Its [`McpServerView::revision`] then, when the daemon gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub revision: Option<String>,
}

/// One server found in a harness's native configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpImportCandidate {
    /// Server name from the native config.
    pub name: String,
    /// Transport, with secrets already replaced by secret-store references.
    pub transport: McpTransportView,
    /// File the entry came from.
    pub origin: String,
    /// Whether the hub already has a server with this name.
    pub existing: bool,
    /// What else importing it means. Absent when there is nothing to say, and
    /// from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notes: Option<McpImportNotes>,
}

/// What importing an entry does that its transport does not show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpImportNotes {
    /// The harness has it switched off, so it is imported switched off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub off: bool,
    /// The environment variables of the daemon's computer whose values it
    /// takes. Codex's header settings are named instead of their variable
    /// (`bearer_token_env_var`), as a token is easily written there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub reads: Vec<String>,
    /// The ones of `reads` that are not set there. What uses them is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub missing: Vec<String>,
}

/// An entry that cannot be imported: it uses WebSocket, which rein has no
/// transport for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpImportSkipped {
    /// Server name from the native config.
    pub name: String,
    /// File the entry came from.
    pub origin: String,
}

/// A name that exists both locally and in a native config with a different
/// configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpImportConflict {
    /// Conflicting server name.
    pub name: String,
    /// The configuration the hub already has.
    pub existing: McpTransportView,
    /// The configuration the native file wants to import.
    pub incoming: McpTransportView,
    /// Resolutions this conflict admits.
    pub options: Vec<McpConflictResolution>,
    /// What else importing `incoming` means, as on a candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notes: Option<McpImportNotes>,
}

/// How the user resolves an import conflict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum McpConflictResolution {
    /// Keep the hub's existing server.
    KeepMine,
    /// Replace the hub's server with the imported one.
    UseTheirs,
    /// Import under a different name.
    Rename {
        /// New, unused name.
        name: String,
    },
    /// Do not import this entry.
    Skip,
}

/// Preview returned before anything is written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpImportPreview {
    /// Harness whose native config was read.
    pub harness: HarnessKind,
    /// Files that were read, even if they contained no servers.
    pub origins: Vec<String>,
    /// Entries that can be imported without a conflict.
    pub candidates: Vec<McpImportCandidate>,
    /// Entries that collide by name with a different configuration.
    pub conflicts: Vec<McpImportConflict>,
    /// Whether this daemon's [`McpRequest::ApplyImport`] honours `names`.
    /// Older daemons omit it (read as `false`) and import every candidate,
    /// so a client imports a subset from them one name at a time instead.
    #[serde(default)]
    pub selective: bool,
    /// Entries that cannot be imported. Older daemons omit them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<McpImportSkipped>>", optional)]
    pub skipped: Vec<McpImportSkipped>,
}

/// One tool exposed by the hub, with its namespace split out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct McpToolInfo {
    /// Fully qualified name the model sees (`server__tool`).
    pub name: String,
    /// Server namespace.
    pub server: String,
    /// Tool name inside the server.
    pub tool: String,
    /// Model-facing description.
    pub description: Option<String>,
    /// JSON Schema for the arguments.
    pub input_schema: Value,
    /// The server annotated the tool as read-only.
    pub read_only: bool,
}

/// The observable result of a test call, flattened to text for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpTestCallResult {
    /// Text content concatenated from the MCP result.
    pub content: String,
    /// The server reported a tool error.
    pub is_error: bool,
    /// Output was cut at the hub's size cap.
    pub truncated: bool,
    /// Round trip in milliseconds.
    pub duration_ms: u64,
}

/// What an outside agent (an MCP client rein did not start) may do.
///
/// The level is chosen on the approval page and enforced by the daemon for
/// every tool call, never trusted from the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OutsideAgentLevel {
    /// Read projects, threads, providers and models.
    ReadOnly,
    /// Read, and start or message threads, which run at approval-required.
    Supervised,
    /// Read, start and message threads at the mode the caller chooses.
    FullAccess,
}

impl OutsideAgentLevel {
    /// Stable scope string used in OAuth responses.
    pub fn scope(self) -> &'static str {
        match self {
            Self::ReadOnly => "read",
            Self::Supervised => "supervised",
            Self::FullAccess => "full",
        }
    }

    /// Parses the level the approval page submits.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "read_only" | "read" => Some(Self::ReadOnly),
            "supervised" => Some(Self::Supervised),
            "full_access" | "full" => Some(Self::FullAccess),
            _ => None,
        }
    }

    /// Whether this level may change anything.
    pub fn can_write(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }
}

/// One outside-agent sign-in waiting for the person in rein.
///
/// The browser that opened the client's authorize page cannot grant anything:
/// it has no rein session. It shows the client's name and callback and sends
/// the person to rein, where this record appears and the person picks a level.
/// `request_id` is the only thing the decision names, and it is unguessable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct OutsideAgentSignIn {
    /// Opaque approval id the page was opened with.
    pub request_id: String,
    /// Name the client registered with. The client chose it; nothing verifies it.
    pub client_name: String,
    /// Exact callback the browser will be sent to after approval.
    pub redirect_uri: String,
    /// Origin of that callback, shown prominently on both sides.
    pub redirect_origin: String,
    /// When the client asked.
    pub requested_at: DateTime<Utc>,
    /// When the request stops waiting.
    pub expires_at: DateTime<Utc>,
}

/// One outside agent with a live OAuth grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct OutsideAgentView {
    /// Public OAuth client id (never a token).
    pub client_id: String,
    /// Name the client registered with.
    pub name: String,
    /// Highest level any live token for this client carries.
    pub level: OutsideAgentLevel,
    /// When the client first connected.
    pub connected_at: DateTime<Utc>,
    /// When the client last used a token, when it has.
    #[serde(default)]
    pub last_used_at: Option<DateTime<Utc>>,
    /// When the longest-lived token for this client expires.
    pub expires_at: DateTime<Utc>,
}

/// The machine-wide outside-agent Labs setting.
///
/// Outside-agent access is off until the person turns it on in Settings →
/// Labs. While it is off the OAuth routes do not exist, no sign-in can be
/// created, and every outside-agent bearer token is refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct OutsideAgentSettings {
    /// Whether Settings → Labs → Outside agents (OAuth) is on for this machine.
    pub enabled: bool,
}

/// The rein tools every harness session sees, and their per-harness switches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AgentToolSettings {
    /// Per-harness overrides; a missing entry means enabled.
    pub enabled: McpEnabledMatrix,
    /// Allow full-access agents to review and merge PRs in their checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub forge_actions: Option<bool>,
    /// Allow local coordination and sharing thread lists with opted-in linked computers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thread_coordination: Option<bool>,
    /// Register, create and update projects and checkouts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_management: Option<bool>,
    /// Manage computer preferences, linked machines and MCP servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub environment_management: Option<bool>,
    /// Move conversations, transfer them between machines and import them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thread_moves: Option<bool>,
    /// Change the app theme and sidebar preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub app_appearance: Option<bool>,
    /// Publish content to home screen widgets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub home_widgets: Option<bool>,
    /// Read and change tracker issues for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub issue_actions: Option<bool>,
    /// Allow access to durable workflows while the Labs switch is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workflow_actions: Option<bool>,
    /// The council that reviews an agent's work; absent on a host without the feature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub council: Option<CouncilSettings>,
}

/// The score a council review must reach unless the person picks another.
pub const DEFAULT_COUNCIL_THRESHOLD: u8 = 9;

/// Most seats one council may have.
pub const MAX_COUNCIL_REVIEWERS: usize = 8;

/// Longest generator, agent or model id a council seat accepts.
pub const MAX_COUNCIL_FIELD_CHARS: usize = 200;

fn default_council_threshold() -> u8 {
    DEFAULT_COUNCIL_THRESHOLD
}

/// The opt-in council review: which models score an agent's work, and the
/// score it has to reach. Off until the person turns it on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CouncilSettings {
    /// Whether agents may ask the council for a review.
    #[serde(default)]
    pub enabled: bool,
    /// Lowest passing score, 1 to 10.
    #[serde(default = "default_council_threshold")]
    pub threshold: u8,
    /// The seats, 1 to 8 different ones while the council is on.
    #[serde(default)]
    pub reviewers: Vec<CouncilReviewer>,
}

impl Default for CouncilSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: DEFAULT_COUNCIL_THRESHOLD,
            reviewers: Vec::new(),
        }
    }
}

/// One seat on the council.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CouncilReviewer {
    /// A stored text generator, with the model it is set to.
    Generator {
        /// Which generator.
        generator_id: TextGeneratorId,
    },
    /// An installed coding agent.
    Harness {
        /// Which coding agent.
        harness: HarnessKind,
        /// Model id, as that agent names it.
        model: String,
        /// The configured agent; required for `acp` and absent for the others.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        agent_id: Option<String>,
    },
}

impl CouncilSettings {
    /// Whether the council can run as configured; the error says what to fix.
    ///
    /// A council that is off is always valid, so it can be turned off
    /// whatever its seats hold. This reads only the settings: whether a
    /// generator or agent still exists and is signed in is for the caller.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if !(1..=10).contains(&self.threshold) {
            return Err("Set the council's passing score between 1 and 10.".to_owned());
        }
        if self.reviewers.is_empty() {
            return Err("Add at least one reviewer before turning the council on.".to_owned());
        }
        if self.reviewers.len() > MAX_COUNCIL_REVIEWERS {
            return Err(format!(
                "The council has {} reviewers; remove some so at most {MAX_COUNCIL_REVIEWERS} are left.",
                self.reviewers.len()
            ));
        }
        for (index, reviewer) in self.reviewers.iter().enumerate() {
            let seat = index + 1;
            reviewer
                .validate()
                .map_err(|problem| format!("Reviewer {seat}: {problem}"))?;
            if let Some(first) = self.reviewers[..index]
                .iter()
                .position(|other| other == reviewer)
            {
                return Err(format!(
                    "Reviewer {seat} is the same as reviewer {}; remove it or pick another model.",
                    first + 1
                ));
            }
        }
        Ok(())
    }
}

impl CouncilReviewer {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Generator { generator_id } => {
                council_field("text generator", generator_id.as_str())
            }
            Self::Harness {
                harness,
                model,
                agent_id,
            } => {
                council_field("model", model)?;
                match (harness, agent_id) {
                    (HarnessKind::Acp, Some(agent_id)) => council_field("ACP agent", agent_id),
                    (HarnessKind::Acp, None) => Err("choose which ACP agent to use.".to_owned()),
                    (_, Some(_)) => Err(
                        "only an ACP reviewer names an agent; choose this one again.".to_owned(),
                    ),
                    (_, None) => Ok(()),
                }
            }
        }
    }
}

/// Checks one id of a council seat. The message never repeats the value.
fn council_field(name: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("choose the {name}."));
    }
    if value.chars().count() > MAX_COUNCIL_FIELD_CHARS {
        return Err(format!(
            "the {name} id is longer than {MAX_COUNCIL_FIELD_CHARS} characters; choose it again."
        ));
    }
    if value.trim() != value || value.chars().any(char::is_control) {
        return Err(format!(
            "the {name} id has spaces around it or control characters; choose it again."
        ));
    }
    Ok(())
}

/// Separate grants for tools that act beyond an individual conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentCapability {
    /// Repository actions, including review and merge.
    ForgeActions,
    /// Read and control independent conversations.
    ThreadCoordination,
    /// Register, create and update projects and checkouts.
    ProjectManagement,
    /// Manage computer preferences, linked machines and MCP servers.
    EnvironmentManagement,
    /// Move conversations, transfer them between machines and import them.
    ThreadMoves,
    /// Change the app theme and sidebar preferences.
    AppAppearance,
    /// Publish content to home screen widgets.
    HomeWidgets,
    /// Read and change tracker issues for this project.
    IssueActions,
    /// Manage durable workflow runs and state.
    WorkflowActions,
}

/// One MCP operation from the UI.
///
/// Every mutation is idempotent by name: adding an existing name with
/// [`McpRequest::Upsert`] updates it, removing a missing name is an error the
/// UI can show as "already gone". Editors use [`McpRequest::Create`] and
/// [`McpRequest::Update`] instead, which never overwrite or bring back a
/// server changed elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpRequest {
    /// List every server with status, machine and enable matrix.
    ListServers,
    /// Add or update one server.
    Upsert {
        /// Full configuration.
        input: McpServerInput,
    },
    /// Remove one server and its secrets.
    Remove {
        /// Server name.
        name: String,
    },
    /// Toggle one dimension of the enable matrix.
    SetEnabled {
        /// Server name.
        name: String,
        /// Harness dimension, when toggling a harness.
        harness: Option<HarnessKind>,
        /// Machine dimension, when toggling a machine.
        machine: Option<HostId>,
        /// New value.
        enabled: bool,
    },
    /// Preview servers found in a harness's native configuration.
    ///
    /// `workspace` is the project root whose `.mcp.json` (Claude) or
    /// `opencode.json` should also be read; `None` reads user-level files only.
    Import {
        /// Harness whose configuration format to read.
        harness: HarnessKind,
        /// Workspace to inspect for project-level configuration.
        workspace: Option<String>,
    },
    /// Apply the non-conflicting candidates from the last preview.
    ///
    /// Conflicts are never applied by this operation; they need an explicit
    /// [`McpRequest::ResolveConflict`]. Re-reading the same files makes this
    /// idempotent.
    ApplyImport {
        /// Harness whose configuration format to read.
        harness: HarnessKind,
        /// Workspace to inspect for project-level configuration.
        workspace: Option<String>,
        /// Candidates to apply, by the name the preview listed. Absent
        /// applies every candidate, as older clients expect; older daemons
        /// ignore it and apply every candidate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        names: Option<Vec<String>>,
    },
    /// Apply one resolution from an [`McpImportPreview`].
    ResolveConflict {
        /// Harness whose config produced the conflict.
        harness: HarnessKind,
        /// Conflicting name.
        name: String,
        /// Resolution chosen by the user.
        resolution: McpConflictResolution,
        /// Workspace used for the preview, so the same file is re-read.
        workspace: Option<String>,
    },
    /// Share a locally running server with another machine.
    Share {
        /// Server name.
        name: String,
        /// Machine that may proxy the server.
        to_machine: HostId,
        /// Policy enforced on this machine.
        policy: McpSharePolicy,
    },
    /// Revoke a share grant.
    Unshare {
        /// Server name.
        name: String,
        /// Machine to revoke.
        machine: HostId,
    },
    /// List remote tool calls waiting for the owner's decision.
    PendingApprovals,
    /// Approve or deny one pending remote tool call.
    RespondApproval {
        /// Id from [`McpShareApproval`].
        approval_id: String,
        /// `approve` runs the call; `deny` and `cancel` fail it closed.
        decision: crate::ApprovalDecision,
    },
    /// List the tools one server currently exposes, starting it if needed.
    ListTools {
        /// Server name.
        name: String,
    },
    /// Call one tool for diagnostics, using the local user's authority.
    TestCall {
        /// Server name.
        name: String,
        /// Unqualified tool name.
        tool: String,
        /// JSON arguments.
        #[ts(type = "unknown")]
        arguments: Value,
    },
    /// List outside agents connected through OAuth, and the URL they use.
    ListOutsideAgents,
    /// Read the machine-wide outside-agent Labs switch.
    OutsideAgentSettings,
    /// Turn outside-agent access on or off for this machine.
    ///
    /// Turning it off revokes every grant and drops waiting sign-ins in the
    /// same durable write.
    SetOutsideAgentSettingsEnabled {
        /// New value.
        enabled: bool,
    },
    /// Revoke every token issued to one outside agent.
    RevokeOutsideAgent {
        /// Client id from [`OutsideAgentView::client_id`].
        client_id: String,
    },
    /// Read rein's own tool switches.
    AgentTools,
    /// Where MCP sync between the account's machines stands, with its
    /// conflicts (ADR-136).
    SyncStatus,
    /// Settle one sync conflict.
    ResolveSync {
        /// Id from [`crate::mcp_sync::McpSyncConflict::id`].
        conflict_id: String,
        /// What to keep.
        resolution: crate::mcp_sync::McpSyncResolution,
    },
    /// Answer "Send MCP secrets to …?" (ADR-136): the person
    /// compared the machine's key fingerprint on both screens. Sending
    /// trusts that machine's key on this computer; declining keeps it from
    /// being asked again until its key changes.
    ConfirmSyncMachine {
        /// The other machine's connect device id.
        device_id: String,
        /// The fingerprint the person saw. Refused when the machine's key no
        /// longer has it.
        fingerprint: String,
        /// Send (`true`) or decline (`false`).
        send: bool,
    },
    /// Turn rein's own tools on or off for one harness.
    SetAgentToolsEnabled {
        /// Harness whose sessions get the tools.
        harness: HarnessKind,
        /// New value.
        enabled: bool,
    },
    /// Change one optional grant on this machine without changing the harness switches.
    SetAgentCapability {
        /// Which group of tools to change.
        capability: AgentCapability,
        /// Both groups are off by default.
        enabled: bool,
    },
    /// Replace the council review settings, answered like [`Self::AgentTools`].
    SetCouncilSettings {
        /// True only when the person explicitly turns the council on.
        opt_in: bool,
        /// The whole new value; refused when the council is on but cannot run.
        settings: CouncilSettings,
    },
    /// List outside-agent sign-ins waiting for the person's decision.
    ///
    /// This is the only way a client's authorization request can become a
    /// grant: the answer runs over the authenticated rein session, never over
    /// the public page the client opened.
    ListOutsideAgentSignIns,
    /// Approve or deny one waiting outside-agent sign-in.
    ///
    /// `level` is required to approve and ignored to deny. The level is the
    /// person's explicit choice; nothing the client sent preselects it.
    RespondOutsideAgentSignIn {
        /// `request_id` from [`OutsideAgentSignIn`].
        request_id: String,
        /// Approve or deny.
        decision: crate::ApprovalDecision,
        /// Level to grant, when approving.
        level: Option<OutsideAgentLevel>,
    },
    /// Turn MCP Apps on or off for one server on this computer (ADR-149).
    /// With apps off its tools still run; their `ui://` views are not shown.
    SetAppsEnabled {
        /// Server name.
        name: String,
        /// New value.
        enabled: bool,
    },
    /// Read one MCP App's document (ADR-149), a part at a time.
    ///
    /// The app is the one the journaled tool call `tool_call_id` of
    /// `thread_id` rendered: the daemon takes its server and `ui://` resource
    /// from that record, never from the client. The daemon fetches the
    /// document, so an app renders the same through the relay. A document
    /// larger than one transport frame comes in parts: ask again from
    /// `next_offset` with the `digest` the first part gave until
    /// `next_offset` is `None`.
    ReadAppDocument {
        /// Thread whose tool call rendered the app; its MCP scope applies.
        thread_id: ThreadId,
        /// The journaled tool call that carries the app.
        tool_call_id: String,
        /// Byte offset of the part to read; `0` fetches the document.
        #[serde(default)]
        #[ts(type = "number")]
        offset: u64,
        /// The first part's digest; a later part is refused if the document
        /// changed in between.
        #[serde(default)]
        #[ts(optional)]
        digest: Option<String>,
    },
    /// What an app may do with one of its server's tools (ADR-149).
    GetAppTool {
        /// Thread whose tool call rendered the app.
        thread_id: ThreadId,
        /// The journaled tool call that carries the app.
        tool_call_id: String,
        /// Unqualified tool name on the app's own server.
        tool: String,
    },
    /// An app calls one of its own server's tools (ADR-149).
    ///
    /// Only tools of the app's server (taken from the journal) that the
    /// thread may use, and whose visibility lets apps call them, run. The
    /// client asks the person before a tool that is not read-only.
    CallAppTool {
        /// Thread whose tool call rendered the app.
        thread_id: ThreadId,
        /// The journaled tool call that carries the app.
        tool_call_id: String,
        /// Unqualified tool name on the app's own server.
        tool: String,
        /// JSON arguments.
        #[ts(type = "unknown")]
        arguments: Value,
    },
    /// An app reads one of its own server's `ui://` resources (ADR-149).
    ReadAppResource {
        /// Thread whose tool call rendered the app.
        thread_id: ThreadId,
        /// The journaled tool call that carries the app.
        tool_call_id: String,
        /// A `ui://` resource URI on the app's own server.
        uri: String,
    },
    /// Add one server only when its name is free. A taken name is
    /// refused with `conflict` and nothing is written. Send only with
    /// `hello.mcp_edits`; older daemons know only [`Self::Upsert`].
    Create {
        /// Full configuration.
        input: McpServerInput,
    },
    /// Change one server an editor opened, named by its id. Refused
    /// with `not_found` when the server is gone (it is never brought back)
    /// and with `conflict` when it no longer matches `expected` or a rename's
    /// name is taken; nothing is written then. Send only with
    /// `hello.mcp_edits`.
    Update {
        /// [`McpServerView::id`] of the server the editor opened.
        id: String,
        /// What the editor showed when it opened.
        expected: McpServerExpected,
        /// The fields it changed.
        patch: McpServerPatch,
    },
    /// Start signing in to a server whose view has a `sign_in` (ADR-265).
    /// Answered with [`McpSignIn`]; one started before for it is over.
    SignIn {
        /// Server name.
        name: String,
    },
    /// Finish a sign-in from a browser on another device (ADR-265).
    FinishSignIn {
        /// Server name.
        name: String,
        /// The whole address of the page the browser ended on.
        address: String,
    },
    /// Forget this computer's sign-in to a server (ADR-265).
    SignOut {
        /// Server name.
        name: String,
    },
}

/// An MCP App a tool call rendered (ADR-149).
///
/// The hub sees every call a harness makes through it; when the tool
/// declares a `ui://` view (`_meta.ui.resourceUri`) the daemon attaches this
/// to the call, so the thread can show the app under it. The document is
/// read on demand with [`McpRequest::ReadAppDocument`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpAppRef {
    /// Server namespace.
    pub server: String,
    /// The server's identity when the call ran: its registry id, or the
    /// sharing computer and name for a shared server. App requests are refused
    /// once a server of that name is a different one (removed and re-added,
    /// or replaced by another computer's share).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub server_id: Option<String>,
    /// Tool name inside the server.
    pub tool: String,
    /// The `ui://` resource the tool declares.
    pub resource_uri: String,
    /// The arguments the agent called the tool with.
    #[ts(type = "unknown")]
    pub arguments: Value,
    /// The tool's result (`CallToolResult` JSON), bounded in size; the app
    /// gets it as `ui/notifications/tool-result`.
    #[ts(type = "unknown")]
    pub result: Value,
}

/// The origins an app's document declares it needs (MCP Apps `_meta.ui.csp`).
///
/// Every entry is a scheme-qualified origin (`https://api.example.com`,
/// optionally `https://*.example.com`); anything else was dropped by the
/// daemon. Empty lists mean "none": the app gets no network.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpAppCsp {
    /// Origins the app may `fetch`/`XMLHttpRequest`/WebSocket.
    #[serde(default)]
    pub connect_domains: Vec<String>,
    /// Origins the app may load scripts, styles, images, fonts and media from.
    #[serde(default)]
    pub resource_domains: Vec<String>,
    /// Origins the app may embed in its own frames.
    #[serde(default)]
    pub frame_domains: Vec<String>,
    /// Origins the app may use as its document base.
    #[serde(default)]
    pub base_uri_domains: Vec<String>,
}

/// Device features an app asks for (MCP Apps `_meta.ui.permissions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpAppPermissions {
    /// Camera.
    #[serde(default)]
    pub camera: bool,
    /// Microphone.
    #[serde(default)]
    pub microphone: bool,
    /// Location.
    #[serde(default)]
    pub geolocation: bool,
    /// Writing to the clipboard.
    #[serde(default)]
    pub clipboard_write: bool,
}

/// One part of an app's document (ADR-149).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpAppDocument {
    /// The `ui://` resource.
    pub resource_uri: String,
    /// This part of the HTML, cut on a character boundary.
    pub html: String,
    /// Byte offset of this part in the document.
    #[ts(type = "number")]
    pub offset: u64,
    /// Where the next part starts; `None` on the last part.
    #[ts(type = "number | null")]
    pub next_offset: Option<u64>,
    /// The whole document's size in bytes.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Names this version of the document; send it back for later parts.
    pub digest: String,
    /// The origins the document declares.
    pub csp: McpAppCsp,
    /// The device features it asks for.
    pub permissions: McpAppPermissions,
    /// Whether the app asked to be drawn with a border.
    #[serde(default)]
    #[ts(optional)]
    pub prefers_border: Option<bool>,
    /// The full MCP `Tool` definition (name, `inputSchema`, ...) of the call
    /// that rendered the app, on the first part only, for the app's
    /// `hostContext.toolInfo`. `None` when the server no longer lists it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "unknown")]
    pub tool: Option<Value>,
}

/// What an app may do with one of its server's tools (ADR-149).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpAppToolInfo {
    /// The thread may use the tool and the server lets apps call it.
    pub callable: bool,
    /// The server annotated the tool read-only; anything else needs the
    /// person's yes in the client first.
    pub read_only: bool,
    /// The tool's title, for the question.
    pub title: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_matrix_defaults_to_enabled() {
        let matrix = McpEnabledMatrix::default();
        assert!(matrix.is_enabled(HarnessKind::ClaudeCode, &HostId::new("host_1")));
    }

    #[test]
    fn enabled_matrix_combines_both_dimensions() {
        let mut matrix = McpEnabledMatrix::default();
        matrix.set_harness(HarnessKind::Codex, false);
        matrix.set_machine(HostId::new("host_2"), false);
        let host1 = HostId::new("host_1");
        assert!(!matrix.is_enabled(HarnessKind::Codex, &host1));
        assert!(matrix.is_enabled(HarnessKind::ClaudeCode, &host1));
        assert!(!matrix.is_enabled(HarnessKind::ClaudeCode, &HostId::new("host_2")));
    }

    #[test]
    fn share_policy_checks_tools_and_confirmation() {
        let policy = McpSharePolicy {
            allowed_tools: Some(vec!["read".into()]),
            confirm_tools: vec!["write".into()],
            confirm_all: false,
            allowed_devices: None,
        };
        assert!(policy.permits("read"));
        assert!(!policy.permits("write"));
        assert!(!policy.requires_confirmation("read"));
        let all = McpSharePolicy {
            confirm_all: true,
            ..McpSharePolicy::default()
        };
        assert!(all.requires_confirmation("anything"));
    }

    #[test]
    fn requests_use_snake_case_discriminants() {
        let value = serde_json::to_value(McpRequest::ListServers).unwrap();
        assert_eq!(value["type"], "list_servers");
        let value = serde_json::to_value(McpRequest::SetEnabled {
            name: "github".into(),
            harness: Some(HarnessKind::Codex),
            machine: None,
            enabled: false,
        })
        .unwrap();
        assert_eq!(value["type"], "set_enabled");
        assert_eq!(value["harness"], "codex");
    }

    #[test]
    fn transport_views_never_carry_values() {
        let input = McpTransportInput::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "server".into()],
            cwd: None,
            env: vec![McpSecretInput {
                name: "GITHUB_TOKEN".into(),
                value: Some("ghp_secret".into()),
            }],
        };
        let json = serde_json::to_value(&input).unwrap();
        assert_eq!(json["env"][0]["name"], "GITHUB_TOKEN");
        // The input type has a value field; the *view* type is what is ever
        // returned, and it has no value field at all.
        let view = McpTransportView::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "server".into()],
            cwd: None,
            env_keys: vec!["GITHUB_TOKEN".into()],
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["env_keys"][0], "GITHUB_TOKEN");
        assert!(!json.to_string().contains("ghp_secret"));
    }

    fn harness_seat(harness: HarnessKind, model: &str, agent_id: Option<&str>) -> CouncilReviewer {
        CouncilReviewer::Harness {
            harness,
            model: model.into(),
            agent_id: agent_id.map(Into::into),
        }
    }

    fn generator_seat(id: &str) -> CouncilReviewer {
        CouncilReviewer::Generator {
            generator_id: id.into(),
        }
    }

    fn council(reviewers: Vec<CouncilReviewer>) -> CouncilSettings {
        CouncilSettings {
            enabled: true,
            reviewers,
            ..CouncilSettings::default()
        }
    }

    #[test]
    fn council_settings_default_to_off_and_keep_their_wire_shape() {
        let empty: CouncilSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(empty, CouncilSettings::default());
        assert!(!empty.enabled);
        assert_eq!(empty.threshold, 9);
        // An older host sends no council at all.
        let old: AgentToolSettings =
            serde_json::from_value(serde_json::json!({"enabled": McpEnabledMatrix::default()}))
                .unwrap();
        assert_eq!(old.council, None);
        assert!(serde_json::to_value(&old).unwrap().get("council").is_none());

        let request = McpRequest::SetCouncilSettings {
            opt_in: true,
            settings: council(vec![
                generator_seat("tg_1"),
                harness_seat(HarnessKind::Codex, "gpt", None),
                harness_seat(HarnessKind::Acp, "m", Some("agent")),
            ]),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "set_council_settings",
                "opt_in": true,
                "settings": {
                    "enabled": true,
                    "threshold": 9,
                    "reviewers": [
                        {"kind": "generator", "generator_id": "tg_1"},
                        {"kind": "harness", "harness": "codex", "model": "gpt"},
                        {"kind": "harness", "harness": "acp", "model": "m", "agent_id": "agent"},
                    ],
                },
            })
        );
        assert_eq!(serde_json::from_value::<McpRequest>(json).unwrap(), request);
    }

    #[test]
    fn a_council_that_is_on_needs_distinct_complete_seats() {
        let codex = |model: &str| harness_seat(HarnessKind::Codex, model, None);
        let seats = |count: usize| -> Vec<CouncilReviewer> {
            (0..count).map(|n| codex(&format!("m{n}"))).collect()
        };
        for reviewers in [
            seats(1),
            seats(MAX_COUNCIL_REVIEWERS),
            vec![
                harness_seat(HarnessKind::Acp, "m", Some("one")),
                harness_seat(HarnessKind::Acp, "m", Some("two")),
                harness_seat(HarnessKind::Codex, "m", None),
                generator_seat("m"),
            ],
            vec![codex(&"é".repeat(MAX_COUNCIL_FIELD_CHARS))],
        ] {
            assert_eq!(council(reviewers).validate(), Ok(()));
        }
        for (reviewers, problem) in [
            (vec![], "at least one"),
            (seats(MAX_COUNCIL_REVIEWERS + 1), "at most 8"),
            (
                vec![codex("m"), codex("n"), codex("m")],
                "same as reviewer 1",
            ),
            (
                vec![generator_seat("a"), generator_seat("a")],
                "same as reviewer 1",
            ),
            (vec![generator_seat(" ")], "choose the text generator"),
            (vec![codex("m"), codex("")], "Reviewer 2: choose the model"),
            (vec![codex(" m")], "spaces around it"),
            (vec![codex("a\nb")], "control characters"),
            (
                vec![codex(&"m".repeat(MAX_COUNCIL_FIELD_CHARS + 1))],
                "longer than 200",
            ),
            (
                vec![harness_seat(HarnessKind::Acp, "m", None)],
                "which ACP agent",
            ),
            (
                vec![harness_seat(HarnessKind::Acp, "m", Some(""))],
                "choose the ACP agent",
            ),
            (
                vec![harness_seat(HarnessKind::Codex, "m", Some("x"))],
                "only an ACP",
            ),
        ] {
            let error = council(reviewers).validate().unwrap_err();
            assert!(error.contains(problem), "{problem}: {error}");
        }
    }

    #[test]
    fn a_council_checks_its_score_and_can_always_be_turned_off() {
        for (threshold, valid) in [(0, false), (1, true), (10, true), (11, false)] {
            let mut settings = council(vec![generator_seat("tg_1")]);
            settings.threshold = threshold;
            assert_eq!(settings.validate().is_ok(), valid, "{threshold}");
        }
        let stale = CouncilSettings {
            enabled: false,
            threshold: 0,
            reviewers: vec![generator_seat(""), generator_seat("")],
        };
        assert_eq!(stale.validate(), Ok(()));
    }
}
