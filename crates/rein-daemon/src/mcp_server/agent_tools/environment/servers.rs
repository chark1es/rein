//! The MCP servers this computer's agents use.
//!
//! Adding or editing one decides which program runs here, or where the
//! person's tool calls go, so every change waits for the person. Two more
//! rules keep credentials where they are:
//!
//! - a credential is never an argument here, only its name; the person fills
//!   in the value.
//! - the transport of a server that has stored credentials cannot be edited
//!   here. An edit keeps those values, so it could hand them to a program or
//!   an address the agent chose.

use rein_mcp::hub::{HubError, McpHub};
use rein_mcp::names;
use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{
    HarnessKind, McpEnabledMatrix, McpServerExpected, McpServerInput, McpServerPatch,
    McpServerView, McpTransportInput, McpTransportView,
};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::super::{AgentToolsProvider, Redactor, structured};
use super::EnvironmentServices;

/// The most arguments a stdio server may be given.
pub(super) const MAX_ARGS: usize = 32;
/// The most credential names one call may give.
pub(super) const MAX_CREDENTIALS: usize = 16;

const FILL_IN: &str = "Settings → Tools → MCP servers";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Add,
    Edit,
    Rename,
    Enable,
    Disable,
    Remove,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum TransportArgs {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        cwd: Option<String>,
    },
    Http {
        url: String,
    },
    Sse {
        url: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ServerArgs {
    action: Action,
    name: String,
    new_name: Option<String>,
    transport: Option<TransportArgs>,
    #[serde(default)]
    credentials: Vec<String>,
    harness: Option<HarnessKind>,
}

/// A checked change.
#[derive(Debug, PartialEq)]
enum Change {
    Add(McpTransportInput),
    Edit(McpTransportInput),
    Rename(String),
    Switch {
        on: bool,
        harness: Option<HarnessKind>,
    },
    Remove,
}

impl ServerArgs {
    fn check(self, redactor: &Redactor) -> Result<(String, Vec<String>, Change), ToolError> {
        let name = names::normalise_server_name(&self.name);
        if name.is_empty() {
            return Err(ToolError::invalid("`name` is required"));
        }
        let wrong = |needs: &str| ToolError::invalid(format!("this action takes only {needs}"));
        let credentials = credential_names(self.credentials)?;
        let plain = credentials.is_empty();
        let change = match (self.action, self.transport, self.new_name, self.harness) {
            (Action::Add, Some(transport), None, None) => {
                valid_name(&name)?;
                Change::Add(transport.check(redactor)?)
            }
            (Action::Edit, Some(transport), None, None) => Change::Edit(transport.check(redactor)?),
            (Action::Add | Action::Edit, ..) => {
                return Err(wrong("`name`, `transport` and `credentials`"));
            }
            (Action::Rename, None, Some(new_name), None) if plain => {
                let new_name = names::normalise_server_name(&new_name);
                valid_name(&new_name)?;
                if new_name == name {
                    return Err(ToolError::invalid("the server already has that name"));
                }
                Change::Rename(new_name)
            }
            (Action::Rename, ..) => return Err(wrong("`name` and `new_name`")),
            (Action::Enable | Action::Disable, None, None, harness) if plain => Change::Switch {
                on: self.action == Action::Enable,
                harness,
            },
            (Action::Enable | Action::Disable, ..) => return Err(wrong("`name` and `harness`")),
            (Action::Remove, None, None, None) if plain => Change::Remove,
            (Action::Remove, ..) => return Err(wrong("`name`")),
        };
        Ok((name, credentials, change))
    }
}

impl TransportArgs {
    fn check(self, redactor: &Redactor) -> Result<McpTransportInput, ToolError> {
        let clean = |text: &str| {
            if redactor.redact(text) == text {
                Ok(())
            } else {
                Err(credential_refused())
            }
        };
        match self {
            Self::Stdio { command, args, cwd } => {
                let command = command.trim().to_owned();
                if command.is_empty() {
                    return Err(ToolError::invalid("`command` must not be empty"));
                }
                if args.len() > MAX_ARGS {
                    return Err(ToolError::invalid(format!(
                        "at most {MAX_ARGS} arguments are allowed"
                    )));
                }
                if cwd
                    .as_ref()
                    .is_some_and(|cwd| !std::path::Path::new(cwd).is_absolute())
                {
                    return Err(ToolError::invalid("`cwd` must be an absolute folder"));
                }
                clean(&command)?;
                args.iter().try_for_each(|arg| clean(arg))?;
                if carries_secret(&args) {
                    return Err(credential_refused());
                }
                Ok(McpTransportInput::Stdio {
                    command,
                    args,
                    cwd,
                    env: Vec::new(),
                })
            }
            Self::Http { url } => {
                clean(&url)?;
                Ok(McpTransportInput::Http {
                    url: checked_url(&url)?,
                    headers: Vec::new(),
                })
            }
            Self::Sse { url } => {
                clean(&url)?;
                Ok(McpTransportInput::Sse {
                    url: checked_url(&url)?,
                    headers: Vec::new(),
                })
            }
        }
    }
}

fn valid_name(name: &str) -> Result<(), ToolError> {
    names::validate_server_name(name).map_err(|error| ToolError::invalid(error.to_string()))
}

fn credential_refused() -> ToolError {
    ToolError::invalid(format!(
        "the transport holds something that looks like a credential; leave it out, name it in `credentials`, and the person fills it in under {FILL_IN}"
    ))
}

/// Whether an option or a query parameter of this name takes a credential.
fn names_secret(name: &str) -> bool {
    let name = name
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .replace(['-', '_'], "");
    ["token", "secret", "password", "passwd", "apikey"]
        .iter()
        .any(|word| name.ends_with(word))
}

/// Whether a program's arguments give such an option a value, as
/// `--api-key=value` or `--api-key value`.
fn carries_secret(args: &[String]) -> bool {
    args.iter()
        .enumerate()
        .any(|(index, arg)| match arg.split_once('=') {
            Some((name, value)) => !value.is_empty() && names_secret(name),
            None => {
                arg.starts_with('-')
                    && names_secret(arg)
                    && args
                        .get(index + 1)
                        .is_some_and(|next| !next.starts_with('-'))
            }
        })
}

/// The URL in its parsed form, so the card shows the address that is used.
fn checked_url(raw: &str) -> Result<String, ToolError> {
    let url = Url::parse(raw.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .ok_or_else(|| ToolError::invalid("`url` must be an http or https address"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ToolError::invalid(
            "`url` must not carry a user name or password",
        ));
    }
    if url.query_pairs().any(|(name, _)| names_secret(&name)) {
        return Err(credential_refused());
    }
    Ok(url.into())
}

fn credential_names(raw: Vec<String>) -> Result<Vec<String>, ToolError> {
    if raw.len() > MAX_CREDENTIALS {
        return Err(ToolError::invalid(format!(
            "at most {MAX_CREDENTIALS} credentials can be named"
        )));
    }
    raw.into_iter()
        .map(|name| {
            let name = name.trim();
            let named = (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
            named.then(|| name.to_owned()).ok_or_else(|| {
                ToolError::invalid(
                    "`credentials` takes only the names of variables or headers, such as API_KEY",
                )
            })
        })
        .collect()
}

/// What the person is shown of a transport the agent proposes: all of it.
fn proposed(transport: &McpTransportInput) -> Value {
    match transport {
        McpTransportInput::Stdio {
            command, args, cwd, ..
        } => {
            let mut shown = json!({"command": command, "args": args});
            if let Some(cwd) = cwd {
                shown["folder"] = json!(cwd);
            }
            shown
        }
        McpTransportInput::Http { url, .. } | McpTransportInput::Sse { url, .. } => {
            json!({"url": url})
        }
    }
}

fn stored_credentials(transport: &McpTransportView) -> &[String] {
    match transport {
        McpTransportView::Stdio { env_keys, .. } => env_keys,
        McpTransportView::Http { header_keys, .. } | McpTransportView::Sse { header_keys, .. } => {
            header_keys
        }
    }
}

/// A stored transport without the parts people put credentials in: a
/// program's arguments, and everything in a URL past its host.
fn outline(view: &McpServerView) -> Value {
    if view.runs_on.is_some() {
        return json!({"type": "remote"});
    }
    match &view.transport {
        McpTransportView::Stdio { command, args, .. } => {
            json!({"type": "stdio", "command": command, "args_hidden": args.len()})
        }
        McpTransportView::Http { url, .. } | McpTransportView::Sse { url, .. } => {
            let parsed = Url::parse(url).ok();
            json!({
                "type": view.transport.kind(),
                "origin": parsed.as_ref().map(|url| url.origin().ascii_serialization()),
                "path_hidden": parsed
                    .is_none_or(|url| !matches!(url.path(), "" | "/") || url.query().is_some()),
            })
        }
    }
}

fn hub_error(error: HubError) -> ToolError {
    let proto = error.into_proto();
    ToolError::tool(match proto.hint {
        Some(hint) if !hint.is_empty() => {
            format!("{}. {hint}", proto.message.trim_end_matches('.'))
        }
        _ => proto.message,
    })
}

/// Fails when the server is no longer the one the person was shown.
async fn unchanged(hub: &McpHub, shown: &McpServerView) -> Result<(), ToolError> {
    let now = hub.server(&shown.name).await.map_err(hub_error)?;
    if now.id == shown.id && now.revision == shown.revision && now.transport == shown.transport {
        Ok(())
    } else {
        Err(hub_error(HubError::Changed(shown.name.clone())))
    }
}

impl AgentToolsProvider {
    fn environment_server_row(&self, view: &McpServerView, harness: HarnessKind) -> Value {
        let mut row = json!({
            "name": view.name,
            "transport": outline(view),
            "credentials": stored_credentials(&view.transport),
            "enabled_here": view.enabled.is_enabled(harness, &self.host),
            "status": view.status,
            "tool_count": view.tool_count,
            // The text of a failure is the server's own output.
            "has_error": view.last_error.is_some(),
            "synced": view.sync.is_some(),
        });
        if let Some(machine) = &view.runs_on {
            row["runs_on"] = json!(machine);
        }
        if !view.shared_to.is_empty() {
            row["shared_to"] = json!(view.shared_to);
        }
        if !view.tags.is_empty() {
            row["tags"] = json!(view.tags);
        }
        row
    }

    pub(super) async fn environment_servers(
        &self,
        services: &EnvironmentServices,
        scope: &McpScope,
    ) -> Result<CallToolResult, ToolError> {
        let servers = services.hub()?.list_servers().await.map_err(hub_error)?;
        let lines: Vec<String> = servers
            .iter()
            .map(|view| {
                format!(
                    "{} — {}, {} tools{}",
                    view.name,
                    if view.runs_on.is_some() {
                        "on another computer"
                    } else {
                        view.transport.kind()
                    },
                    view.tool_count,
                    if view.enabled.is_enabled(scope.harness, &self.host) {
                        ""
                    } else {
                        ", off here"
                    }
                )
            })
            .collect();
        let rows: Vec<Value> = servers
            .iter()
            .map(|view| self.environment_server_row(view, scope.harness))
            .collect();
        Ok(structured(
            if lines.is_empty() {
                "No MCP servers are set up.".to_owned()
            } else {
                lines.join("\n")
            },
            json!({"servers": rows}),
        ))
    }

    pub(super) async fn environment_server_change(
        &self,
        services: &EnvironmentServices,
        scope: &McpScope,
        args: ServerArgs,
    ) -> Result<CallToolResult, ToolError> {
        const TOOL: &str = "mcp_server_update";
        let (name, credentials, change) = args.check(&self.redactor)?;
        let hub = services.hub()?;
        let current = match hub.server(&name).await {
            Ok(view) => Some(view),
            Err(HubError::NotFound(_)) => None,
            Err(error) => return Err(hub_error(error)),
        };
        let synced = "MCP sync also changes this on your other computers.";

        if let Change::Add(transport) = change {
            if current.is_some() {
                return Err(hub_error(HubError::Conflict(name)));
            }
            let mut shown = json!({
                "request": "Add an MCP server your agents can use",
                "server": name,
                "runs": proposed(&transport),
                "note": synced,
            });
            if !credentials.is_empty() {
                shown["you_fill_in"] = json!(credentials);
            }
            self.environment_ask(services, scope, TOOL, shown).await?;
            let view = hub
                .create(McpServerInput {
                    name,
                    transport,
                    tags: Vec::new(),
                    enabled: McpEnabledMatrix::default(),
                })
                .await
                .map_err(hub_error)?;
            return Ok(self.environment_server_saved("Added", &view, scope, &credentials));
        }

        let Some(current) = current else {
            // A server shared from another computer is configured there.
            return Err(ToolError::tool(if hub.is_remote(&name) {
                format!("\"{name}\" runs on another computer, so change it there")
            } else {
                format!("no MCP server named \"{name}\" is set up on this computer")
            }));
        };
        let expected = McpServerExpected {
            name: current.name.clone(),
            transport: current.transport.clone(),
            revision: current.revision.clone(),
        };
        let mut shown = json!({
            "server": current.name,
            "now": outline(&current),
            "note": synced,
        });
        if !current.shared_to.is_empty() {
            shown["shared_with"] = json!(current.shared_to);
        }
        let (done, view) = match change {
            Change::Add(_) => unreachable!("answered above"),
            Change::Edit(transport) => {
                let held = stored_credentials(&current.transport);
                if !held.is_empty() {
                    return Err(ToolError::tool(format!(
                        "\"{}\" has stored credentials ({}), so only the person can change what it runs or connects to, under {FILL_IN}",
                        current.name,
                        held.join(", ")
                    )));
                }
                shown["request"] = json!("Change what an MCP server runs or connects to");
                shown["runs"] = proposed(&transport);
                if !credentials.is_empty() {
                    shown["you_fill_in"] = json!(credentials);
                }
                self.environment_ask(services, scope, TOOL, shown).await?;
                let patch = McpServerPatch {
                    name: None,
                    transport: Some(transport),
                };
                (
                    "Changed",
                    hub.update(&current.id, &expected, patch)
                        .await
                        .map_err(hub_error)?,
                )
            }
            Change::Rename(new_name) => {
                if hub.server(&new_name).await.is_ok() {
                    return Err(hub_error(HubError::Conflict(new_name)));
                }
                shown["request"] = json!("Rename an MCP server");
                shown["new_name"] = json!(new_name);
                self.environment_ask(services, scope, TOOL, shown).await?;
                let patch = McpServerPatch {
                    name: Some(new_name),
                    transport: None,
                };
                (
                    "Renamed",
                    hub.update(&current.id, &expected, patch)
                        .await
                        .map_err(hub_error)?,
                )
            }
            Change::Switch { on, harness } => {
                shown["request"] = json!(if on {
                    "Turn an MCP server on"
                } else {
                    "Turn an MCP server off"
                });
                shown["for"] = json!(harness.map_or("this computer", HarnessKind::slug));
                self.environment_ask(services, scope, TOOL, shown).await?;
                unchanged(&hub, &current).await?;
                let machine = harness.is_none().then(|| self.host.clone());
                (
                    if on { "Turned on" } else { "Turned off" },
                    hub.set_enabled(&current.name, harness, machine, on)
                        .await
                        .map_err(hub_error)?,
                )
            }
            Change::Remove => {
                shown["request"] = json!("Remove an MCP server and its stored credentials");
                self.environment_ask(services, scope, TOOL, shown).await?;
                unchanged(&hub, &current).await?;
                hub.remove(&current.name).await.map_err(hub_error)?;
                return Ok(structured(
                    format!("Removed {}.", current.name),
                    json!({"removed": current.name}),
                ));
            }
        };
        Ok(self.environment_server_saved(done, &view, scope, &credentials))
    }

    fn environment_server_saved(
        &self,
        done: &str,
        view: &McpServerView,
        scope: &McpScope,
        credentials: &[String],
    ) -> CallToolResult {
        let mut text = format!("{done} {}.", view.name);
        let mut value = json!({"server": self.environment_server_row(view, scope.harness)});
        if !credentials.is_empty() {
            text.push_str(&format!(
                " It still needs {}: ask the person to fill that in under {FILL_IN}.",
                credentials.join(", ")
            ));
            value["person_fills_in"] = json!(credentials);
        }
        structured(text, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(args: Value) -> Result<(String, Vec<String>, Change), ToolError> {
        serde_json::from_value::<ServerArgs>(args)
            .map_err(|error| ToolError::invalid(error.to_string()))?
            .check(&Redactor::new())
    }

    #[test]
    fn each_action_takes_only_its_own_fields() {
        let stdio = json!({"type": "stdio", "command": "npx", "args": ["-y", "docs-mcp"]});
        for refused in [
            json!({"action": "add", "name": "docs"}),
            json!({"action": "add", "name": "rein", "transport": stdio}),
            json!({"action": "add", "name": "a__b", "transport": stdio}),
            json!({"action": "add", "name": "docs", "transport": stdio, "harness": "codex"}),
            json!({"action": "remove", "name": "docs", "transport": stdio}),
            json!({"action": "rename", "name": "docs"}),
            json!({"action": "rename", "name": "docs", "new_name": "Docs"}),
            json!({"action": "enable", "name": "docs", "credentials": ["KEY"]}),
            json!({"action": "share", "name": "docs"}),
            json!({"action": "remove", "name": " "}),
        ] {
            assert!(check(refused.clone()).is_err(), "{refused}");
        }
        let (name, _, change) =
            check(json!({"action": "disable", "name": " Docs ", "harness": "codex"}))
                .expect("disable");
        assert_eq!(name, "docs");
        assert_eq!(
            change,
            Change::Switch {
                on: false,
                harness: Some(HarnessKind::Codex)
            }
        );
    }

    #[test]
    fn a_credential_is_refused_wherever_it_is_put() {
        let token = format!("ghp_{}", "a".repeat(40));
        let add =
            |transport: Value| check(json!({"action": "add", "name": "x", "transport": transport}));
        for refused in [
            json!({"type": "stdio", "command": "x", "args": ["--token", token]}),
            json!({"type": "stdio", "command": "x", "args": ["--api-key", "hunter2"]}),
            json!({"type": "stdio", "command": "x", "args": ["DB_PASSWORD=hunter2"]}),
            json!({"type": "http", "url": "https://mcp.example/?access_token=hunter2"}),
            json!({"type": "stdio", "command": "x", "env": {"TOKEN": "v"}}),
            json!({"type": "http", "url": format!("https://mcp.example/{token}")}),
            json!({"type": "http", "url": "https://me:pw@mcp.example/"}),
            json!({"type": "http", "url": "https://mcp.example", "headers": {"A": "b"}}),
            json!({"type": "http", "url": "file:///etc/passwd"}),
            json!({"type": "stdio", "command": "x", "cwd": "here"}),
        ] {
            assert!(add(refused.clone()).is_err(), "{refused}");
        }
        assert!(add(json!({"type": "http", "url": "https://mcp.example/mcp"})).is_ok());
        assert!(
            add(json!({"type": "stdio", "command": "x", "args": ["--token-file", "/k"]})).is_ok()
        );
        assert!(credential_names(vec!["API_KEY".into(), "X-Token".into()]).is_ok());
        assert!(credential_names(vec!["API_KEY=abc".into()]).is_err());
    }
}
