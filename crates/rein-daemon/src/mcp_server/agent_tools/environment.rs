//! Tools over this computer and the ones linked to it: which computers the
//! account has, what this one is and how loaded it is, a few of its
//! preferences, and the MCP servers its agents use. Another computer's load
//! comes from that computer over the peer link, and only while the person has
//! turned these tools on there too.
//!
//! Reading needs only the provider's own check of the session. Pairing or
//! unlinking a computer and every change to an MCP server also need the
//! person: [`approval`] raises the approval card the MCP hub already has, and
//! no answer, a "Deny" or a turn that ends all leave everything as it was.
//!
//! No tool here takes or returns a credential. A pairing code never reaches
//! the agent, an MCP server's stored values are named but not shown, and the
//! parts of its command line or URL that may hold one are left out.

mod approval;
mod host;
mod machines;
mod servers;

#[cfg(test)]
pub(super) mod tests;

pub(super) use approval::check_visible;

use std::path::PathBuf;
use std::sync::{Arc, Weak};

use rein_mcp::hub::McpHub;
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::sharing::ConfirmationGate;
use rein_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDefinition};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{AgentToolsProvider, Redactor, read_tool, write_tool};
use crate::hosts::HostInventory;
use crate::machine_appearance::MachineAppearanceStore;
use crate::mcp_peers::PeerDirectory;
use crate::remote::ConnectClient;
use crate::worktrees::settings::WorktreeSettingsStore;

/// The tools this module answers.
pub(super) const NAMES: &[&str] = &[
    "machines_list",
    "machine_pair_request",
    "machine_unlink",
    "environment_read",
    "environment_update",
    "mcp_servers_list",
    "mcp_server_update",
];

/// The daemon services behind these tools.
pub(crate) struct EnvironmentServices {
    pub(super) data_dir: PathBuf,
    hosts: Arc<HostInventory>,
    appearance: Arc<MachineAppearanceStore>,
    worktree_settings: Arc<WorktreeSettingsStore>,
    connect: Arc<ConnectClient>,
    peers: Arc<PeerDirectory>,
    /// Weak: the hub owns the provider that holds this.
    hub: Weak<McpHub>,
    /// Where approval cards are raised and answered.
    gate: Arc<dyn ConfirmationGate>,
    /// Held while a card waits, so an agent can show the person one at a time.
    asking: tokio::sync::Mutex<()>,
}

impl EnvironmentServices {
    /// `gate` must be the one that answers `McpRequest::RespondApproval`, or
    /// no card can be approved.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        data_dir: PathBuf,
        hosts: Arc<HostInventory>,
        appearance: Arc<MachineAppearanceStore>,
        worktree_settings: Arc<WorktreeSettingsStore>,
        connect: Arc<ConnectClient>,
        peers: Arc<PeerDirectory>,
        hub: &Arc<McpHub>,
        gate: Arc<dyn ConfirmationGate>,
    ) -> Self {
        Self {
            data_dir,
            hosts,
            appearance,
            worktree_settings,
            connect,
            peers,
            hub: Arc::downgrade(hub),
            gate,
            asking: tokio::sync::Mutex::new(()),
        }
    }

    fn hub(&self) -> Result<Arc<McpHub>, ToolError> {
        self.hub
            .upgrade()
            .ok_or_else(|| ToolError::tool("rein is shutting down"))
    }
}

/// The tools' schemas.
pub(super) fn definitions() -> Vec<ToolDefinition> {
    let none = json!({"type": "object", "properties": {}, "additionalProperties": false});
    let mut unlink = write_tool(
        "machine_unlink",
        "Ask the person to remove another computer from their account. Only when they asked for it. An approval card names the computer; nothing happens without their approval. `status` is `unlinked`, `already_unlinked`, or `needs_person` when rein-connect lets only one of their own apps remove it: then tell them to do it in Settings → Hosts.",
        json!({
            "type": "object",
            "properties": {
                "machine": {"type": "string", "minLength": 1, "description": "From machines_list: its machine id or name."}
            },
            "required": ["machine"],
            "additionalProperties": false
        }),
    );
    let mut server = write_tool(
        "mcp_server_update",
        "Change one MCP server the person's agents use. Every change waits for the person's approval on a card that shows it. `add` needs `transport`; `edit` replaces the transport; `rename` needs `new_name`; `enable` and `disable` apply to this computer, or to one `harness`; `remove` also deletes the server's stored credentials. MCP sync copies changes to the person's other computers. Never put a credential in any argument: name the variables or headers in `credentials`, and the person fills them in under Settings → Tools → MCP servers. The transport of a server that has stored credentials can only be changed there.",
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["add", "edit", "rename", "enable", "disable", "remove"]},
                "name": {"type": "string", "minLength": 1, "description": "The server's name."},
                "new_name": {"type": "string", "minLength": 1, "description": "For rename."},
                "transport": {
                    "type": "object",
                    "description": "For add and edit. stdio {command, args?, cwd?} starts a program on this computer; http and sse take {url}.",
                    "properties": {
                        "type": {"type": "string", "enum": ["stdio", "http", "sse"]},
                        "command": {"type": "string", "minLength": 1},
                        "args": {"type": "array", "items": {"type": "string"}, "maxItems": servers::MAX_ARGS},
                        "cwd": {"type": "string", "description": "Absolute folder."},
                        "url": {"type": "string", "minLength": 1}
                    },
                    "required": ["type"],
                    "additionalProperties": false
                },
                "credentials": {
                    "type": "array",
                    "items": {"type": "string", "minLength": 1},
                    "maxItems": servers::MAX_CREDENTIALS,
                    "description": "For add and edit: names of the environment variables or headers the person must fill in. Names only."
                },
                "harness": {"type": "string", "enum": ["claude_code", "codex", "opencode", "antigravity", "acp"], "description": "For enable and disable: only this harness."}
            },
            "required": ["action", "name"],
            "additionalProperties": false
        }),
    );
    for tool in [&mut unlink, &mut server] {
        tool.annotations = Some(ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(true),
            ..ToolAnnotations::default()
        });
    }
    vec![
        read_tool(
            "machines_list",
            "List this computer and the others on the person's account: name, whether each is online or switched off, and when it was last seen. Pass `include_load` to choose where to run work: each online computer that allows it then says how much memory and CPU it has free.",
            json!({
                "type": "object",
                "properties": {
                    "include_load": {"type": "boolean", "description": "Also read each computer's free memory, CPU and running threads. A computer that cannot be read says why in `load_unavailable`; do not treat it as free."}
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "machine_pair_request",
            "Ask the person to link another computer. Only when they asked for it. An approval card shows `reason`; after they approve, they finish in Settings → Hosts → Add host, and the computer then appears in machines_list. Never ask for or pass a pairing code, password or key.",
            json!({
                "type": "object",
                "properties": {
                    "reason": {"type": "string", "minLength": 1, "maxLength": machines::MAX_REASON_CHARS, "description": "Which computer, and what for."}
                },
                "required": ["reason"],
                "additionalProperties": false
            }),
        ),
        unlink,
        read_tool(
            "environment_read",
            "Read what this computer is (name, system, processors, installed harnesses), how short it is of memory, disk and CPU, how many threads run on it, and the preferences environment_update can change. Use it before starting heavy work. With `machine`, read another computer's system, load and running threads instead; the person must allow these tools on that computer too.",
            json!({
                "type": "object",
                "properties": {
                    "machine": {"type": "string", "minLength": 1, "description": "From machines_list: another computer's id or name. Omit it for this computer."}
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "environment_update",
            "Change this computer's preferences, only as the person asked. Pass just the ones to change. Permissions, folders and accounts cannot be changed here.",
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "maxLength": rein_protocol::COMPUTER_NAME_MAX_CHARS, "description": "What every device calls this computer. Empty names it after its host."},
                    "color": {"type": "string", "enum": ["none", "graphite", "teal", "moss", "violet", "rose", "copper"]},
                    "branch_prefix": {"type": "string", "maxLength": host::MAX_PREFIX_CHARS, "description": "Starts the names of branches rein generates. Empty adds none."},
                    "auto_settle_after_days": {"type": "integer", "minimum": 0, "maximum": host::MAX_SETTLE_DAYS, "description": "Settle a thread after this many quiet days; 0 is never."},
                    "settle_on_merge": {"type": "boolean", "description": "Settle a thread when its pull request merges."},
                    "keep_pull_requests": {"type": "boolean", "description": "Never settle a thread with a linked pull request for being quiet."}
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
        ),
        read_tool(
            "mcp_servers_list",
            "List the MCP servers set up on this computer: transport, status, tool count, where each runs and whether this session's harness may use it. Credentials are named, never shown, and arguments and URL paths are left out because they can hold one.",
            none,
        ),
        server,
    ]
}

impl AgentToolsProvider {
    /// Adds the tools of this module, over the daemon's live services.
    pub(crate) fn with_environment(mut self, services: EnvironmentServices) -> Self {
        self.environment = Some(services);
        self
    }

    /// Answers one tool of [`NAMES`]. The provider has already decided that
    /// this session may use them; the caller is checked again here.
    pub(super) async fn call_environment(
        &self,
        scope: &McpScope,
        name: &str,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let Some(services) = &self.environment else {
            return Err(ToolError::tool("These tools are not available here"));
        };
        if !self.authorized_caller(scope, None).await {
            return Err(ToolError::tool(
                "Only a full-access thread the person started on this computer can use these tools",
            ));
        }
        let result = match name {
            "machines_list" => Ok(self.environment_machines(services, parse(args)?).await),
            "machine_pair_request" => self.environment_pair(services, scope, parse(args)?).await,
            "machine_unlink" => self.environment_unlink(services, scope, parse(args)?).await,
            "environment_read" => self.environment_read(services, parse(args)?).await,
            "environment_update" => self.environment_change(services, parse(args)?).await,
            "mcp_servers_list" => {
                parse::<NoArgs>(args)?;
                self.environment_servers(services, scope).await
            }
            "mcp_server_update" => {
                self.environment_server_change(services, scope, parse(args)?)
                    .await
            }
            other => Err(ToolError::invalid(format!("unknown tool `{other}`"))),
        };
        // One pass over everything that leaves here, whichever field it is in.
        match result {
            Ok(mut result) => {
                for content in &mut result.content {
                    if let Content::Text { text } = content {
                        *text = self.redactor.redact(text);
                    }
                }
                if let Some(value) = result.structured_content.as_mut() {
                    scrub(value, &self.redactor);
                }
                Ok(result)
            }
            Err(mut error) => {
                error.message = self.redactor.redact(&error.message);
                Err(error)
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn parse<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    let args = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(args).map_err(|error| ToolError::invalid(error.to_string()))
}

fn scrub(value: &mut Value, redactor: &Redactor) {
    match value {
        Value::String(text) => *text = redactor.redact(text),
        Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, redactor)),
        Value::Object(map) => map.values_mut().for_each(|item| scrub(item, redactor)),
        _ => {}
    }
}
