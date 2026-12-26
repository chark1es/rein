//! `rein__html_preview` and `rein__html_render`: an agent's own page, checked
//! and then shown in its thread (ADR-270).
//!
//! `html_preview` draws the page in a headless browser on this computer and
//! gives the agent a picture, the content's size and the console.
//! `html_render` keeps the page and puts it in the conversation, interactive,
//! under the tool call. The thread draws it with the frame MCP Apps have
//! (ADR-149): its own opaque origin, a private bridge, and here no network and
//! no tools at all.
//!
//! Neither tool changes the workspace. A page comes from the call itself or
//! from an HTML file inside the thread's own folder, never from an address.

pub mod browser;
pub mod document;
pub mod store;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rein_mcp::apps::APP_MIME_TYPE;
use rein_mcp::provider::{ToolCallContext, ToolError, ToolProvider};
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, Content, ResourceContents, ToolAnnotations, ToolDefinition};
use rein_protocol::{HostId, ThreadId};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mcp_server::{AgentToolSettingsStore, Redactor};
use crate::threads::ThreadManager;
use browser::{CheckRequest, Checked, HeadlessChecker, MAX_HEIGHT, PageChecker};
use document::MAX_HTML_BYTES;
use store::{Limits, PageStore};

/// Every HTML tool.
pub const TOOL_NAMES: &[&str] = &["html_preview", "html_render"];

/// Frame widths a check may ask for.
const WIDTHS: std::ops::RangeInclusive<u32> = 240..=1600;
/// About as wide as a reply on a desktop.
const DEFAULT_WIDTH: u32 = 720;
const MAX_TITLE_CHARS: usize = 120;

/// Where a thread works.
#[async_trait]
pub trait ThreadFolders: Send + Sync {
    /// The thread's folder, if it is on this computer.
    async fn folder(&self, thread: &ThreadId) -> Option<PathBuf>;
}

#[async_trait]
impl ThreadFolders for ThreadManager {
    async fn folder(&self, thread: &ThreadId) -> Option<PathBuf> {
        let meta = self.thread_meta(thread).await?;
        Some(PathBuf::from(meta.workspace_path))
    }
}

/// `rein__html_*` for the sessions of threads on this computer.
pub struct HtmlToolsProvider {
    folders: Arc<dyn ThreadFolders>,
    checker: Arc<dyn PageChecker>,
    pages: Arc<PageStore>,
    settings: Arc<AgentToolSettingsStore>,
    redactor: Arc<Redactor>,
    host: HostId,
}

impl HtmlToolsProvider {
    /// Builds the provider; pages are kept in `data_dir`.
    pub fn new(
        folders: Arc<dyn ThreadFolders>,
        data_dir: &Path,
        settings: Arc<AgentToolSettingsStore>,
        redactor: Arc<Redactor>,
        host: HostId,
    ) -> Self {
        Self {
            folders,
            checker: Arc::new(HeadlessChecker::default()),
            pages: Arc::new(PageStore::new(data_dir, Limits::default())),
            settings,
            redactor,
            host,
        }
    }

    /// Draws previews with `checker` instead of this computer's browser.
    pub fn with_checker(mut self, checker: Arc<dyn PageChecker>) -> Self {
        self.checker = checker;
        self
    }

    /// The calling thread, or why this session may not use the tools.
    fn thread<'a>(&self, scope: &'a McpScope) -> Result<&'a ThreadId, ToolError> {
        if scope.machine != self.host {
            return Err(ToolError::tool(
                "the HTML tools act on the computer the thread runs on, and this is another one",
            ));
        }
        if !self.settings.is_enabled(scope.harness) {
            return Err(ToolError::tool(
                "rein's tools are turned off for this agent",
            ));
        }
        scope.thread_id.as_ref().ok_or_else(|| {
            ToolError::tool("the HTML tools act for a thread, and this session has none")
        })
    }

    /// The page a call names, with every secret value an agent was given
    /// taken out: it is kept outside the transcript, which has a pass of its
    /// own. By value, not by shape: four letters that look like a token's
    /// start are common in an image's base64.
    async fn page(
        &self,
        thread: &ThreadId,
        html: Option<String>,
        path: Option<String>,
    ) -> Result<String, ToolError> {
        let html = match (html, path) {
            (Some(html), None) => html,
            (None, Some(path)) => {
                let folder = self.folders.folder(thread).await.ok_or_else(|| {
                    ToolError::tool("this thread has no folder here; pass the page as `html`")
                })?;
                tokio::task::spawn_blocking(move || read_page(&folder, &path))
                    .await
                    .map_err(|error| ToolError::tool(error.to_string()))?
                    .map_err(ToolError::tool)?
            }
            _ => return Err(ToolError::invalid("pass either `html` or `path`")),
        };
        if html.trim().is_empty() {
            return Err(ToolError::tool("the page is empty"));
        }
        if html.len() > MAX_HTML_BYTES {
            return Err(ToolError::tool(too_large()));
        }
        Ok(self.redactor.redact_delivered(&html).into_owned())
    }

    async fn preview(
        &self,
        thread: &ThreadId,
        arguments: Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: PreviewArgs = parse(arguments)?;
        let width = args.width.unwrap_or(DEFAULT_WIDTH);
        if !WIDTHS.contains(&width) {
            return Err(ToolError::invalid(format!(
                "`width` is {} to {}",
                WIDTHS.start(),
                WIDTHS.end()
            )));
        }
        let dark = match args.appearance.as_deref() {
            None | Some("light") => false,
            Some("dark") => true,
            Some(_) => return Err(ToolError::invalid("`appearance` is light or dark")),
        };
        let html = self.page(thread, args.html, args.path).await?;
        let checked = self
            .checker
            .check(CheckRequest { html, width, dark })
            .await
            .map_err(ToolError::tool)?;
        Ok(preview_result(checked, width, dark))
    }

    async fn render(
        &self,
        thread: &ThreadId,
        arguments: Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: RenderArgs = parse(arguments)?;
        let title = args.title.trim();
        if title.is_empty()
            || title.chars().count() > MAX_TITLE_CHARS
            || title.chars().any(char::is_control)
        {
            return Err(ToolError::invalid(format!(
                "`title` is one line of 1 to {MAX_TITLE_CHARS} characters"
            )));
        }
        let title = self.redactor.redact_delivered(title);
        let html = self.page(thread, args.html, args.path).await?;
        let pages = Arc::clone(&self.pages);
        let uri = tokio::task::spawn_blocking(move || pages.save(&html))
            .await
            .map_err(|error| ToolError::tool(error.to_string()))?
            .map_err(|error| {
                tracing::warn!(%thread, %error, "an HTML page was not saved");
                ToolError::tool("the page could not be saved on this computer")
            })?;
        Ok(CallToolResult {
            content: vec![Content::text(format!(
                "\"{title}\" is in the thread now, interactive, below this call. The person sees it; don't repeat it in your reply."
            ))],
            structured_content: Some(json!({ "title": title })),
            is_error: false,
            // The hub reads which page to show from here and takes it out.
            meta: Some(json!({"ui": {"resourceUri": uri}})),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewArgs {
    html: Option<String>,
    path: Option<String>,
    width: Option<u32>,
    appearance: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderArgs {
    title: String,
    html: Option<String>,
    path: Option<String>,
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments).map_err(|error| ToolError::invalid(error.to_string()))
}

fn too_large() -> String {
    format!(
        "the page is larger than {} KiB; use less data or smaller images",
        MAX_HTML_BYTES / 1024
    )
}

/// Reads the HTML file at `asked` inside `folder`. Links are followed first,
/// so one that leaves the folder is refused.
fn read_page(folder: &Path, asked: &str) -> Result<String, String> {
    let folder = folder
        .canonicalize()
        .map_err(|_| "this thread's folder cannot be read".to_owned())?;
    // Joining an absolute path gives that path.
    let file = folder
        .join(asked)
        .canonicalize()
        .map_err(|_| format!("there is no file {asked:?} in this thread's folder"))?;
    if !file.starts_with(&folder) {
        return Err(
            "`path` is outside this thread's folder; pass the page as `html` instead".into(),
        );
    }
    let is_html = file.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    });
    // Looked at before it is opened: opening a pipe would wait for a writer.
    if !is_html || !file.is_file() {
        return Err("`path` must be an .html or .htm file".into());
    }
    let unreadable = |error: std::io::Error| format!("{asked:?} cannot be read: {error}");
    let mut bytes = Vec::new();
    std::fs::File::open(&file)
        .map_err(unreadable)?
        .take(MAX_HTML_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() > MAX_HTML_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|_| format!("{asked:?} is not UTF-8 text"))
}

/// What the agent hears about a drawn page.
fn preview_result(checked: Checked, width: u32, dark: bool) -> CallToolResult {
    let mut lines = vec![format!(
        "Drawn {width} px wide in {} mode. The content is {} px high.",
        if dark { "dark" } else { "light" },
        checked.content_height
    )];
    if checked.content_height > MAX_HEIGHT {
        lines.push(format!(
            "The thread shows {MAX_HEIGHT} px and scrolls the rest inside the page; the picture stops there too."
        ));
    }
    if checked.follows_frame {
        lines.push(
            "The content grows with its frame, so its height never settles: use fixed heights instead of vh units or height: 100%.".into(),
        );
    }
    if checked.content_width > width {
        lines.push(format!(
            "The content is {} px wide and overflows sideways.",
            checked.content_width
        ));
    }
    if checked.still_loading {
        lines.push("The page had not finished loading when it was drawn.".into());
    }
    if checked.image.is_none() {
        lines.push("The picture is too large to send; try a simpler or narrower page.".into());
    }
    if checked.console.is_empty() {
        lines.push("The console is empty.".into());
    } else {
        lines.push("Console:".into());
        lines.extend(checked.console.iter().map(|entry| match entry.line {
            Some(line) => format!("- {} (line {line}): {}", entry.level, entry.text),
            None => format!("- {}: {}", entry.level, entry.text),
        }));
        if checked.console_dropped > 0 {
            lines.push(format!("- and {} more", checked.console_dropped));
        }
    }
    let structured = json!({
        "width": width,
        "content_height": checked.content_height,
        "content_width": checked.content_width,
        "image_height": checked.shown_height,
        "console_lines": checked.console.len() + checked.console_dropped,
    });
    let mut content = vec![Content::text(lines.join("\n"))];
    if let Some(image) = checked.image {
        content.push(Content::Image {
            data: STANDARD.encode(image),
            mime_type: checked.image_type,
        });
    }
    CallToolResult {
        content,
        structured_content: Some(structured),
        is_error: false,
        meta: None,
    }
}

fn definition(name: &str, description: &str, schema: Value) -> ToolDefinition {
    let mut tool = ToolDefinition::new(name, Some(description.into()), schema);
    // Neither changes the workspace, so a read-only (plan) mode has them too.
    tool.annotations = Some(ToolAnnotations {
        read_only_hint: Some(true),
        destructive_hint: Some(false),
        open_world_hint: Some(false),
        ..ToolAnnotations::default()
    });
    tool
}

fn definitions() -> Vec<ToolDefinition> {
    let html = json!({"type": "string", "minLength": 1, "maxLength": MAX_HTML_BYTES, "description": "The whole page. Pass this or `path`."});
    let path = json!({"type": "string", "minLength": 1, "maxLength": 4096, "description": "An .html file in this thread's folder, relative to it or absolute."});
    vec![
        definition(
            "html_preview",
            "Check a page before html_render: draws it as the thread would and returns a picture, the content's size in pixels and the console. The page must carry everything itself: inline <style> and <script>, images and fonts as data: URIs. It has no network, so anything it loads from an address fails, and relative paths do not load. Nothing is shown to the person.",
            json!({
                "type": "object",
                "properties": {
                    "html": html,
                    "path": path,
                    "width": {"type": "integer", "minimum": WIDTHS.start(), "maximum": WIDTHS.end(), "default": DEFAULT_WIDTH, "description": "Frame width in CSS pixels. About 360 is a phone."},
                    "appearance": {"type": "string", "enum": ["light", "dark"], "default": "light"}
                },
                "additionalProperties": false
            }),
        ),
        definition(
            "html_render",
            "Show a finished page in this thread, interactive: a chart, diagram, mockup or small tool. Check it with html_preview first. The page must carry everything itself (inline <style> and <script>, data: URIs) and has no network, storage or access to rein. It sits on the thread's background at the reply's width (about 720 px, 360 on phones): use fluid widths, no page background or outer border, and fixed chart heights; its frame follows the content's height up to 2000 px, so no vh units. For colours that follow the person's theme use var(--color-text-primary), --color-text-secondary, --color-background-primary, --color-background-secondary, --color-border-primary and --color-accent. A link to an http or https address asks the person before it opens.",
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "minLength": 1, "maxLength": MAX_TITLE_CHARS, "description": "What the page is, in a few words."},
                    "html": html,
                    "path": path
                },
                "required": ["title"],
                "additionalProperties": false
            }),
        ),
    ]
}

#[async_trait]
impl ToolProvider for HtmlToolsProvider {
    fn namespace(&self) -> &str {
        rein_mcp::HUB_SERVER_NAME
    }

    async fn list_tools(&self, scope: &McpScope) -> Vec<ToolDefinition> {
        match self.thread(scope) {
            Ok(_) => definitions(),
            Err(_) => Vec::new(),
        }
    }

    async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        context: &ToolCallContext,
    ) -> Result<CallToolResult, ToolError> {
        let thread = self.thread(&context.scope)?;
        let call = async {
            match tool {
                "html_preview" => self.preview(thread, arguments).await,
                "html_render" => self.render(thread, arguments).await,
                _ => Err(ToolError::protocol(
                    rein_mcp::jsonrpc::METHOD_NOT_FOUND,
                    format!("rein has no tool named `{tool}`"),
                )),
            }
        };
        tokio::select! {
            result = call => result,
            () = context.cancel.cancelled() => Err(ToolError::cancelled()),
        }
    }

    /// The document of a page [`HtmlToolsProvider::render`] kept. Its name is
    /// random, and only the transcript that shows it has it.
    async fn read_resource(
        &self,
        uri: &str,
        scope: &McpScope,
    ) -> Result<Vec<ResourceContents>, ToolError> {
        let missing = || ToolError::invalid("there is no such page");
        // Not `thread()`: turning an agent's tools off keeps what it showed.
        if scope.machine != self.host || scope.thread_id.is_none() {
            return Err(missing());
        }
        let (pages, name) = (Arc::clone(&self.pages), uri.to_owned());
        let html = tokio::task::spawn_blocking(move || pages.read(&name))
            .await
            .map_err(|error| ToolError::tool(error.to_string()))?
            .map_err(|error| ToolError::tool(format!("the page cannot be read: {error}")))?
            .ok_or_else(missing)?;
        // No `_meta.ui`: a page declares no origins and no device features.
        Ok(vec![ResourceContents {
            uri: uri.to_owned(),
            mime_type: Some(APP_MIME_TYPE.to_owned()),
            text: Some(document::compose(&html)),
            blob: None,
            meta: None,
        }])
    }
}

#[cfg(test)]
mod tests;
