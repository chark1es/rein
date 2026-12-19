//! Preview documents on their own origin.
//!
//! A `srcdoc` frame inherits the window's CSP, and the shell's policy is
//! `script-src 'self'`: page scripts and the link bridge would never run in a
//! packaged build. The UI therefore hands the prepared HTML to the shell, gets
//! back a URL on the `rein-preview` scheme, and the shell serves the document
//! from memory with its own CSP header. The iframe keeps
//! `sandbox="allow-scripts"` without `allow-same-origin`, so the page still has
//! an opaque origin and cannot read the app.
//!
//! Entries are one-shot in spirit: the preview releases a URL when it closes
//! or reloads, and the store keeps only a few documents in case a release is
//! missed.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use serde::Serialize;
use tauri::http::{Response, StatusCode, header};

/// The URI scheme both shells register.
pub const PREVIEW_SCHEME: &str = "rein-preview";

/// The policy the document is served with. The page may run scripts and load
/// images, styles, scripts and fonts over `https:`; nothing talks to rein.
///
/// It opens with a CSP `sandbox` matching the frame's `sandbox` attribute
/// (`PREVIEW_SANDBOX` in the UI), so the document has an opaque origin however
/// it is opened. The shell counts this scheme as a local origin that may call
/// app commands, and only the iframe attribute kept agent-written HTML from
/// them; with the sandbox in the response, a frame that lost its attribute or
/// a top-level load still cannot reach the app (t3code #42999).
///
/// This header is also why page scripts work on Android at all: the document's
/// own `<meta>` policy is enough on its own, but Android WebViews without
/// `DOCUMENT_START_SCRIPT` make Wry inject the shell's initialization scripts
/// into this HTML and prepend their hashes to `script-src`, and a CSP with
/// hashes ignores `'unsafe-inline'`. A hash in that header cannot come from
/// here, so `preview_capabilities` reports the WebView's support before a
/// frame is created (see `docs/ux.md`).
const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src data: https:; media-src data: https:; object-src data:; style-src 'unsafe-inline' https:; script-src 'unsafe-inline' https:; font-src data: https:; connect-src https:";

/// The header policy for an MCP App's document (ADR-149).
///
/// A page's policies intersect, so this header only has to be wide enough for
/// anything the app's own `<meta>` policy may allow; that policy, the trusted
/// first element of the document the UI builds, allows only the origins the
/// app declared (`connectDomains` over `wss:`/`http:` too, `frameDomains`,
/// `blob:` images and media) and stays in control. `'self'` (the preview
/// origin) is never allowed, and forms post nowhere. Like the preview policy
/// it opens with a CSP `sandbox` matching the frame's (`APP_SANDBOX`).
const MCP_APP_CSP: &str = "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'unsafe-inline' https: http:; style-src 'unsafe-inline' https: http:; img-src data: blob: https: http:; font-src data: https: http:; media-src data: blob: https: http:; connect-src https: http: wss: ws:; frame-src blob: https: http:; object-src 'none'; base-uri https: http:; form-action 'none'";

/// Which policy a prepared document is served with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocumentKind {
    /// An HTML preview the agent wrote: the narrow preview policy.
    Preview,
    /// An MCP App, whose document carries its own declared policy.
    McpApp,
}

impl DocumentKind {
    fn parse(kind: Option<&str>) -> Result<Self, String> {
        match kind {
            None | Some("preview") => Ok(Self::Preview),
            Some("mcp-app") => Ok(Self::McpApp),
            Some(other) => Err(format!("unknown preview kind \"{other}\"")),
        }
    }

    fn policy(self) -> &'static str {
        match self {
            Self::Preview => PREVIEW_CSP,
            Self::McpApp => MCP_APP_CSP,
        }
    }
}

/// Largest prepared document the shell stores, in bytes. The UI caps the
/// embedded workspace at 10 MB; base64 expansion and markup need headroom.
const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

/// Documents kept at once, so a missed release cannot grow memory without
/// bound. A new preview evicts the oldest.
const MAX_DOCUMENTS: usize = 4;

#[derive(Default)]
struct Documents {
    entries: HashMap<String, (DocumentKind, String)>,
    order: VecDeque<String>,
}

/// The in-memory map of prepared documents, keyed by a random token.
#[derive(Default)]
pub struct PreviewStore(Mutex<Documents>);

/// What the UI needs to frame one prepared document.
#[derive(Debug, Serialize)]
pub struct PreparedPreview {
    /// The URL to put in the iframe's `src`.
    ///
    /// The document already carries the bridge's own token; the shell does not
    /// mint a second one for the frame.
    pub url: String,
}

impl PreviewStore {
    fn insert(&self, html: String, kind: DocumentKind) -> Result<PreparedPreview, String> {
        if html.len() > MAX_DOCUMENT_BYTES {
            return Err(format!(
                "the prepared preview is larger than {} MiB",
                MAX_DOCUMENT_BYTES / 1_048_576
            ));
        }
        let token = new_token()?;
        let mut documents = self
            .0
            .lock()
            .map_err(|_| "the preview store is unavailable".to_owned())?;
        while documents.order.len() >= MAX_DOCUMENTS {
            let Some(oldest) = documents.order.pop_front() else {
                break;
            };
            documents.entries.remove(&oldest);
        }
        documents.entries.insert(token.clone(), (kind, html));
        documents.order.push_back(token.clone());
        Ok(PreparedPreview {
            url: preview_url(&token),
        })
    }

    fn remove(&self, token: &str) {
        if let Ok(mut documents) = self.0.lock() {
            documents.entries.remove(token);
            documents.order.retain(|entry| entry != token);
        }
    }

    fn get(&self, token: &str) -> Option<(DocumentKind, String)> {
        self.0
            .lock()
            .ok()
            .and_then(|documents| documents.entries.get(token).cloned())
    }
}

/// The URL form the current platform's WebView uses for the scheme.
///
/// macOS, iOS and Linux serve `<scheme>://localhost/<path>`; Windows and
/// Android serve `http://<scheme>.localhost/<path>`.
pub fn preview_url(token: &str) -> String {
    if cfg!(any(windows, target_os = "android")) {
        format!("http://{PREVIEW_SCHEME}.localhost/{token}")
    } else {
        format!("{PREVIEW_SCHEME}://localhost/{token}")
    }
}

/// The token in a preview URL, if it is one of ours.
fn token_from_url(url: &str) -> Option<&str> {
    let path = url.split(['#', '?']).next()?;
    let token = path.trim_end_matches('/').rsplit('/').next()?;
    if token.is_empty() || !token.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    Some(token)
}

/// 128 bits from the operating system's random source, so a page that learns
/// one token cannot guess another preview's URL.
fn new_token() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random source: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// What the preview's WebView can do, for the panel's honest notices.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewCapabilities {
    /// The shell platform: `android`, `ios` or `desktop` (a host test build).
    pub platform: &'static str,
    /// Whether the WebView runs the shell's scripts at document start.
    ///
    /// `None` (JSON `null`) is "unknown": the shell could not read the WebView
    /// version. The panel treats that as unsupported rather than assuming the
    /// page's scripts will run.
    pub document_start_scripts: Option<bool>,
}

#[cfg(target_os = "android")]
const PLATFORM: &str = "android";
#[cfg(target_os = "ios")]
const PLATFORM: &str = "ios";
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const PLATFORM: &str = "desktop";

/// Reports the preview's WebView capabilities before a page is framed.
///
/// `async` keeps the command off the main thread: on Android it asks the
/// platform for the WebView version, which must never block the event loop
/// while the panel waits for an answer.
#[tauri::command(async)]
pub fn preview_capabilities() -> PreviewCapabilities {
    PreviewCapabilities {
        platform: PLATFORM,
        document_start_scripts: document_start_scripts_supported(),
    }
}

/// The WebView major version that first ships `DOCUMENT_START_SCRIPT`.
///
/// Source: androidx.webkit maps `WebViewFeature.DOCUMENT_START_SCRIPT` to
/// WebView APK version 84 in `WebViewFeatureInternal`'s feature table, and
/// Wry 0.57 calls `WebViewFeature.isFeatureSupported(...)` for it in
/// `src/android/kotlin/RustWebView.kt` before registering a document-start
/// script. Comparing the reported version avoids a JNI round trip to the
/// feature check itself.
///
/// Only Android reads a version; the host tests exercise the parser too.
#[cfg(any(test, target_os = "android"))]
const DOCUMENT_START_WEBVIEW_MAJOR: u32 = 84;

/// Whether a WebView version string supports document-start scripts.
///
/// `None` is "unknown" — no version at all, or one that does not start with a
/// number. It is deliberately not a default of supported: Wry's fallback would
/// add CSP hashes, every page script would silently stop, and the panel would
/// have shown a broken page instead of a notice.
#[cfg(any(test, target_os = "android"))]
fn document_start_scripts_for_version(version: Option<&str>) -> Option<bool> {
    let major = version?.trim().split('.').next()?.parse::<u32>().ok()?;
    Some(major >= DOCUMENT_START_WEBVIEW_MAJOR)
}

/// Whether this WebView supports document-start scripts.
///
/// Wry checks `WebViewFeature.DOCUMENT_START_SCRIPT` on Android and, when it
/// is missing, injects the shell's initialization scripts into the HTML and
/// adds their hashes to `script-src`; a policy with hashes ignores
/// `'unsafe-inline'`, so the page's own scripts never run. The shell can answer
/// before a frame is created, so the panel never has to infer an Android
/// limitation from a missing bridge message on every platform.
#[cfg(target_os = "android")]
fn document_start_scripts_supported() -> Option<bool> {
    document_start_scripts_for_version(tauri::webview_version().ok().as_deref())
}

/// iOS WebViews (and a host test build of this crate) inject scripts at
/// document start.
#[cfg(not(target_os = "android"))]
fn document_start_scripts_supported() -> Option<bool> {
    Some(true)
}

/// Stores one prepared document; answers with the URL to frame it.
///
/// `kind` is `"mcp-app"` for an MCP App's document (ADR-149), which is served
/// with [`MCP_APP_CSP`] so its own declared policy decides; anything else is
/// an HTML preview.
#[tauri::command]
pub fn preview_prepare(
    store: tauri::State<'_, PreviewStore>,
    html: String,
    kind: Option<String>,
) -> Result<PreparedPreview, String> {
    store.insert(html, DocumentKind::parse(kind.as_deref())?)
}

/// Forgets a prepared document. A stale or unknown URL is not an error.
#[tauri::command]
pub fn preview_release(store: tauri::State<'_, PreviewStore>, url: String) -> Result<(), String> {
    if let Some(token) = token_from_url(&url) {
        store.remove(token);
    }
    Ok(())
}

/// The scheme handler: serves one stored document, or a plain 404.
pub fn respond(store: &PreviewStore, request: &tauri::http::Request<Vec<u8>>) -> Response<Vec<u8>> {
    let token = request.uri().path().trim_matches('/');
    match store.get(token) {
        Some((kind, html)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CONTENT_SECURITY_POLICY, kind.policy())
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-content-type-options", "nosniff")
            .body(html.into_bytes())
            .unwrap_or_else(|_| not_found()),
        None => not_found(),
    }
}

fn not_found() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(b"no such preview".to_vec())
        .expect("a static 404 response is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_of(prepared: &PreparedPreview) -> String {
        token_from_url(&prepared.url)
            .expect("a prepared URL carries its token")
            .to_owned()
    }

    fn request(path: &str) -> tauri::http::Request<Vec<u8>> {
        tauri::http::Request::builder()
            .uri(format!("{PREVIEW_SCHEME}://localhost{path}"))
            .body(Vec::new())
            .expect("request")
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn a_host_build_reports_desktop_webview_capabilities() {
        let capabilities = preview_capabilities();
        assert_eq!(capabilities.platform, "desktop");
        assert_eq!(capabilities.document_start_scripts, Some(true));
        // The UI reads camelCase; a snake_case field would silently default.
        let json = serde_json::to_value(capabilities).expect("capabilities json");
        assert_eq!(json["documentStartScripts"], true);
    }

    #[test]
    fn a_webview_version_below_the_baseline_is_unsupported() {
        assert_eq!(
            document_start_scripts_for_version(Some("83.0.4103.106")),
            Some(false)
        );
        assert_eq!(
            document_start_scripts_for_version(Some("84.0.0.0")),
            Some(true)
        );
        assert_eq!(
            document_start_scripts_for_version(Some(" 141.0.7390.70 ")),
            Some(true)
        );
    }

    #[test]
    fn an_unreadable_webview_version_is_unknown_not_supported() {
        assert_eq!(document_start_scripts_for_version(None), None);
        assert_eq!(document_start_scripts_for_version(Some("")), None);
        assert_eq!(document_start_scripts_for_version(Some("unknown")), None);
        assert_eq!(document_start_scripts_for_version(Some(".84")), None);
        // The report is explicit: null, never a default of supported.
        let json = serde_json::to_value(PreviewCapabilities {
            platform: "android",
            document_start_scripts: None,
        })
        .expect("capabilities json");
        assert!(json["documentStartScripts"].is_null());
    }

    #[test]
    fn a_prepared_document_is_served_with_its_own_policy() {
        let store = PreviewStore::default();
        let prepared = store
            .insert("<p>hi</p>".into(), DocumentKind::Preview)
            .expect("store");
        let response = respond(&store, &request(&format!("/{}", token_of(&prepared))));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_SECURITY_POLICY),
            Some(&header::HeaderValue::from_static(PREVIEW_CSP))
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL),
            Some(&header::HeaderValue::from_static("no-store"))
        );
        assert_eq!(String::from_utf8_lossy(response.body()), "<p>hi</p>");
    }

    #[test]
    fn an_mcp_app_is_served_with_a_policy_its_own_meta_policy_narrows() {
        let store = PreviewStore::default();
        let kind = DocumentKind::parse(Some("mcp-app")).expect("kind");
        let prepared = store.insert("<p>app</p>".into(), kind).expect("store");
        let response = respond(&store, &request(&format!("/{}", token_of(&prepared))));
        let policy = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .expect("a policy");
        assert_eq!(policy, MCP_APP_CSP);
        // What an app may declare must not be cut off by the header.
        for needed in [
            "connect-src https: http: wss: ws:",
            "frame-src blob: https: http:",
            "img-src data: blob:",
        ] {
            assert!(policy.contains(needed), "{needed}");
        }
        // Never the preview origin itself, plugins or form posts.
        assert!(!policy.contains("'self'"));
        assert!(policy.contains("object-src 'none'") && policy.contains("form-action 'none'"));
        assert_eq!(DocumentKind::parse(None), Ok(DocumentKind::Preview));
        assert!(DocumentKind::parse(Some("other")).is_err());
    }

    /// The flags of a policy's `sandbox` directive.
    fn sandbox_flags(policy: &str) -> Vec<&str> {
        let directive = policy
            .split(';')
            .map(str::trim)
            .find(|part| part.split_whitespace().next() == Some("sandbox"))
            .unwrap_or_else(|| panic!("no sandbox directive in {policy}"));
        let mut flags: Vec<&str> = directive.split_whitespace().skip(1).collect();
        flags.sort_unstable();
        flags
    }

    /// The flags of a `NAME = "…"` constant in a UI source file.
    fn ui_sandbox(source: &str, name: &str) -> Vec<String> {
        let start = source
            .find(&format!("{name} = \""))
            .unwrap_or_else(|| panic!("{name} not found"))
            + name.len()
            + 4;
        let end = start + source[start..].find('"').expect("closing quote");
        let mut flags: Vec<String> = source[start..end]
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        flags.sort_unstable();
        flags
    }

    #[test]
    fn every_document_is_served_in_a_csp_sandbox_matching_its_frame() {
        let store = PreviewStore::default();
        for (kind, source, name) in [
            (
                DocumentKind::Preview,
                include_str!("../../../ui/src/features/preview/htmlPreview.ts"),
                "PREVIEW_SANDBOX",
            ),
            (
                DocumentKind::McpApp,
                include_str!("../../../ui/src/features/mcpApps/document.ts"),
                "APP_SANDBOX",
            ),
        ] {
            let prepared = store.insert("<p>x</p>".into(), kind).expect("store");
            let response = respond(&store, &request(&format!("/{}", token_of(&prepared))));
            let policy = response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|value| value.to_str().ok())
                .expect("a policy")
                .to_owned();
            let flags = sandbox_flags(&policy);
            assert_eq!(flags, ui_sandbox(source, name), "{kind:?}");
            // An opaque origin: never same-origin, popups or top navigation.
            for forbidden in [
                "allow-same-origin",
                "allow-top-navigation",
                "allow-popups",
                "allow-popups-to-escape-sandbox",
            ] {
                assert!(!flags.contains(&forbidden), "{kind:?}: {forbidden}");
            }
        }
    }

    #[test]
    fn releasing_a_document_or_asking_for_an_unknown_token_is_plain() {
        let store = PreviewStore::default();
        let prepared = store
            .insert("<p>hi</p>".into(), DocumentKind::Preview)
            .expect("store");
        assert!(token_from_url(&prepared.url).is_some());

        store.remove(&token_of(&prepared));
        assert_eq!(
            respond(&store, &request(&format!("/{}", token_of(&prepared)))).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            respond(&store, &request("/not-a-token")).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn the_header_policy_allows_inline_scripts_and_adds_no_hashes() {
        // Wry's Android fallback for WebViews without document-start scripts
        // rewrites `script-src` with hashes, which makes browsers ignore
        // `'unsafe-inline'`. This server must never do that itself: the policy
        // it serves is the documented one, and the only place hashes can come
        // from is that external fallback (which `preview_capabilities`
        // reports).
        let store = PreviewStore::default();
        let prepared = store
            .insert("<p>hi</p>".into(), DocumentKind::Preview)
            .expect("store");
        let response = respond(&store, &request(&format!("/{}", token_of(&prepared))));
        let csp = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .expect("policy header");
        assert_eq!(csp, PREVIEW_CSP);
        let script_src = csp
            .split(';')
            .map(str::trim)
            .find(|part| part.starts_with("script-src"))
            .expect("script-src present");
        assert!(script_src.contains("'unsafe-inline'"), "{script_src}");
        assert!(!csp.contains("'sha256-"), "{csp}");
        assert_eq!(String::from_utf8_lossy(response.body()), "<p>hi</p>");
    }

    #[test]
    fn a_new_document_evicts_the_oldest() {
        let store = PreviewStore::default();
        let first = store
            .insert("first".into(), DocumentKind::Preview)
            .expect("store");
        for index in 0..MAX_DOCUMENTS {
            store
                .insert(format!("doc {index}"), DocumentKind::Preview)
                .expect("store");
        }
        assert!(store.get(&token_of(&first)).is_none());
        assert!(store.get(&new_token().expect("random source")).is_none());
    }

    #[test]
    fn tokens_are_random_hex_and_urls_follow_the_platform_form() {
        let token = new_token().expect("random source");
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(token, new_token().expect("random source"));
        assert!(preview_url(&token).contains(&token));
    }
}
