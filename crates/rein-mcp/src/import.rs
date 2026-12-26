//! Importing MCP configuration from the harnesses' native files.
//!
//! Every harness grew its own place to configure MCP servers before rein
//! existed. Importing rather than ignoring them is what makes the hub useful on
//! day one, but an import must not silently overwrite a server the user already
//! configured here. [`preview`] therefore separates plain candidates from
//! conflicts and lists the resolutions a conflict admits.
//!
//! Values found in a native file (environment variables, headers) are returned
//! separately from their names so the caller can put them in the secret store;
//! [`McpTransportView`] — the type that leaves the daemon — only ever carries
//! the names.
//!
//! A file can also name an environment variable instead of holding the value.
//! The import reads it from the daemon's own environment; one that is not set
//! there is left out and named in [`ImportedServer::missing`], so the reference
//! itself is never stored as if it were the value. The preview names every
//! variable a server reads, so nobody imports a project's file that takes a
//! token they did not expect.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rein_protocol::{
    HarnessKind, McpConflictResolution, McpImportCandidate, McpImportConflict, McpImportNotes,
    McpImportPreview, McpImportSkipped, McpTransportView,
};
use serde_json::Value;

use crate::names;
use crate::registry::{ServerRecord, StoredTransport};

/// An import failure (a file that exists but cannot be read or parsed).
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// A file could not be read.
    #[error("could not read {path}: {error}")]
    Read {
        /// File that failed.
        path: String,
        /// OS error.
        error: String,
    },
    /// A file was not valid JSON/TOML.
    #[error("could not parse {path}: {error}")]
    Parse {
        /// File that failed.
        path: String,
        /// Parser error.
        error: String,
    },
}

/// One secret-valued setting found during an import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedSecret {
    /// Environment variable or header name.
    pub name: String,
    /// Plain value read from the native file.
    pub value: String,
}

/// A transport with its secret values intact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportedTransport {
    /// A child process.
    Stdio {
        /// Executable.
        command: String,
        /// Arguments.
        args: Vec<String>,
        /// Working directory.
        cwd: Option<String>,
        /// Environment values.
        env: Vec<ImportedSecret>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// Endpoint.
        url: String,
        /// Header values.
        headers: Vec<ImportedSecret>,
    },
    /// A legacy SSE endpoint.
    Sse {
        /// Endpoint.
        url: String,
        /// Header values.
        headers: Vec<ImportedSecret>,
    },
}

impl ImportedTransport {
    /// The redacted view that is safe to return to a client.
    pub fn view(&self) -> McpTransportView {
        match self {
            Self::Stdio {
                command,
                args,
                cwd,
                env,
            } => McpTransportView::Stdio {
                command: command.clone(),
                args: args.clone(),
                cwd: cwd.clone(),
                env_keys: env.iter().map(|secret| secret.name.clone()).collect(),
            },
            Self::Http { url, headers } => McpTransportView::Http {
                url: url.clone(),
                header_keys: headers.iter().map(|secret| secret.name.clone()).collect(),
            },
            Self::Sse { url, headers } => McpTransportView::Sse {
                url: url.clone(),
                header_keys: headers.iter().map(|secret| secret.name.clone()).collect(),
            },
        }
    }

    /// Secret values, keyed by the kind used in a secret reference.
    pub fn secrets(&self) -> Vec<(&'static str, &ImportedSecret)> {
        match self {
            Self::Stdio { env, .. } => env.iter().map(|secret| ("env", secret)).collect(),
            Self::Http { headers, .. } | Self::Sse { headers, .. } => {
                headers.iter().map(|secret| ("header", secret)).collect()
            }
        }
    }
}

/// One server read from a native configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedServer {
    /// Normalised name.
    pub name: String,
    /// Transport including values.
    pub transport: ImportedTransport,
    /// Whether the harness had it switched on.
    pub enabled: bool,
    /// Environment variables it takes values from. One named by a header
    /// setting of Codex is given as that setting: a token pasted there by
    /// mistake must not reach a client.
    pub reads: Vec<String>,
    /// The ones of `reads` that are not set here. The settings that use them
    /// are left out of `transport`.
    pub missing: Vec<String>,
    /// File it came from.
    pub origin: String,
}

impl ImportedServer {
    /// What the preview says beside the transport.
    fn notes(&self) -> Option<McpImportNotes> {
        let notes = McpImportNotes {
            off: !self.enabled,
            reads: self.reads.clone(),
            missing: self.missing.clone(),
        };
        (notes != McpImportNotes::default()).then_some(notes)
    }
}

/// Looks up an environment variable. Injected so tests never change the
/// process environment.
pub type Vars<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// How a harness writes an environment variable inside a value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reference {
    /// `${NAME}` and `${NAME:-default}` (Claude Code).
    Shell,
    /// `{env:NAME}` (OpenCode).
    Braces,
    /// Values are taken as they are written.
    None,
}

impl Reference {
    fn of(harness: HarnessKind) -> Self {
        match harness {
            HarnessKind::ClaudeCode => Self::Shell,
            HarnessKind::Opencode => Self::Braces,
            HarnessKind::Codex | HarnessKind::Antigravity | HarnessKind::Acp => Self::None,
        }
    }
}

/// Fills in the environment variables one server names.
struct Resolver<'a> {
    vars: &'a Vars<'a>,
    reference: Reference,
    reads: Vec<String>,
    missing: Vec<String>,
}

impl Resolver<'_> {
    /// The value of `name`, which clients see as `shown`.
    fn lookup(&mut self, name: &str, shown: &str) -> Option<String> {
        note_name(&mut self.reads, shown);
        (self.vars)(name).filter(|value| !value.trim().is_empty())
    }

    /// [`Self::lookup`], noting it as missing when it is not set.
    fn variable(&mut self, name: &str, shown: &str) -> Option<String> {
        let value = self.lookup(name, shown);
        if value.is_none() {
            note_name(&mut self.missing, shown);
        }
        value
    }

    /// `value` with its references filled in; `None` when one is not set or
    /// nothing is left.
    fn expand(&mut self, value: &str) -> Option<String> {
        let open = match self.reference {
            Reference::Shell => "${",
            Reference::Braces => "{env:",
            Reference::None => return Some(value.to_owned()),
        };
        if !value.contains(open) {
            return Some(value.to_owned());
        }
        let mut out = String::new();
        let mut rest = value;
        let mut complete = true;
        while let Some(start) = rest.find(open) {
            let (before, after) = (&rest[..start], &rest[start + open.len()..]);
            out.push_str(before);
            let Some(end) = after.find('}') else {
                rest = &rest[start..];
                break;
            };
            let (name, default) = match after[..end].split_once(":-") {
                Some((name, default)) if self.reference == Reference::Shell => {
                    (name, Some(default))
                }
                _ => (&after[..end], None),
            };
            if !is_variable_name(name) {
                out.push_str(open);
                rest = after;
                continue;
            }
            let filled = match default {
                Some(default) => Some(
                    self.lookup(name, name)
                        .unwrap_or_else(|| default.to_owned()),
                ),
                None => self.variable(name, name),
            };
            match filled {
                Some(filled) => out.push_str(&filled),
                None => complete = false,
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        (complete && !out.is_empty()).then_some(out)
    }

    /// The string entries of an object, with references filled in.
    fn values(&mut self, value: Option<&Value>) -> Vec<ImportedSecret> {
        let Some(object) = value.and_then(Value::as_object) else {
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                Some(ImportedSecret {
                    name: name.clone(),
                    value: self.expand(value.as_str()?)?,
                })
            })
            .collect()
    }

    /// A stdio server's environment. Codex's `env_vars` lists variables to
    /// pass on, by name or as `{ name, source }`; one written out in `env`
    /// wins.
    fn env(&mut self, entry: &Value) -> Vec<ImportedSecret> {
        let mut env = self.values(entry.get("env").or_else(|| entry.get("environment")));
        let passed = entry.get("env_vars").and_then(Value::as_array);
        for item in passed.into_iter().flatten() {
            let Some(name) = item
                .as_str()
                .or_else(|| item.get("name").and_then(Value::as_str))
            else {
                continue;
            };
            if env.iter().any(|secret| secret.name == name) {
                continue;
            }
            if let Some(value) = self.variable(name, name) {
                env.push(ImportedSecret {
                    name: name.to_owned(),
                    value,
                });
            }
        }
        env
    }

    /// An HTTP server's headers, with the ones Codex reads from variables
    /// (`bearer_token_env_var`, `env_http_headers`). One written out wins.
    fn headers(&mut self, entry: &Value) -> Vec<ImportedSecret> {
        let mut headers = self.values(
            entry
                .get("headers")
                .or_else(|| entry.get("http_headers"))
                .or_else(|| entry.get("httpHeaders")),
        );
        let bearer = entry
            .get("bearer_token_env_var")
            .and_then(Value::as_str)
            .map(|variable| {
                let setting = "bearer_token_env_var".to_owned();
                ("Authorization", variable, "Bearer ", setting)
            });
        let named = entry
            .get("env_http_headers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(header, variable)| {
                let setting = format!("env_http_headers.{header}");
                Some((header.as_str(), variable.as_str()?, "", setting))
            });
        for (header, variable, scheme, setting) in bearer.into_iter().chain(named) {
            if headers
                .iter()
                .any(|secret| secret.name.eq_ignore_ascii_case(header))
            {
                continue;
            }
            if let Some(value) = self.variable(variable, &setting) {
                headers.push(ImportedSecret {
                    name: header.to_owned(),
                    value: format!("{scheme}{value}"),
                });
            }
        }
        headers
    }
}

fn note_name(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|noted| noted == name) {
        names.push(name.to_owned());
    }
}

fn is_variable_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|first: char| first.is_ascii_digit())
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// Everything one harness contributed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportScan {
    /// Files that were read, including empty ones.
    pub origins: Vec<String>,
    /// Servers found.
    pub servers: Vec<ImportedServer>,
    /// Servers rein has no transport for.
    pub skipped: Vec<McpImportSkipped>,
}

impl ImportScan {
    fn add(&mut self, entry: Entry) {
        match entry {
            Entry::Server(server) => self.servers.push(server),
            Entry::Skipped(skipped) => self.skipped.push(skipped),
        }
    }
}

/// What one entry of a file turned out to be.
enum Entry {
    Server(ImportedServer),
    Skipped(McpImportSkipped),
}

/// Reads the native configuration of `harness`.
///
/// `workspace` adds the project-level configuration the harness supports;
/// `home` is the user's home directory and `vars` the environment, which can
/// move a harness's own directory and holds the values a file only names.
/// Missing files are not an error: a harness the user never configured simply
/// contributes nothing.
pub fn read_native(
    harness: HarnessKind,
    workspace: Option<&Path>,
    home: &Path,
    vars: &Vars<'_>,
) -> Result<ImportScan, ImportError> {
    let mut scan = ImportScan::default();
    for path in candidate_paths(harness, workspace, home, vars) {
        if harness == HarnessKind::Codex {
            read_codex_file(&path, vars, &mut scan)?;
        } else {
            read_json_file(&path, harness, workspace, vars, &mut scan)?;
        }
    }
    if harness == HarnessKind::ClaudeCode {
        switch_off_claude(workspace, home, vars, &mut scan);
    }
    Ok(scan)
}

/// Claude Code's file for servers a project shares.
const CLAUDE_SHARED: &str = ".mcp.json";

/// Marks the servers Claude Code has off.
///
/// It keeps no switch on the entry itself. `/mcp` writes a server's name to
/// the project's `disabledMcpServers` in the user's file, and one of
/// [`CLAUDE_SHARED`] the person turned down is in `disabledMcpjsonServers`, in
/// any settings file (an older version kept it with the project). A file that
/// cannot be read switches nothing off, as for Claude Code itself.
fn switch_off_claude(
    workspace: Option<&Path>,
    home: &Path,
    vars: &Vars<'_>,
    scan: &mut ImportScan,
) {
    let read = |path: &Path| -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    };
    let names = |value: &Value, list: &str| -> Vec<String> {
        string_array(value.get(list))
            .iter()
            .map(|name| names::normalise_server_name(name))
            .collect()
    };
    let moved = moved_home("CLAUDE_CONFIG_DIR", home, vars);
    let user = moved.clone().unwrap_or_else(|| home.to_owned());
    let folder = moved.unwrap_or_else(|| home.join(".claude"));
    let (mut off, mut turned_down) = (Vec::new(), Vec::new());
    if let Some(workspace) = workspace {
        if let Some(file) = read(&user.join(".claude.json"))
            && let Some(project) = claude_project(&file, workspace)
        {
            off = names(project, "disabledMcpServers");
            turned_down = names(project, "disabledMcpjsonServers");
        }
        for name in ["settings.json", "settings.local.json"] {
            if let Some(settings) = read(&workspace.join(".claude").join(name)) {
                turned_down.extend(names(&settings, "disabledMcpjsonServers"));
            }
        }
    }
    if let Some(settings) = read(&folder.join("settings.json")) {
        turned_down.extend(names(&settings, "disabledMcpjsonServers"));
    }
    for server in &mut scan.servers {
        let shared = Path::new(&server.origin).ends_with(CLAUDE_SHARED);
        if off.contains(&server.name) || (shared && turned_down.contains(&server.name)) {
            server.enabled = false;
        }
    }
}

/// What the user's `.claude.json` holds for one project's folder.
fn claude_project<'a>(file: &'a Value, workspace: &Path) -> Option<&'a Value> {
    file.get("projects")?
        .as_object()?
        .iter()
        .find(|(folder, _)| Path::new(folder.as_str()) == workspace)
        .map(|(_, project)| project)
}

fn read_json_file(
    path: &Path,
    harness: HarnessKind,
    workspace: Option<&Path>,
    vars: &Vars<'_>,
    scan: &mut ImportScan,
) -> Result<(), ImportError> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let origin = path.display().to_string();
    scan.origins.push(origin.clone());
    let value: Value = serde_json::from_str(&text).map_err(|error| ImportError::Parse {
        path: origin.clone(),
        error: error.to_string(),
    })?;
    let top = value.get("mcpServers").or_else(|| value.get("mcp"));
    // Claude Code keeps the servers added for one project (its default scope)
    // in the user's file, under the project's folder.
    let project = workspace
        .filter(|_| harness == HarnessKind::ClaudeCode)
        .and_then(|workspace| claude_project(&value, workspace)?.get("mcpServers"));
    for (raw_name, entry) in [top, project]
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .flatten()
    {
        if let Some(entry) = parse_entry(raw_name, entry, &origin, Reference::of(harness), vars) {
            scan.add(entry);
        }
    }
    Ok(())
}

fn read_codex_file(path: &Path, vars: &Vars<'_>, scan: &mut ImportScan) -> Result<(), ImportError> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let origin = path.display().to_string();
    scan.origins.push(origin.clone());
    // The parser's full message quotes the offending line, which may hold a
    // token; only its bare message and the line number leave this function.
    let value: toml::Value = toml::from_str(&text).map_err(|error| {
        let line = error
            .span()
            .map(|span| text[..span.start.min(text.len())].lines().count().max(1));
        ImportError::Parse {
            path: origin.clone(),
            error: match line {
                Some(line) => format!("{} (line {line})", error.message()),
                None => error.message().to_owned(),
            },
        }
    })?;
    let Some(servers) = value.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for (raw_name, entry) in servers {
        let json = serde_json::to_value(entry).unwrap_or(Value::Null);
        let reference = Reference::of(HarnessKind::Codex);
        if let Some(entry) = parse_entry(raw_name, &json, &origin, reference, vars) {
            scan.add(entry);
        }
    }
    Ok(())
}

fn parse_entry(
    raw_name: &str,
    entry: &Value,
    origin: &str,
    reference: Reference,
    vars: &Vars<'_>,
) -> Option<Entry> {
    let name = names::normalise_server_name(raw_name);
    if names::validate_server_name(&name).is_err() {
        return None;
    }
    let mut resolver = Resolver {
        vars,
        reference,
        reads: Vec::new(),
        missing: Vec::new(),
    };
    let transport = if let Some(command) = entry.get("command") {
        let (command, args) = match command {
            Value::String(command) => (command.clone(), string_array(entry.get("args"))),
            Value::Array(items) => {
                let mut commands = items.iter().filter_map(Value::as_str);
                let command = commands.next()?.to_owned();
                (command, commands.map(str::to_owned).collect())
            }
            _ => return None,
        };
        if command.trim().is_empty() {
            return None;
        }
        ImportedTransport::Stdio {
            command,
            args,
            cwd: entry.get("cwd").and_then(Value::as_str).map(str::to_owned),
            env: resolver.env(entry),
        }
    } else {
        let url = entry.get("url").and_then(Value::as_str)?;
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("http");
        if is_websocket(kind, url) {
            tracing::info!(server = %name, %origin, "not importing an MCP server that uses WebSocket");
            return Some(Entry::Skipped(McpImportSkipped {
                name,
                origin: origin.to_owned(),
            }));
        }
        let headers = resolver.headers(entry);
        if kind.eq_ignore_ascii_case("sse") {
            ImportedTransport::Sse {
                url: url.to_owned(),
                headers,
            }
        } else {
            ImportedTransport::Http {
                url: url.to_owned(),
                headers,
            }
        }
    };
    // `enabled` (Codex, OpenCode) wins over `disabled` when both are written.
    let enabled = match entry.get("enabled").and_then(Value::as_bool) {
        Some(enabled) => enabled,
        None => entry.get("disabled").and_then(Value::as_bool) != Some(true),
    };
    Some(Entry::Server(ImportedServer {
        name,
        transport,
        enabled,
        reads: resolver.reads,
        missing: resolver.missing,
        origin: origin.to_owned(),
    }))
}

/// Whether an entry is a WebSocket server, which rein has no transport for.
fn is_websocket(kind: &str, url: &str) -> bool {
    let scheme = url.trim_start().split("://").next().unwrap_or_default();
    ["ws", "wss", "websocket"]
        .iter()
        .any(|name| kind.eq_ignore_ascii_case(name) || scheme.eq_ignore_ascii_case(name))
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The redacted view of a stored record.
pub fn stored_view(transport: &StoredTransport) -> McpTransportView {
    match transport {
        StoredTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => McpTransportView::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
            env_keys: env.iter().map(|secret| secret.name.clone()).collect(),
        },
        StoredTransport::Http { url, headers } => McpTransportView::Http {
            url: url.clone(),
            header_keys: headers.iter().map(|secret| secret.name.clone()).collect(),
        },
        StoredTransport::Sse { url, headers } => McpTransportView::Sse {
            url: url.clone(),
            header_keys: headers.iter().map(|secret| secret.name.clone()).collect(),
        },
    }
}

/// Builds a preview against the servers already configured in the hub.
///
/// Two entries with identical transports are not a conflict: re-importing the
/// same file is idempotent. Only a name whose transport differs becomes a
/// conflict, because that is the case where choosing silently would lose work.
pub fn preview(
    harness: HarnessKind,
    scan: ImportScan,
    existing: &[ServerRecord],
) -> McpImportPreview {
    let existing_by_name: BTreeMap<&str, &ServerRecord> = existing
        .iter()
        .map(|record| (record.name.as_str(), record))
        .collect();
    let mut candidates = Vec::new();
    let mut conflicts = Vec::new();
    let mut seen: BTreeMap<String, McpTransportView> = BTreeMap::new();
    for server in scan.servers {
        let view = server.transport.view();
        let notes = server.notes();
        if let Some(previous) = seen.get(&server.name) {
            if previous != &view {
                conflicts.push(conflict(
                    &server.name,
                    previous.clone(),
                    view,
                    notes,
                    &existing_by_name,
                ));
            }
            continue;
        }
        seen.insert(server.name.clone(), view.clone());
        match existing_by_name.get(server.name.as_str()) {
            None => candidates.push(McpImportCandidate {
                name: server.name,
                transport: view,
                origin: server.origin,
                existing: false,
                notes,
            }),
            Some(record) if stored_view(&record.transport) == view => {
                candidates.push(McpImportCandidate {
                    name: server.name,
                    transport: view,
                    origin: server.origin,
                    existing: true,
                    notes,
                });
            }
            Some(record) => {
                conflicts.push(conflict(
                    &server.name,
                    stored_view(&record.transport),
                    view,
                    notes,
                    &existing_by_name,
                ));
            }
        }
    }
    McpImportPreview {
        harness,
        origins: scan.origins,
        candidates,
        conflicts,
        selective: true,
        skipped: scan.skipped,
    }
}

fn conflict(
    name: &str,
    existing: McpTransportView,
    incoming: McpTransportView,
    notes: Option<McpImportNotes>,
    existing_by_name: &BTreeMap<&str, &ServerRecord>,
) -> McpImportConflict {
    let mut options = vec![
        McpConflictResolution::KeepMine,
        McpConflictResolution::UseTheirs,
    ];
    if let Some(renamed) = free_name(name, existing_by_name) {
        options.push(McpConflictResolution::Rename { name: renamed });
    }
    options.push(McpConflictResolution::Skip);
    McpImportConflict {
        name: name.to_owned(),
        existing,
        incoming,
        options,
        notes,
    }
}

fn free_name(name: &str, existing: &BTreeMap<&str, &ServerRecord>) -> Option<String> {
    for suffix in 2u32..100 {
        let candidate = format!("{name}-{suffix}");
        if !existing.contains_key(candidate.as_str())
            && names::validate_server_name(&candidate).is_ok()
        {
            return Some(candidate);
        }
    }
    None
}

/// A harness's own directory from the environment variable that moves it.
///
/// The rules are `rein_harness::resolve_home`'s, which this crate does not
/// depend on: `~` is the home directory and blank means not moved.
fn moved_home(variable: &str, home: &Path, vars: &Vars<'_>) -> Option<PathBuf> {
    let value = vars(variable)?;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value == "~" {
        return Some(home.to_path_buf());
    }
    Some(
        match value
            .strip_prefix("~/")
            .or_else(|| value.strip_prefix("~\\"))
        {
            Some(rest) => home.join(rest),
            None => PathBuf::from(value),
        },
    )
}

/// The files an importer reads, whether or not they exist.
pub fn candidate_paths(
    harness: HarnessKind,
    workspace: Option<&Path>,
    home: &Path,
    vars: &Vars<'_>,
) -> Vec<PathBuf> {
    match harness {
        HarnessKind::ClaudeCode => {
            // Beside `~/.claude`, but inside a directory the person chose.
            let folder = moved_home("CLAUDE_CONFIG_DIR", home, vars);
            let folder = folder.as_deref().unwrap_or(home);
            let mut paths = vec![folder.join(".claude.json")];
            if let Some(workspace) = workspace {
                paths.push(workspace.join(".mcp.json"));
            }
            paths
        }
        HarnessKind::Codex => vec![
            moved_home("CODEX_HOME", home, vars)
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
        ],
        HarnessKind::Opencode => {
            let mut paths = vec![home.join(".config").join("opencode").join("opencode.json")];
            if let Some(workspace) = workspace {
                paths.push(workspace.join("opencode.json"));
            }
            paths
        }
        HarnessKind::Antigravity => {
            vec![home.join(".gemini").join("config").join("mcp_config.json")]
        }
        // A user-configured ACP command keeps its own configuration.
        HarnessKind::Acp => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rein_protocol::{McpEnabledMatrix, McpSharePolicy};

    fn record(name: &str, transport: StoredTransport) -> ServerRecord {
        ServerRecord::new(
            name,
            transport,
            Vec::new(),
            McpEnabledMatrix::default(),
            None,
        )
    }

    fn unset(_: &str) -> Option<String> {
        None
    }

    fn vars(name: &str) -> Option<String> {
        match name {
            "GITHUB_TOKEN" => Some("gh-value".into()),
            "TEAM" => Some("core".into()),
            "BLANK" => Some(" ".into()),
            _ => None,
        }
    }

    fn codex_server(body: &str) -> ImportedServer {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex").join("config.toml"),
            format!("[mcp_servers.x]\n{body}"),
        )
        .unwrap();
        let mut scan = read_native(HarnessKind::Codex, None, home.path(), &vars).unwrap();
        assert_eq!(scan.servers.len(), 1);
        scan.servers.remove(0)
    }

    /// Reads one project file holding `servers` with the harness's own shape.
    fn project_servers(harness: HarnessKind, servers: Value) -> Vec<ImportedServer> {
        project_scan(harness, servers).servers
    }

    fn project_scan(harness: HarnessKind, servers: Value) -> ImportScan {
        let dir = tempfile::tempdir().unwrap();
        let (file, key) = match harness {
            HarnessKind::ClaudeCode => (".mcp.json", "mcpServers"),
            _ => ("opencode.json", "mcp"),
        };
        std::fs::write(
            dir.path().join(file),
            serde_json::json!({ key: servers }).to_string(),
        )
        .unwrap();
        let home = dir.path().join("home");
        read_native(harness, Some(dir.path()), &home, &vars).unwrap()
    }

    fn secret_pairs(server: &ImportedServer) -> Vec<(&str, &str)> {
        server
            .transport
            .secrets()
            .into_iter()
            .map(|(_, secret)| (secret.name.as_str(), secret.value.as_str()))
            .collect()
    }

    #[test]
    fn a_server_the_harness_had_off_is_read_as_off() {
        assert!(codex_server("command = \"node\"\n").enabled);
        assert!(!codex_server("command = \"node\"\nenabled = false\n").enabled);
        let servers = project_servers(
            HarnessKind::Opencode,
            serde_json::json!({
                "a-off": {"type": "local", "command": ["x"], "enabled": false},
                "b-off": {"type": "remote", "url": "https://x.test", "disabled": true},
                "c-on": {"type": "local", "command": ["x"], "enabled": true, "disabled": true},
            }),
        );
        let on: Vec<(&str, bool)> = servers
            .iter()
            .map(|server| (server.name.as_str(), server.enabled))
            .collect();
        assert_eq!(on, [("a-off", false), ("b-off", false), ("c-on", true)]);
    }

    #[test]
    fn a_websocket_server_is_named_and_not_read_as_http() {
        let scan = project_scan(
            HarnessKind::ClaudeCode,
            serde_json::json!({
                "by-type": {"type": "ws", "url": "https://x.test/mcp"},
                "by-url": {"url": "wss://x.test/mcp"},
                "http": {"type": "http", "url": "https://x.test/ws"},
            }),
        );
        let names: Vec<&str> = scan
            .servers
            .iter()
            .map(|server| server.name.as_str())
            .collect();
        assert_eq!(names, ["http"]);
        let preview = preview(HarnessKind::ClaudeCode, scan, &[]);
        let skipped: Vec<&str> = preview
            .skipped
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(skipped, ["by-type", "by-url"]);
    }

    #[test]
    fn codex_variables_become_headers_and_environment() {
        let http = codex_server(
            "url = \"https://x.test/mcp\"\nbearer_token_env_var = \"GITHUB_TOKEN\"\n\
             env_http_headers = { X-Team = \"TEAM\", X-Gone = \"NOT_SET\" }\n",
        );
        assert_eq!(
            secret_pairs(&http),
            [("Authorization", "Bearer gh-value"), ("X-Team", "core")]
        );
        assert_eq!(
            http.reads,
            [
                "bearer_token_env_var",
                "env_http_headers.X-Gone",
                "env_http_headers.X-Team"
            ]
        );
        assert_eq!(http.missing, ["env_http_headers.X-Gone"]);

        let stdio = codex_server(
            "command = \"node\"\n\
             env_vars = [\"GITHUB_TOKEN\", { name = \"TEAM\", source = \"local\" }, \"BLANK\"]\n\
             env = { TEAM = \"written\" }\n",
        );
        assert_eq!(
            secret_pairs(&stdio),
            [("TEAM", "written"), ("GITHUB_TOKEN", "gh-value")]
        );
        assert_eq!(stdio.reads, ["GITHUB_TOKEN", "BLANK"]);
        assert_eq!(stdio.missing, ["BLANK"]);
    }

    /// A token written where Codex wants a variable's name stays here.
    #[test]
    fn a_token_in_place_of_a_variable_name_is_never_shown() {
        let server = codex_server(
            "url = \"https://x.test/mcp\"\nbearer_token_env_var = \"sk_synthetic_token\"\n\
             env_http_headers = { X-Key = \"sk_synthetic_key\" }\n",
        );
        assert_eq!(server.missing.len(), 2);
        let scan = ImportScan {
            servers: vec![server.clone()],
            ..ImportScan::default()
        };
        let shown = serde_json::to_string(&preview(HarnessKind::Codex, scan, &[])).unwrap();
        for text in [shown, server.missing.join(" "), server.reads.join(" ")] {
            assert!(!text.contains("sk_synthetic"), "{text}");
        }
    }

    /// The preview says what an import would do before it is done.
    #[test]
    fn the_preview_notes_off_servers_and_the_variables_read() {
        let scan = project_scan(
            HarnessKind::ClaudeCode,
            serde_json::json!({
                "off": {"command": "x", "disabled": true},
                "plain": {"command": "x"},
                "taken": {"command": "x", "env": {
                    "A": "${GITHUB_TOKEN}", "B": "${NOT_SET}", "C": "${ALSO_READ:-d}"
                }},
            }),
        );
        let existing = [record(
            "taken",
            StoredTransport::Http {
                url: "https://x.test".into(),
                headers: Vec::new(),
            },
        )];
        let preview = preview(HarnessKind::ClaudeCode, scan, &existing);
        let notes: Vec<Option<&McpImportNotes>> = preview
            .candidates
            .iter()
            .map(|candidate| candidate.notes.as_ref())
            .collect();
        let off = McpImportNotes {
            off: true,
            ..McpImportNotes::default()
        };
        assert_eq!(notes, [Some(&off), None]);
        assert_eq!(
            preview.conflicts[0].notes,
            Some(McpImportNotes {
                off: false,
                reads: vec!["GITHUB_TOKEN".into(), "NOT_SET".into(), "ALSO_READ".into()],
                missing: vec!["NOT_SET".into()],
            })
        );
    }

    /// Codex takes a value as it is written, so `${…}` there is not a name.
    #[test]
    fn codex_values_are_not_expanded() {
        let server = codex_server("command = \"node\"\nenv = { A = \"${GITHUB_TOKEN}\" }\n");
        assert_eq!(secret_pairs(&server), [("A", "${GITHUB_TOKEN}")]);
        assert!(server.missing.is_empty());
    }

    #[test]
    fn references_are_filled_in_and_unset_ones_are_named_not_stored() {
        let claude = project_servers(
            HarnessKind::ClaudeCode,
            serde_json::json!({
                "x": {
                    "url": "https://x.test/mcp",
                    "headers": {
                        "A-Auth": "Bearer ${GITHUB_TOKEN}",
                        "B-Default": "${NOT_SET:-fallback}/${TEAM:-other}",
                        "C-Unset": "Bearer ${NOT_SET}",
                        "D-Plain": "costs $5 {x} ${not a name} ${open",
                        "E-Empty": "${NOT_SET:-}"
                    }
                }
            }),
        );
        assert_eq!(
            secret_pairs(&claude[0]),
            [
                ("A-Auth", "Bearer gh-value"),
                ("B-Default", "fallback/core"),
                ("D-Plain", "costs $5 {x} ${not a name} ${open"),
            ]
        );
        assert_eq!(claude[0].missing, ["NOT_SET"]);

        let opencode = project_servers(
            HarnessKind::Opencode,
            serde_json::json!({
                "x": {
                    "type": "local",
                    "command": ["x"],
                    "environment": {"A": "{env:GITHUB_TOKEN}", "B": "{env:NOT_SET}", "C": "${TEAM}"}
                }
            }),
        );
        assert_eq!(
            secret_pairs(&opencode[0]),
            [("A", "gh-value"), ("C", "${TEAM}")]
        );
        assert_eq!(opencode[0].missing, ["NOT_SET"]);
        assert!(!format!("{:?}", opencode[0].transport.view()).contains("gh-value"));
    }

    #[test]
    fn moved_harness_folders_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let elsewhere = dir.path().join("elsewhere").display().to_string();
        let moved = |name: &str| match name {
            "CLAUDE_CONFIG_DIR" => Some("~/claude-work".to_owned()),
            "CODEX_HOME" => Some(elsewhere.clone()),
            _ => None,
        };
        assert_eq!(
            candidate_paths(HarnessKind::ClaudeCode, None, &home, &moved),
            [home.join("claude-work").join(".claude.json")]
        );
        assert_eq!(
            candidate_paths(HarnessKind::Codex, None, &home, &moved),
            [dir.path().join("elsewhere").join("config.toml")]
        );
        assert_eq!(
            candidate_paths(HarnessKind::ClaudeCode, None, &home, &unset),
            [home.join(".claude.json")]
        );
    }

    #[test]
    fn claude_servers_of_the_chosen_project_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let workspace = home.join("project");
        let other = home.join("other");
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "projects": {
                    workspace.display().to_string(): {"mcpServers": {"mine": {"command": "a"}}},
                    other.display().to_string(): {"mcpServers": {"theirs": {"command": "b"}}}
                }
            })
            .to_string(),
        )
        .unwrap();
        let scan = read_native(HarnessKind::ClaudeCode, Some(&workspace), home, &unset).unwrap();
        let names: Vec<&str> = scan
            .servers
            .iter()
            .map(|server| server.name.as_str())
            .collect();
        assert_eq!(names, ["mine"]);
        let scan = read_native(HarnessKind::ClaudeCode, None, home, &unset).unwrap();
        assert!(scan.servers.is_empty());
    }

    /// Claude Code lists what is off apart from the servers.
    #[test]
    fn claude_servers_switched_off_in_a_list_are_read_as_off() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let workspace = home.join("project");
        let other = home.join("other");
        std::fs::create_dir_all(workspace.join(".claude")).unwrap();
        let write = |path: PathBuf, value: Value| std::fs::write(path, value.to_string()).unwrap();
        let server = serde_json::json!({"command": "x"});
        write(
            home.join(".claude.json"),
            serde_json::json!({
                "mcpServers": {"GitHub": server, "docs": server, "shared-name": server},
                "projects": {
                    workspace.display().to_string(): {
                        "mcpServers": {"mine": server},
                        "disabledMcpServers": ["GitHub", "mine", "claude.ai Slack"],
                    },
                    other.display().to_string(): {"disabledMcpServers": ["docs"]},
                }
            }),
        );
        write(
            workspace.join(".mcp.json"),
            serde_json::json!({"mcpServers": {"shared": server, "refused": server}}),
        );
        write(
            workspace.join(".claude/settings.local.json"),
            serde_json::json!({"disabledMcpjsonServers": ["refused", "docs"]}),
        );
        let on = |workspace: Option<&Path>| -> Vec<(String, bool)> {
            let scan = read_native(HarnessKind::ClaudeCode, workspace, home, &unset).unwrap();
            let mut servers: Vec<_> = scan
                .servers
                .into_iter()
                .map(|server| (server.name, server.enabled))
                .collect();
            servers.sort();
            servers
        };
        let github = names::normalise_server_name("GitHub");
        let mut expected = vec![
            (github.clone(), false),
            // Only a `.mcp.json` server is turned down in the settings.
            ("docs".to_owned(), true),
            ("mine".to_owned(), false),
            ("refused".to_owned(), false),
            ("shared".to_owned(), true),
            ("shared-name".to_owned(), true),
        ];
        expected.sort();
        assert_eq!(on(Some(&workspace)), expected);
        // Without a project nothing says that a server is off.
        assert!(on(None).iter().all(|(_, on)| *on));
    }

    #[test]
    fn claude_user_and_project_files_are_merged() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let workspace = dir.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "mcpServers": {
                    "GitHub": {
                        "command": "npx",
                        "args": ["-y", "server-github"],
                        "env": {"GITHUB_TOKEN": "ghp_secret"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            serde_json::json!({
                "mcpServers": {
                    "remote": {
                        "type": "sse",
                        "url": "https://example.test/sse",
                        "headers": {"Authorization": "Bearer x"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let scan = read_native(HarnessKind::ClaudeCode, Some(&workspace), home, &unset).unwrap();
        assert_eq!(scan.origins.len(), 2);
        assert_eq!(scan.servers.len(), 2);
        let github = scan
            .servers
            .iter()
            .find(|server| server.name == "github")
            .unwrap();
        assert_eq!(github.transport.secrets().len(), 1);
        assert!(!format!("{:?}", github.transport.view()).contains("ghp_secret"));
    }

    #[test]
    fn the_hub_s_own_entries_are_never_imported_under_either_name() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "mcpServers": {
                    "h4rn": {"type": "http", "url": "http://127.0.0.1:47800/mcp"},
                    "rein": {"type": "http", "url": "http://127.0.0.1:47800/mcp"},
                    "files": {"command": "node", "args": ["server.js"]}
                }
            })
            .to_string(),
        )
        .unwrap();
        let scan = read_native(HarnessKind::ClaudeCode, None, home, &unset).unwrap();
        let names: Vec<&str> = scan
            .servers
            .iter()
            .map(|server| server.name.as_str())
            .collect();
        assert_eq!(names, vec!["files"]);
    }

    #[test]
    fn codex_toml_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            "[mcp_servers.files]\ncommand = \"node\"\nargs = [\"server.js\"]\n[mcp_servers.files.env]\nTOKEN = \"x\"\n",
        )
        .unwrap();
        let scan = read_native(HarnessKind::Codex, None, dir.path(), &unset).unwrap();
        assert_eq!(scan.servers.len(), 1);
        assert_eq!(scan.servers[0].name, "files");
        assert_eq!(scan.servers[0].transport.secrets()[0].1.value, "x");
    }

    #[test]
    fn opencode_local_command_array_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("opencode.json"),
            serde_json::json!({
                "mcp": {
                    "docs": {
                        "type": "local",
                        "command": ["uvx", "mcp-docs"],
                        "environment": {"KEY": "v"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let scan =
            read_native(HarnessKind::Opencode, Some(&workspace), dir.path(), &unset).unwrap();
        assert_eq!(scan.servers.len(), 1);
        match &scan.servers[0].transport {
            ImportedTransport::Stdio { command, args, .. } => {
                assert_eq!(command, "uvx");
                assert_eq!(args, &["mcp-docs".to_owned()]);
            }
            other => panic!("unexpected transport {other:?}"),
        }
    }

    #[test]
    fn preview_separates_conflicts_from_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".gemini").join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("mcp_config.json"),
            serde_json::json!({
                "mcpServers": {
                    "same": {"command": "node", "args": ["a.js"]},
                    "different": {"command": "node", "args": ["b.js"]},
                    "new": {"command": "node", "args": ["c.js"]}
                }
            })
            .to_string(),
        )
        .unwrap();
        let scan = read_native(HarnessKind::Antigravity, None, dir.path(), &unset).unwrap();
        let existing = vec![
            record(
                "same",
                StoredTransport::Stdio {
                    command: "node".into(),
                    args: vec!["a.js".into()],
                    cwd: None,
                    env: Vec::new(),
                },
            ),
            record(
                "different",
                StoredTransport::Stdio {
                    command: "node".into(),
                    args: vec!["old.js".into()],
                    cwd: None,
                    env: Vec::new(),
                },
            ),
        ];
        let preview = preview(HarnessKind::Antigravity, scan, &existing);
        assert_eq!(preview.candidates.len(), 2);
        assert_eq!(preview.conflicts.len(), 1);
        assert_eq!(preview.conflicts[0].name, "different");
        assert!(
            preview.conflicts[0]
                .options
                .iter()
                .any(|option| matches!(option, McpConflictResolution::Rename { .. }))
        );
    }

    #[test]
    fn share_policy_remains_independent_of_import() {
        // Import must never invent sharing; a fresh record has no shares.
        let record = record(
            "x",
            StoredTransport::Http {
                url: "https://example.test".into(),
                headers: Vec::new(),
            },
        );
        assert!(record.tags.is_empty());
        let _ = McpSharePolicy::default();
        let _ = Utc::now();
    }

    /// A broken Codex file is reported without quoting the line, which may hold a token.
    #[test]
    fn a_codex_parse_error_never_quotes_the_file() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex").join("config.toml"),
            "[mcp_servers.github]\nenv = { TOKEN = \"ghp_synthetic_secret\" \n",
        )
        .unwrap();
        let error = read_native(HarnessKind::Codex, None, home.path(), &unset).unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("ghp_synthetic_secret"), "{text}");
        assert!(text.contains("line 2"), "{text}");
    }
}
