//! Static files from `REIN_CONNECT_WEB_DIR`, served at `/` beside the API.
//!
//! Files are served as they are. A path with no file gets the `index.html` of
//! its nearest directory that has one, so an app built for a sub-path (the
//! website's live demo at `/demo/`) can route by path and still survive a
//! reload. Paths that only the root `index.html` covers keep answering 404
//! with that page, as before.
//!
//! The API's own misses are left alone: anything under `/v1` and any request
//! that isn't a GET or HEAD gets the router's plain 404, so a client probing a
//! relay for an endpoint it lacks sees the same answer with or without a web
//! directory.
//!
//! Every response from the web directory carries a Content-Security-Policy
//! and `X-Content-Type-Options: nosniff`, picked by [`area`] (ADR-098). The
//! hosted web app lives at [`APP_PATH`]. It holds the browser's device keys
//! and signs in to this relay, so a script injected there could act as the
//! person's device: its responses carry a strict policy and
//! `Referrer-Policy: no-referrer`. The preview loader beside it
//! ([`APP_PREVIEW_LOADER`]) renders workspace HTML instead, so it gets the
//! preview's own policy and a CSP sandbox: an opaque origin with no access to
//! the app's storage, even when it is opened on its own. MCP Apps get a
//! loader of their own ([`APP_MCP_APP_LOADER`]): the same sandbox, under a
//! header policy wide enough that the app's own declared policy (a meta tag
//! the app writes into its document) decides, as in the desktop and phone
//! shells (ADR-149). The live demo
//! ([`DEMO_PATH`]) shares this origin, so it runs in a CSP sandbox too, and
//! the website gets a policy that only runs its own scripts.
//!
//! The area comes from the path the file service resolves (percent-decoded,
//! empty and `.` segments dropped), so no spelling of a path reaches the
//! app's or the demo's files without their policy.

use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::Service;
use tower_http::services::{ServeDir, ServeFile};

/// Where the hosted web app is served: `<web dir>/app/`.
pub const APP_PATH: &str = "/app";

/// The page the hosted app frames HTML previews in (`apps/web` writes it).
pub const APP_PREVIEW_LOADER: &str = "/app/preview-frame.html";

/// The hosted app's policy. Scripts and styles come from the relay's own
/// origin (plus inline styles, which xterm, CodeMirror and toasts insert);
/// `'wasm-unsafe-eval'` runs the Noise transport's WebAssembly. The app signs
/// in only to the relay that serves it, so its requests go to `'self'`; it
/// reaches daemons through this relay or a direct `wss:` path (an `https:`
/// page may not open `ws:`).
/// Images match the desktop shell's policy: the app's own, `data:` and `blob:`.
pub const APP_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; \
font-src 'self' data:; connect-src 'self' wss:; frame-src 'self'; worker-src 'self'; \
manifest-src 'self'; object-src 'none'; base-uri 'self'; form-action 'self'; \
frame-ancestors 'none'";

/// The page the hosted app frames MCP Apps in (`apps/web` writes it).
pub const APP_MCP_APP_LOADER: &str = "/app/mcp-app-frame.html";

/// The MCP App loader's policy (ADR-149): a CSP sandbox matching the app
/// frame's own (`APP_SANDBOX` in apps/ui/src/features/mcpApps/document.ts,
/// without `allow-same-origin`), so the page stays on an opaque origin even
/// when opened on its own, framed only by the app. The rest matches the
/// shells' `MCP_APP_CSP` (apps/desktop and apps/mobile `preview.rs`): wide
/// enough that the policy the app declared, which rein writes into its
/// document as a meta tag, decides what it reaches. It is never `'self'`,
/// so an app cannot load the hosted app's files.
pub const APP_MCP_APP_CSP: &str = "sandbox allow-scripts allow-forms; default-src 'none'; \
script-src 'unsafe-inline' https:; style-src 'unsafe-inline' https:; \
img-src data: blob: https:; font-src data: https:; media-src data: blob: https:; \
connect-src https: wss:; frame-src blob: https:; object-src 'none'; base-uri https:; \
form-action 'none'; frame-ancestors 'self'";

/// The preview loader's policy: the preview's own (`PREVIEW_CSP` in
/// apps/ui/src/features/preview/htmlPreview.ts) plus a sandbox that keeps the
/// page on an opaque origin, and framing only by the app.
pub const APP_PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; \
img-src data: https:; media-src data: https:; object-src data:; \
style-src 'unsafe-inline' https:; script-src 'unsafe-inline' https:; font-src data: https:; \
connect-src https:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Where the website's live demo is served: `<web dir>/demo/`.
pub const DEMO_PATH: &str = "/demo";

/// The live demo's policy. The demo is the real app on mock data, served
/// from the same origin as the hosted app, so it runs in a CSP sandbox
/// without `allow-same-origin`: an opaque origin that can't reach this
/// origin's localStorage, sessionStorage, IndexedDB, cookies or
/// BroadcastChannel (the app keeps its demo state in memory there). The
/// rest matches [`APP_CSP`], except that the demo talks to nothing and the
/// website may frame it.
pub const DEMO_CSP: &str = "sandbox allow-scripts allow-forms allow-popups \
allow-popups-to-escape-sandbox allow-downloads; default-src 'self'; \
script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; \
connect-src 'self'; frame-src 'self'; worker-src 'self'; manifest-src 'self'; \
object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";

/// The policy for everything else in the web directory: the website's pages
/// (`/`, `/privacy/`, `/terms/`), its 404 page and its images. Scripts come
/// only from this origin; the landing page asks GitHub for the latest
/// release and frames the demo.
pub const SITE_CSP: &str = "default-src 'self'; script-src 'self'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; \
connect-src 'self' https://api.github.com; frame-src 'self'; object-src 'none'; \
base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// Which part of the web directory a request reaches, and so which policy
/// its response carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    /// The hosted web app, under [`APP_PATH`].
    App,
    /// The hosted app's preview loader, [`APP_PREVIEW_LOADER`].
    AppPreview,
    /// The hosted app's MCP App loader, [`APP_MCP_APP_LOADER`].
    AppMcpApp,
    /// The website's live demo, under [`DEMO_PATH`].
    Demo,
    /// Everything else: the website.
    Site,
}

/// The area a request path reaches.
///
/// The file service percent-decodes the path and drops empty and `.`
/// segments before it looks for a file, so this does the same: `/%61pp/`,
/// `//app/`, `/./app/` and `/app%2Findex.html` all serve the app's files and
/// must carry its policy. It also ignores ASCII case, since a relay on a
/// case-insensitive file system serves `/APP/` from `app/`. Erring towards
/// the app or the demo is safe: their policies are stricter than the site's
/// for anything the site serves.
pub fn area(path: &str) -> Area {
    let decoded = percent_decode(path).to_ascii_lowercase();
    let mut segments = decoded
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".");
    let first = segments.next();
    let rest: Vec<&str> = segments.collect();
    match first {
        Some(app) if Some(app) == APP_PATH.strip_prefix('/') => {
            let file = |loader: &'static str| {
                loader
                    .strip_prefix(APP_PATH)
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if rest.len() == 1 && Some(rest[0]) == file(APP_PREVIEW_LOADER) {
                Area::AppPreview
            } else if rest.len() == 1 && Some(rest[0]) == file(APP_MCP_APP_LOADER) {
                Area::AppMcpApp
            } else {
                Area::App
            }
        }
        Some(demo) if Some(demo) == DEMO_PATH.strip_prefix('/') => Area::Demo,
        _ => Area::Site,
    }
}

/// Decodes `%XX` escapes. Invalid UTF-8 is replaced, which can only make a
/// segment match nothing.
fn percent_decode(path: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(high << 4 | low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `path` is the hosted app or something under it.
pub fn is_app_path(path: &str) -> bool {
    matches!(area(path), Area::App | Area::AppPreview | Area::AppMcpApp)
}

/// Adds the security headers for `path`'s area to its response.
fn area_headers(path: &str, headers: &mut HeaderMap) {
    let area = area(path);
    let csp = match area {
        Area::App => APP_CSP,
        Area::AppPreview => APP_PREVIEW_CSP,
        Area::AppMcpApp => APP_MCP_APP_CSP,
        Area::Demo => DEMO_CSP,
        Area::Site => SITE_CSP,
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if area != Area::Site {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    if area == Area::Demo {
        // The sandboxed demo's origin is opaque, so its own module scripts,
        // fonts and wasm are cross-origin fetches (`Origin: null`). They are
        // public files with no credentials, so any origin may read them.
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
}

/// Whether `dir` holds the hosted web app (`app/index.html`).
pub fn serves_app(dir: &Path) -> bool {
    dir.join("app").join("index.html").is_file()
}

/// The service the router falls back to when a web directory is configured.
pub fn service(
    dir: &Path,
) -> impl Service<
    Request,
    Response = Response,
    Error = Infallible,
    Future: Future<Output = Result<Response, Infallible>> + Send,
> + Clone
+ Send
+ Sync
+ use<> {
    let root = dir.to_path_buf();
    let files = ServeDir::new(dir).fallback(tower::service_fn(move |request: Request| {
        let root = root.clone();
        async move { Ok::<_, Infallible>(nearest_index(&root, request).await) }
    }));
    tower::service_fn(move |request: Request| {
        let mut files = files.clone();
        async move {
            let path = request.uri().path();
            let api = path == "/v1" || path.starts_with("/v1/");
            if api || !matches!(*request.method(), Method::GET | Method::HEAD) {
                return Ok(StatusCode::NOT_FOUND.into_response());
            }
            let path = path.to_owned();
            // ServeDir is always ready, so it is called without polling.
            match files.call(request).await {
                Ok(response) => {
                    let mut response = response.map(Body::new);
                    area_headers(&path, response.headers_mut());
                    Ok(response)
                }
                Err(never) => match never {},
            }
        }
    })
}

/// The page for a path with no file of its own.
async fn nearest_index(root: &Path, request: Request) -> Response {
    let (index, status) = match index_for(root, request.uri().path()).await {
        Some(index) => (index, StatusCode::OK),
        None => (root.join("index.html"), StatusCode::NOT_FOUND),
    };
    // ServeFile is always ready, so it is called without polling.
    let response = match ServeFile::new(index).call(request).await {
        Ok(response) => response.map(Body::new),
        Err(never) => match never {},
    };
    if response.status() == StatusCode::OK {
        let mut response = response;
        *response.status_mut() = status;
        response
    } else if response.status().is_success() || response.status().is_redirection() {
        response
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

/// The `index.html` of the deepest directory above `path` that has one, not
/// counting the root. Dot segments never resolve, so a request can't leave
/// the web directory.
async fn index_for(root: &Path, path: &str) -> Option<PathBuf> {
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if segments
        .iter()
        .any(|part| part.starts_with('.') || part.contains('\\'))
    {
        return None;
    }
    for depth in (1..segments.len()).rev() {
        let index = segments[..depth]
            .iter()
            .fold(root.to_path_buf(), |dir, part| dir.join(part))
            .join("index.html");
        if tokio::fs::metadata(&index)
            .await
            .is_ok_and(|meta| meta.is_file())
        {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    fn site() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, body: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write("index.html", "home");
        write("privacy/index.html", "privacy");
        write("demo/index.html", "demo");
        write("demo/assets/app.js", "js");
        dir
    }

    async fn get(dir: &Path, path: &str) -> (StatusCode, String) {
        let app: Router = Router::new().fallback_service(service(dir));
        let response = app
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn files_and_directory_pages_are_served_as_they_are() {
        let dir = site();
        assert_eq!(get(dir.path(), "/").await, (StatusCode::OK, "home".into()));
        assert_eq!(
            get(dir.path(), "/privacy/").await,
            (StatusCode::OK, "privacy".into())
        );
        assert_eq!(
            get(dir.path(), "/demo/assets/app.js").await,
            (StatusCode::OK, "js".into())
        );
        let (status, _) = get(dir.path(), "/privacy").await;
        assert!(status.is_redirection(), "{status}");
    }

    #[tokio::test]
    async fn an_app_under_a_sub_path_gets_its_own_index_on_reload() {
        let dir = site();
        assert_eq!(
            get(dir.path(), "/demo/t/thr_g").await,
            (StatusCode::OK, "demo".into())
        );
        assert_eq!(
            get(dir.path(), "/demo/settings").await,
            (StatusCode::OK, "demo".into())
        );
    }

    #[tokio::test]
    async fn other_paths_answer_404_with_the_root_page() {
        let dir = site();
        assert_eq!(
            get(dir.path(), "/nope").await,
            (StatusCode::NOT_FOUND, "home".into())
        );
        assert_eq!(
            get(dir.path(), "/nope/deeper").await,
            (StatusCode::NOT_FOUND, "home".into())
        );
        assert_eq!(
            get(dir.path(), "/demo/../../etc/passwd").await.0,
            StatusCode::NOT_FOUND
        );
    }

    async fn headers(dir: &Path, path: &str) -> (StatusCode, HeaderMap) {
        let app: Router = Router::new().fallback_service(service(dir));
        let response = app
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        (response.status(), response.headers().clone())
    }

    fn app_site() -> tempfile::TempDir {
        let dir = site();
        let write = |path: &str, body: &[u8]| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write("app/index.html", b"app");
        write("app/assets/index-abc.js", b"js");
        write("app/assets/transport-abc.wasm", b"\0asm");
        write("app/preview-frame.html", b"loader");
        write("app/mcp-app-frame.html", b"app loader");
        dir
    }

    #[tokio::test]
    async fn the_hosted_app_reloads_on_its_own_routes() {
        let dir = app_site();
        for path in [
            "/app/",
            "/app/t/thr_1",
            "/app/settings/hosts",
            "/app/auth/callback",
            "/app/hosts",
        ] {
            assert_eq!(
                get(dir.path(), path).await,
                (StatusCode::OK, "app".into()),
                "{path}"
            );
        }
        assert_eq!(
            get(dir.path(), "/app/assets/index-abc.js").await,
            (StatusCode::OK, "js".into())
        );
    }

    #[tokio::test]
    async fn the_hosted_app_serves_webassembly_with_its_type() {
        let dir = app_site();
        let (status, headers) = headers(dir.path(), "/app/assets/transport-abc.wasm").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/wasm");
    }

    #[tokio::test]
    async fn the_hosted_app_carries_a_strict_policy() {
        let dir = app_site();
        for path in [
            "/app/",
            "/app/t/thr_1",
            "/app/assets/index-abc.js",
            "/app/nope.js",
        ] {
            let (_, headers) = headers(dir.path(), path).await;
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], APP_CSP, "{path}");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
        for directive in [
            "default-src 'self'",
            "script-src 'self' 'wasm-unsafe-eval';",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'self'",
            "connect-src 'self' wss:;",
        ] {
            assert!(APP_CSP.contains(directive), "{directive}");
        }
        assert!(!APP_CSP.contains("https:"));
        assert!(!APP_CSP.contains("'unsafe-eval'"));
        assert!(!APP_CSP.contains("script-src 'self' 'unsafe-inline'"));
    }

    #[tokio::test]
    async fn the_preview_loader_is_sandboxed_to_an_opaque_origin() {
        let dir = app_site();
        let (status, headers) = headers(dir.path(), APP_PREVIEW_LOADER).await;
        assert_eq!(status, StatusCode::OK);
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert_eq!(csp, APP_PREVIEW_CSP);
        assert!(csp.starts_with("sandbox allow-scripts;"));
        assert!(!csp.contains("allow-same-origin"));
        assert!(csp.contains("frame-ancestors 'self'"));
    }

    #[tokio::test]
    async fn mcp_apps_get_their_own_loader_whose_header_lets_the_app_decide() {
        // ADR-149: an app's declared feed (a WebSocket, a frame, a blob
        // image) works on the hosted web app as in the shells, while an
        // ordinary HTML preview keeps the narrow policy.
        let dir = app_site();
        for path in [
            APP_MCP_APP_LOADER,
            "/%61pp/mcp-app-frame.html",
            "//app//mcp-app-frame%2Ehtml",
        ] {
            let (status, headers, body) = response(dir.path(), path).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::OK, "app loader"),
                "{path}"
            );
            let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert_eq!(csp, APP_MCP_APP_CSP, "{path}");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        }
        let csp = APP_MCP_APP_CSP;
        assert!(csp.starts_with("sandbox allow-scripts allow-forms;"));
        assert!(!csp.contains("allow-same-origin"));
        assert_eq!(csp.matches("'self'").count(), 1, "only framing by the app");
        for directive in [
            "connect-src https: wss:;",
            "frame-src blob: https:;",
            "img-src data: blob: https:;",
            "object-src 'none'",
            "form-action 'none'",
            "frame-ancestors 'self'",
        ] {
            assert!(csp.contains(directive), "{directive}");
        }
        // The HTML preview loader stays as it was: no sockets, no frames.
        let (_, headers) = headers(dir.path(), APP_PREVIEW_LOADER).await;
        let preview = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert_eq!(preview, APP_PREVIEW_CSP);
        assert!(preview.contains("connect-src https:;"));
        assert!(!preview.contains("wss:") && !preview.contains("frame-src"));
        assert!(!preview.contains("blob:"));
        assert_eq!(area("/App/MCP-App-Frame.HTML"), Area::AppMcpApp);
        assert_eq!(area("/app/mcp-app-frame.html/x"), Area::App);
        assert!(is_app_path(APP_MCP_APP_LOADER));
    }

    async fn response(dir: &Path, path: &str) -> (StatusCode, HeaderMap, String) {
        let app: Router = Router::new().fallback_service(service(dir));
        let response = app
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn the_demo_runs_in_a_sandbox_without_this_origin() {
        let dir = app_site();
        for path in ["/demo/", "/demo/t/thr_g", "/demo/assets/app.js", "/demo"] {
            let (_, headers) = headers(dir.path(), path).await;
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], DEMO_CSP, "{path}");
            assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*", "{path}");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
        let sandbox = "sandbox allow-scripts allow-forms allow-popups \
            allow-popups-to-escape-sandbox allow-downloads;";
        assert!(DEMO_CSP.starts_with(&sandbox.split_whitespace().collect::<Vec<_>>().join(" ")));
        assert!(!DEMO_CSP.contains("allow-same-origin"));
        for directive in [
            "script-src 'self' 'wasm-unsafe-eval';",
            "object-src 'none'",
            "base-uri 'self'",
            "connect-src 'self';",
            "frame-ancestors 'self'",
        ] {
            assert!(DEMO_CSP.contains(directive), "{directive}");
        }
    }

    #[tokio::test]
    async fn the_site_runs_only_its_own_scripts() {
        let dir = app_site();
        for path in [
            "/",
            "/privacy/",
            "/nope",
            "/application",
            "/apps/x",
            "/demonstration",
        ] {
            let (_, headers) = headers(dir.path(), path).await;
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], SITE_CSP, "{path}");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        }
        for directive in [
            "script-src 'self';",
            "object-src 'none'",
            "base-uri 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(SITE_CSP.contains(directive), "{directive}");
        }
        assert!(!SITE_CSP.contains("'unsafe-eval'"));
        assert!(!SITE_CSP.contains("script-src 'self' 'unsafe-inline'"));
        assert!(serves_app(dir.path()));
        assert!(!serves_app(site().path()));
    }

    /// Every spelling the file service resolves to the app's, the loader's or
    /// the demo's files carries that area's policy.
    #[tokio::test]
    async fn encoded_and_unnormalised_spellings_keep_their_policy() {
        let dir = app_site();
        let app = [
            "/%61pp/",
            "/%61%70%70/",
            "/app%2findex.html",
            "/app/%69ndex.html",
            "/app/index%2Ehtml",
            "/app/index%2ehtml",
            "//app/",
            "/app//",
            "/app//index.html",
            "/./app/",
            "/app/./index.html",
            "/./%61pp/./index%2Ehtml",
            "/%2E/app/",
            "//app//t/thr_1",
        ];
        for path in app {
            let (status, headers, body) = response(dir.path(), path).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::OK, "app"),
                "{path} should serve the app"
            );
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], APP_CSP, "{path}");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer", "{path}");
        }
        let loader = [
            "/app/preview-frame%2Ehtml",
            "/app/preview%2Dframe.html",
            "/%61pp/preview-frame.html",
            "/app%2Fpreview-frame.html",
            "//app//preview-frame.html",
            "/./app/./preview-frame.html",
            "/app/%70review-frame.htm%6C",
        ];
        for path in loader {
            let (status, headers, body) = response(dir.path(), path).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::OK, "loader"),
                "{path} should serve the loader"
            );
            assert_eq!(
                headers[header::CONTENT_SECURITY_POLICY],
                APP_PREVIEW_CSP,
                "{path}"
            );
        }
        let demo = [
            "/%64emo/",
            "//demo/",
            "/./demo/",
            "/demo/%69ndex.html",
            "/demo//assets/app.js",
            "/%64emo/assets%2Fapp.js",
        ];
        for path in demo {
            let (status, headers, body) = response(dir.path(), path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body == "demo" || body == "js", "{path}: {body}");
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], DEMO_CSP, "{path}");
        }
        // A directory spelled without its slash redirects, and an encoded
        // deep link falls back to the site's 404 page; both keep the app's
        // policy.
        for path in ["/app%2F", "/%61pp", "//app", "//%61pp//t/thr_1"] {
            let (status, headers, _) = response(dir.path(), path).await;
            assert_ne!(status, StatusCode::OK, "{path}");
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], APP_CSP, "{path}");
        }
        for path in ["/demo%2F", "/%64emo", "//demo"] {
            let (status, headers, _) = response(dir.path(), path).await;
            assert!(status.is_redirection(), "{path}: {status}");
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], DEMO_CSP, "{path}");
        }
        // Whatever is served under another case gets the stricter policy.
        assert_eq!(area("/APP/"), Area::App);
        assert_eq!(area("/App/Preview-Frame.HTML"), Area::AppPreview);
        assert_eq!(area("/DEMO/"), Area::Demo);
        assert_eq!(area("/app/preview-frame.html/x"), Area::App);
        assert_eq!(area("/app/t/preview-frame.html"), Area::App);
        assert_eq!(area("/application"), Area::Site);
        assert_eq!(area("/%2561pp/"), Area::Site);
        assert!(is_app_path("/app"));
        assert!(is_app_path("/%61pp/x"));
        assert!(!is_app_path("/demo/"));
    }

    #[tokio::test]
    async fn api_misses_keep_the_plain_404() {
        let dir = site();
        assert_eq!(
            get(dir.path(), "/v1/not-yet").await,
            (StatusCode::NOT_FOUND, String::new())
        );
        let app: Router = Router::new().fallback_service(service(dir.path()));
        let response = app
            .oneshot(Request::post("/demo/t/thr_g").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn an_empty_directory_answers_404() {
        let dir = tempfile::tempdir().unwrap();
        let (status, body) = get(dir.path(), "/").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }
}
