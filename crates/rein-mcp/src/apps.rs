//! MCP Apps (ADR-149): tools that render a `ui://` view inline in a thread.
//!
//! The MCP Apps extension (`io.modelcontextprotocol/ui`, revision
//! 2026-01-26) lets a tool declare `_meta.ui.resourceUri`. A host that renders
//! apps reads that resource (`text/html;profile=mcp-app`) and draws it in a
//! sandboxed frame, handing it the call's arguments and result over a
//! `postMessage` bridge.
//!
//! rein's hub sits between every harness and every server, so it sees both
//! halves: the tool definitions (with `_meta`) and each call's result. This
//! module holds the pure parts of that: reading `_meta.ui`, keeping the
//! declared origins to well-formed ones, remembering a thread's recent app
//! calls until the harness reports them, and cutting a document into parts
//! that each fit one transport frame.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::{McpAppCsp, McpAppPermissions, ThreadId};
use serde_json::Value;

use crate::types::{CallToolResult, ToolDefinition};

/// The MIME type of an app document.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// The scheme every app resource uses.
pub const APP_SCHEME: &str = "ui://";
/// Longest resource URI the hub accepts.
pub const MAX_RESOURCE_URI: usize = 4096;
/// Largest app document the hub serves (bundled single-file apps are big).
pub const MAX_APP_HTML_BYTES: usize = 5 * 1024 * 1024;
/// Largest serialized result kept with a tool call in the transcript.
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
/// Largest serialized arguments kept with a tool call in the transcript.
pub const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
/// The JSON-escaped size of one document part. With the response envelope it
/// stays inside the secure transport's 512 KiB frame.
pub const PART_BUDGET: usize = 384 * 1024;
/// Largest serialized result an app's own tool call or resource read returns
/// to the client, for the same frame.
pub const MAX_APP_REPLY_BYTES: usize = 384 * 1024;
/// Most parts one document may come in (5 MiB at the smallest part size).
pub const MAX_DOCUMENT_PARTS: usize = 64;
/// The tunnel method a computer uses to read a shared server's app document
/// from its owner a part at a time (ADR-149).
pub const PEER_DOCUMENT_METHOD: &str = "rein/readAppDocument";
/// The parameter an app's request to a shared server carries across the
/// peer link: the upstream revision the app was shown by (ADR-149). The
/// owner refuses the request with [`APP_GONE_CODE`] unless it still runs
/// that revision; an owner from before it ignores the parameter.
pub const PEER_REVISION_PARAM: &str = "reinRevision";
/// The JSON-RPC error code of "this app's upstream is gone" (ADR-149): the
/// server was given another endpoint, removed or replaced since the app was
/// shown. Used by the computer that runs it and across the peer link.
pub const APP_GONE_CODE: i64 = -32051;

/// The refusal of a request whose upstream revision is not the one running.
pub fn app_gone_error(server: &str) -> crate::jsonrpc::RpcErrorObject {
    crate::jsonrpc::RpcErrorObject::new(
        APP_GONE_CODE,
        format!("\"{server}\" is no longer the server that showed this app"),
    )
}
/// The MCP Apps extension a host advertises in its client capabilities.
pub const EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// The `server_id` of a page one of rein's own tools showed (ADR-277). A
/// server's identity always carries a `#revision`, so this is never one: a
/// page has no server, and every request that needs one refuses it.
pub const BUILT_IN_ID: &str = "rein";

/// Whether `uri` names an app resource (`ui://` and bounded).
pub fn is_app_resource_uri(uri: &str) -> bool {
    uri.starts_with(APP_SCHEME) && uri.len() > APP_SCHEME.len() && uri.len() <= MAX_RESOURCE_URI
}

const MAX_DOMAINS: usize = 32;
const MAX_DOMAIN_LENGTH: usize = 256;

/// The `ui://` resource a tool declares, if it declares one.
///
/// Reads `_meta.ui.resourceUri`, and the flat `_meta["ui/resourceUri"]` that
/// early drafts used.
pub fn tool_resource_uri(meta: Option<&Value>) -> Option<String> {
    let meta = meta?.as_object()?;
    let uri = meta
        .get("ui")
        .and_then(|ui| ui.get("resourceUri"))
        .or_else(|| meta.get("ui/resourceUri"))?
        .as_str()?;
    is_app_resource_uri(uri).then(|| uri.to_owned())
}

/// Takes the page a built-in tool's result shows out of its `_meta`
/// (ADR-277). A tool of a server declares its view in its definition; rein's
/// `html_render` makes one per call, and names it in the result. The harness
/// has no use for the name, so it goes no further.
pub fn take_result_page(result: &mut CallToolResult) -> Option<String> {
    let uri = tool_resource_uri(result.meta.as_ref())?;
    if let Some(meta) = result.meta.as_mut().and_then(Value::as_object_mut) {
        meta.remove("ui");
        meta.remove("ui/resourceUri");
        if meta.is_empty() {
            result.meta = None;
        }
    }
    Some(uri)
}

fn visibility(meta: Option<&Value>) -> Option<Vec<&str>> {
    let list = meta?.get("ui")?.get("visibility")?.as_array()?;
    Some(list.iter().filter_map(Value::as_str).collect())
}

/// Whether an app may call the tool. A tool without a visibility list is
/// visible to both the model and apps.
pub fn callable_by_app(definition: &ToolDefinition) -> bool {
    visibility(definition.meta.as_ref()).is_none_or(|list| list.contains(&"app"))
}

/// Whether the model may see and call the tool. A tool marked app-only
/// (`visibility: ["app"]`) is left out of a harness's `tools/list`.
pub fn visible_to_model(definition: &ToolDefinition) -> bool {
    visibility(definition.meta.as_ref()).is_none_or(|list| list.contains(&"model"))
}

/// `true` for a scheme-qualified origin with an optional leading `*.`
/// subdomain wildcard and port, and nothing else: no path, no quotes, no
/// keyword such as `'unsafe-eval'` that would widen the policy.
fn is_origin(value: &str) -> bool {
    if value.len() > MAX_DOMAIN_LENGTH {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "https" | "http" | "wss" | "ws"
    ) {
        return false;
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.chars().all(|ch| ch.is_ascii_digit()))
    {
        return false;
    }
    let host = host.strip_prefix("*.").unwrap_or(host);
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        })
}

fn domains(value: Option<&Value>) -> Vec<String> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    list.iter()
        .filter_map(Value::as_str)
        .filter(|domain| is_origin(domain))
        .filter(|domain| seen.insert(domain.to_ascii_lowercase()))
        .take(MAX_DOMAINS)
        .map(str::to_owned)
        .collect()
}

/// The origins a document declares in `_meta.ui.csp`, malformed ones dropped.
pub fn parse_csp(meta: Option<&Value>) -> McpAppCsp {
    let csp = meta
        .and_then(|meta| meta.get("ui"))
        .and_then(|ui| ui.get("csp"));
    McpAppCsp {
        connect_domains: domains(csp.and_then(|csp| csp.get("connectDomains"))),
        resource_domains: domains(csp.and_then(|csp| csp.get("resourceDomains"))),
        frame_domains: domains(csp.and_then(|csp| csp.get("frameDomains"))),
        base_uri_domains: domains(csp.and_then(|csp| csp.get("baseUriDomains"))),
    }
}

/// The device features a document asks for in `_meta.ui.permissions`.
pub fn parse_permissions(meta: Option<&Value>) -> McpAppPermissions {
    let permissions = meta
        .and_then(|meta| meta.get("ui"))
        .and_then(|ui| ui.get("permissions"));
    let asked = |key: &str| {
        permissions
            .and_then(|permissions| permissions.get(key))
            .is_some_and(|value| value.is_object() || value.as_bool() == Some(true))
    };
    McpAppPermissions {
        camera: asked("camera"),
        microphone: asked("microphone"),
        geolocation: asked("geolocation"),
        clipboard_write: asked("clipboardWrite"),
    }
}

/// Whether a document asked to be drawn with a border.
pub fn prefers_border(meta: Option<&Value>) -> Option<bool> {
    meta?.get("ui")?.get("prefersBorder")?.as_bool()
}

/// Whether a resource's MIME type is an app document:
/// `text/html;profile=mcp-app`, with an optional charset. Plain `text/html`
/// is not an app, so a server that answers with some other page never runs
/// it with the app's data and bridge.
pub fn is_app_mime(mime: Option<&str>) -> bool {
    let Some(mime) = mime else {
        return false;
    };
    let mut parts = mime.split(';').map(str::trim);
    if !parts
        .next()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("text/html"))
    {
        return false;
    }
    let mut profile = false;
    for parameter in parts {
        if parameter.eq_ignore_ascii_case("profile=mcp-app")
            || parameter.eq_ignore_ascii_case("profile=\"mcp-app\"")
        {
            profile = true;
        } else if !(parameter.is_empty() || parameter.to_ascii_lowercase().starts_with("charset="))
        {
            return false;
        }
    }
    profile
}

/// The bytes one character takes once serialized as a JSON string.
fn escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        ch if (ch as u32) < 0x20 => 6,
        // serde_json escapes neither `<` nor non-ASCII.
        ch => ch.len_utf8(),
    }
}

/// The part of `html` that starts at `offset` and fits `budget` bytes once
/// JSON-escaped, and where the next part starts (`None` after the last).
///
/// `offset` must be a character boundary the previous part returned; any
/// other offset is refused, so a client cannot read half a character.
pub fn document_part(html: &str, offset: usize, budget: usize) -> Option<(&str, Option<usize>)> {
    if offset > html.len() || !html.is_char_boundary(offset) {
        return None;
    }
    let rest = &html[offset..];
    let mut used = 0;
    let mut end = rest.len();
    for (index, ch) in rest.char_indices() {
        let size = escaped_len(ch);
        if used + size > budget {
            end = index;
            break;
        }
        used += size;
    }
    // A budget too small for even one character would never progress.
    if end == 0 && !rest.is_empty() {
        end = rest.chars().next().map_or(0, char::len_utf8);
    }
    let next = offset + end;
    Some((&rest[..end], (next < html.len()).then_some(next)))
}

/// A short, stable name for one version of a document.
pub fn document_digest(html: &str) -> String {
    blake3::hash(html.as_bytes()).to_hex()[..32].to_owned()
}

/// Bounds a value kept in the transcript: a value whose JSON is larger than
/// `limit` is replaced, never cut mid-structure.
fn bounded(value: Value, limit: usize) -> Value {
    match serde_json::to_vec(&value) {
        Ok(bytes) if bytes.len() <= limit => value,
        _ => Value::Object(Default::default()),
    }
}

/// The result an app gets as `ui/notifications/tool-result`, bounded so the
/// transcript stays small: an oversized result keeps its structured content
/// when that fits, and text cut to the limit otherwise.
pub fn bounded_result(result: &CallToolResult) -> Value {
    let full = serde_json::to_value(result).unwrap_or(Value::Null);
    if serde_json::to_vec(&full).is_ok_and(|bytes| bytes.len() <= MAX_RESULT_BYTES) {
        return full;
    }
    let mut trimmed = result.clone();
    if trimmed
        .structured_content
        .as_ref()
        .and_then(|value| serde_json::to_vec(value).ok())
        .is_some_and(|bytes| bytes.len() > MAX_RESULT_BYTES / 2)
    {
        trimmed.structured_content = None;
    }
    trimmed.cap_output(MAX_RESULT_BYTES / 2);
    bounded(
        serde_json::to_value(trimmed).unwrap_or(Value::Null),
        MAX_RESULT_BYTES,
    )
}

/// The arguments kept with an app call, bounded the same way.
pub fn bounded_arguments(arguments: &Value) -> Value {
    bounded(arguments.clone(), MAX_ARGUMENT_BYTES)
}

/// Names a call's arguments whole, however large they are.
pub fn input_digest(arguments: &Value) -> String {
    blake3::hash(arguments.to_string().as_bytes())
        .to_hex()
        .to_string()
}

/// One app tool call the hub ran for a harness, waiting for the harness to
/// report the same call so the daemon can attach the app to it.
#[derive(Clone, Debug, PartialEq)]
pub struct AppCall {
    /// Server namespace.
    pub server: String,
    /// The server's identity when the call ran (see `McpAppRef::server_id`).
    pub server_id: String,
    /// Unqualified tool name.
    pub tool: String,
    /// The name the model saw (`server__tool`).
    pub qualified: String,
    /// The declared `ui://` resource.
    pub resource_uri: String,
    /// The call's arguments, bounded.
    pub arguments: Value,
    /// The call's result, bounded.
    pub result: Value,
    /// [`input_digest`] of the arguments before they were bounded.
    pub input: String,
}

impl AppCall {
    /// The transcript reference for this call.
    pub fn to_ref(&self) -> rein_protocol::McpAppRef {
        rein_protocol::McpAppRef {
            server: self.server.clone(),
            server_id: Some(self.server_id.clone()),
            tool: self.tool.clone(),
            resource_uri: self.resource_uri.clone(),
            arguments: self.arguments.clone(),
            result: self.result.clone(),
        }
    }
}

/// Keeps the characters harnesses keep in tool names (Claude Code replaces
/// the rest with `_`), so names compare the way the harness reports them.
fn tool_name_part(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Whether a harness's name for a tool call is the hub tool `qualified`.
///
/// Claude Code and Codex report `mcp__rein__<qualified>`, OpenCode
/// `rein_<qualified>`; a harness may also report the bare name.
pub fn harness_name_matches(reported: &str, qualified: &str) -> bool {
    let reported = tool_name_part(reported);
    let qualified = tool_name_part(qualified);
    reported == qualified
        || reported
            .strip_suffix(&qualified)
            .is_some_and(|prefix| prefix.ends_with('_') || prefix.ends_with('.'))
}

const MAX_CALLS_PER_THREAD: usize = 16;
const MAX_THREADS: usize = 256;
const CALL_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct CallLog {
    threads: HashMap<ThreadId, VecDeque<(Instant, AppCall)>>,
    order: VecDeque<ThreadId>,
}

/// A thread's recent app calls, bounded by count, thread and age.
///
/// The hub records a call when it returns; the daemon takes it when the
/// harness reports the finished call. One that is never reported (a harness
/// that does not report MCP calls) ages out.
#[derive(Default)]
pub struct AppCallLog(Mutex<CallLog>);

impl AppCallLog {
    /// Remembers one call for `thread`.
    pub fn record(&self, thread: &ThreadId, call: AppCall) {
        let mut log = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if !log.threads.contains_key(thread) {
            while log.order.len() >= MAX_THREADS {
                let Some(oldest) = log.order.pop_front() else {
                    break;
                };
                log.threads.remove(&oldest);
            }
            log.order.push_back(thread.clone());
        }
        let calls = log.threads.entry(thread.clone()).or_default();
        calls.retain(|(at, _)| now.duration_since(*at) < CALL_TTL);
        while calls.len() >= MAX_CALLS_PER_THREAD {
            calls.pop_front();
        }
        calls.push_back((now, call));
    }

    /// Takes the oldest call of `thread` the harness reported as `name` with
    /// `input` (when the harness reported its arguments).
    ///
    /// A call with exactly that input comes first: arguments too large to
    /// keep would otherwise match any of the tool's calls, and two running at
    /// once would swap their apps.
    pub fn take(&self, thread: &ThreadId, name: &str, input: Option<&Value>) -> Option<AppCall> {
        let mut log = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let calls = log.threads.get_mut(thread)?;
        calls.retain(|(at, _)| now.duration_since(*at) < CALL_TTL);
        let digest = input.map(input_digest);
        let exact = calls.iter().position(|(_, call)| {
            digest.as_deref() == Some(call.input.as_str())
                && harness_name_matches(name, &call.qualified)
        });
        let position = exact.or_else(|| {
            calls.iter().position(|(_, call)| {
                harness_name_matches(name, &call.qualified)
                    && input.is_none_or(|input| {
                        input == &call.arguments
                            || call
                                .arguments
                                .as_object()
                                .is_some_and(|args| args.is_empty())
                    })
            })
        })?;
        calls.remove(position).map(|(_, call)| call)
    }
}

/// One fetched app document, kept briefly so its parts come from the same
/// version.
#[derive(Clone, Debug)]
pub struct CachedDocument {
    /// The HTML.
    pub html: Arc<str>,
    /// [`document_digest`] of it.
    pub digest: String,
    /// What it declares.
    pub csp: McpAppCsp,
    /// The features it asks for.
    pub permissions: McpAppPermissions,
    /// Its border preference.
    pub prefers_border: Option<bool>,
}

impl CachedDocument {
    /// A document checked against the size limit, with its digest.
    pub fn new(
        html: String,
        csp: McpAppCsp,
        permissions: McpAppPermissions,
        prefers_border: Option<bool>,
    ) -> Result<Self, String> {
        if html.len() > MAX_APP_HTML_BYTES {
            return Err(format!(
                "the app is larger than {} MiB",
                MAX_APP_HTML_BYTES / 1_048_576
            ));
        }
        Ok(Self {
            digest: document_digest(&html),
            html: html.into(),
            csp,
            permissions,
            prefers_border,
        })
    }
}

const DOCUMENT_TTL: Duration = Duration::from_secs(120);
const MAX_DOCUMENTS: usize = 8;

/// Recently fetched documents by server identity and resource.
#[derive(Default)]
pub struct DocumentCache(Mutex<VecDeque<(Instant, String, String, CachedDocument)>>);

impl DocumentCache {
    /// The cached document for `server` and `uri`, while fresh.
    pub fn get(&self, server: &str, uri: &str) -> Option<CachedDocument> {
        let mut entries = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        entries.retain(|(at, ..)| now.duration_since(*at) < DOCUMENT_TTL);
        entries
            .iter()
            .find(|(_, cached_server, cached_uri, _)| cached_server == server && cached_uri == uri)
            .map(|(.., document)| document.clone())
    }

    /// Stores a freshly fetched document.
    pub fn put(&self, server: &str, uri: &str, document: CachedDocument) {
        let mut entries = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|(_, cached_server, cached_uri, _)| {
            !(cached_server == server && cached_uri == uri)
        });
        while entries.len() >= MAX_DOCUMENTS {
            entries.pop_front();
        }
        entries.push_back((Instant::now(), server.to_owned(), uri.to_owned(), document));
    }

    /// Forgets every document of `server` (its apps were turned off or it was
    /// removed).
    pub fn forget_server(&self, server: &str) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(_, cached_server, ..)| cached_server != server);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(meta: Value) -> ToolDefinition {
        let mut definition = ToolDefinition::new("show", None, json!({"type": "object"}));
        definition.meta = Some(meta);
        definition
    }

    #[test]
    fn resource_uri_reads_the_nested_and_the_flat_key() {
        assert_eq!(
            tool_resource_uri(Some(&json!({"ui": {"resourceUri": "ui://chart/app.html"}}))),
            Some("ui://chart/app.html".to_owned())
        );
        assert_eq!(
            tool_resource_uri(Some(&json!({"ui/resourceUri": "ui://chart/app.html"}))),
            Some("ui://chart/app.html".to_owned())
        );
        assert_eq!(
            tool_resource_uri(Some(&json!({"ui": {"resourceUri": "https://x"}}))),
            None
        );
        assert_eq!(
            tool_resource_uri(Some(&json!({"ui": {"resourceUri": "ui://"}}))),
            None
        );
        let long = format!("ui://{}", "a".repeat(MAX_RESOURCE_URI));
        assert_eq!(
            tool_resource_uri(Some(&json!({"ui": {"resourceUri": long}}))),
            None
        );
        assert_eq!(tool_resource_uri(None), None);
    }

    #[test]
    fn visibility_splits_model_and_app_tools() {
        let both = ToolDefinition::new("t", None, json!({}));
        assert!(callable_by_app(&both) && visible_to_model(&both));
        let app_only = tool(json!({"ui": {"visibility": ["app"]}}));
        assert!(callable_by_app(&app_only) && !visible_to_model(&app_only));
        let model_only = tool(json!({"ui": {"visibility": ["model"]}}));
        assert!(!callable_by_app(&model_only) && visible_to_model(&model_only));
    }

    #[test]
    fn csp_keeps_only_well_formed_origins() {
        let csp = parse_csp(Some(&json!({"ui": {"csp": {
            "connectDomains": [
                "https://api.example.com",
                "wss://*.example.com:8443",
                "https://api.example.com",
                "'unsafe-eval'",
                "https://evil.com 'unsafe-inline'",
                "https://example.com/path",
                "javascript://x",
                "*",
                42
            ],
            "resourceDomains": ["https://cdn.jsdelivr.net"],
        }}})));
        assert_eq!(
            csp.connect_domains,
            vec!["https://api.example.com", "wss://*.example.com:8443"]
        );
        assert_eq!(csp.resource_domains, vec!["https://cdn.jsdelivr.net"]);
        assert!(csp.frame_domains.is_empty() && csp.base_uri_domains.is_empty());
        assert_eq!(parse_csp(None), McpAppCsp::default());
    }

    #[test]
    fn permissions_and_mime_follow_the_spec() {
        let permissions = parse_permissions(Some(&json!({"ui": {"permissions": {
            "camera": {}, "clipboardWrite": {}, "microphone": "yes"
        }}})));
        assert!(permissions.camera && permissions.clipboard_write);
        assert!(!permissions.microphone && !permissions.geolocation);
        assert!(is_app_mime(Some("text/html;profile=mcp-app")));
        assert!(is_app_mime(Some(
            "text/html; profile=mcp-app; charset=utf-8"
        )));
        assert!(!is_app_mime(Some("text/html")), "plain HTML is not an app");
        assert!(!is_app_mime(Some("text/html; charset=utf-8")));
        assert!(!is_app_mime(Some("text/plain")));
        assert!(!is_app_mime(Some("text/html;profile=other")));
        assert!(!is_app_mime(None));
    }

    #[test]
    fn parts_fit_the_budget_once_escaped_and_cover_the_document() {
        let html = format!("<p>\"é\"</p>\n{}\u{1}end", "x".repeat(50));
        let mut offset = 0;
        let mut joined = String::new();
        loop {
            let (part, next) = document_part(&html, offset, 16).unwrap();
            let escaped = serde_json::to_string(part).unwrap();
            assert!(escaped.len() - 2 <= 16, "{escaped}");
            joined.push_str(part);
            match next {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert_eq!(joined, html);
        // Not a character boundary: refused.
        assert!(document_part("é", 1, 16).is_none());
        assert!(document_part("abc", 4, 16).is_none());
        assert_eq!(document_part("", 0, 16), Some(("", None)));
    }

    #[test]
    fn harness_names_match_the_hub_name() {
        assert!(harness_name_matches(
            "mcp__rein__chart__show",
            "chart__show"
        ));
        assert!(harness_name_matches("rein_chart__show", "chart__show"));
        assert!(harness_name_matches("chart__show", "chart__show"));
        assert!(harness_name_matches(
            "mcp__rein__my_srv__get_x",
            "my.srv__get.x"
        ));
        assert!(!harness_name_matches(
            "mcp__rein__otherchart__show",
            "chart__show"
        ));
        assert!(!harness_name_matches(
            "mcp__rein__chart__show_2",
            "chart__show"
        ));
    }

    #[test]
    fn the_log_hands_each_call_out_once_by_name_and_arguments() {
        let log = AppCallLog::default();
        let thread = ThreadId::new("thr_1");
        let call = |args: Value| AppCall {
            server: "chart".into(),
            server_id: "srv_chart".into(),
            tool: "show".into(),
            qualified: "chart__show".into(),
            resource_uri: "ui://chart/app.html".into(),
            input: input_digest(&args),
            arguments: args,
            result: json!({"content": []}),
        };
        log.record(&thread, call(json!({"n": 1})));
        log.record(&thread, call(json!({"n": 2})));
        assert!(
            log.take(&ThreadId::new("thr_2"), "mcp__rein__chart__show", None)
                .is_none()
        );
        let second = log
            .take(&thread, "mcp__rein__chart__show", Some(&json!({"n": 2})))
            .unwrap();
        assert_eq!(second.arguments, json!({"n": 2}));
        assert!(
            log.take(&thread, "mcp__rein__chart__show", Some(&json!({"n": 2})))
                .is_none()
        );
        assert!(log.take(&thread, "mcp__rein__other__show", None).is_none());
        assert_eq!(
            log.take(&thread, "mcp__rein__chart__show", None)
                .unwrap()
                .arguments,
            json!({"n": 1})
        );
    }

    #[test]
    fn calls_with_arguments_too_large_to_keep_do_not_swap() {
        let log = AppCallLog::default();
        let thread = ThreadId::new("thr_1");
        let input = |name: &str| json!({"html": name.repeat(MAX_ARGUMENT_BYTES)});
        for name in ["a", "b"] {
            log.record(
                &thread,
                AppCall {
                    server: "rein".into(),
                    server_id: BUILT_IN_ID.into(),
                    tool: "html_render".into(),
                    qualified: "rein__html_render".into(),
                    resource_uri: format!("ui://rein/html/{name}"),
                    arguments: bounded_arguments(&input(name)),
                    result: json!({}),
                    input: input_digest(&input(name)),
                },
            );
        }
        // The second call finished first.
        for name in ["b", "a"] {
            let call = log
                .take(&thread, "mcp__rein__html_render", Some(&input(name)))
                .unwrap();
            assert_eq!(call.resource_uri, format!("ui://rein/html/{name}"));
        }
    }

    #[test]
    fn a_results_page_is_taken_out_of_what_the_harness_gets() {
        let mut result = CallToolResult::text("shown");
        assert_eq!(take_result_page(&mut result), None);
        result.meta = Some(json!({"ui": {"resourceUri": "ui://rein/html/1"}}));
        assert_eq!(
            take_result_page(&mut result).as_deref(),
            Some("ui://rein/html/1")
        );
        assert_eq!(result.meta, None);
        // Not a page: left as it is.
        result.meta = Some(json!({"ui": {"resourceUri": "https://x"}, "a": 1}));
        assert_eq!(take_result_page(&mut result), None);
        assert!(result.meta.is_some());
    }

    #[test]
    fn oversized_results_are_bounded_not_dropped() {
        let big = CallToolResult::text("y".repeat(MAX_RESULT_BYTES * 2));
        let bounded = bounded_result(&big);
        let size = serde_json::to_vec(&bounded).unwrap().len();
        assert!(size <= MAX_RESULT_BYTES, "{size}");
        assert!(
            bounded["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("yyy")
        );
        let small = CallToolResult::text("ok");
        assert_eq!(bounded_result(&small)["content"][0]["text"], "ok");
        assert_eq!(
            bounded_arguments(&json!({"big": "z".repeat(MAX_ARGUMENT_BYTES)})),
            json!({})
        );
    }
}
