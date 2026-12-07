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
//! The hosted web app lives at [`APP_PATH`] (ADR-098). It holds the browser's
//! device keys and signs in to this relay, so a script injected there could
//! act as the person's device. Every response under it carries a strict
//! Content-Security-Policy, `Referrer-Policy: no-referrer` and
//! `X-Content-Type-Options: nosniff`. The preview loader beside it
//! ([`APP_PREVIEW_LOADER`]) renders workspace HTML instead, so it gets the
//! preview's own policy and a CSP sandbox: an opaque origin with no access to
//! the app's storage, even when it is opened on its own.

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
/// `'wasm-unsafe-eval'` runs the Noise transport's WebAssembly. A browser
/// reaches daemons only through relays, over `https:`/`wss:` (an `https:`
/// page may not open `ws:`), and the sign-in form may name another relay.
/// Images match the desktop shell's policy: the app's own, `data:` and `blob:`.
pub const APP_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; \
font-src 'self' data:; connect-src 'self' https: wss:; frame-src 'self'; worker-src 'self'; \
manifest-src 'self'; object-src 'none'; base-uri 'self'; form-action 'self'; \
frame-ancestors 'none'";

/// The preview loader's policy: the preview's own (`PREVIEW_CSP` in
/// apps/ui/src/features/preview/htmlPreview.ts) plus a sandbox that keeps the
/// page on an opaque origin, and framing only by the app.
pub const APP_PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; \
img-src data: https:; media-src data: https:; object-src data:; \
style-src 'unsafe-inline' https:; script-src 'unsafe-inline' https:; font-src data: https:; \
connect-src https:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Whether `path` is the hosted app or something under it.
pub fn is_app_path(path: &str) -> bool {
    path == APP_PATH
        || path
            .strip_prefix(APP_PATH)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Adds the hosted app's security headers to a response for `path`.
fn app_headers(path: &str, headers: &mut HeaderMap) {
    if !is_app_path(path) {
        return;
    }
    let csp = if path == APP_PREVIEW_LOADER {
        APP_PREVIEW_CSP
    } else {
        APP_CSP
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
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
                    app_headers(&path, response.headers_mut());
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
        ] {
            assert!(APP_CSP.contains(directive), "{directive}");
        }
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
    async fn the_site_and_the_demo_keep_their_headers() {
        let dir = app_site();
        for path in ["/", "/demo/", "/demo/t/thr_g", "/application", "/apps/x"] {
            let (_, headers) = headers(dir.path(), path).await;
            assert!(
                !headers.contains_key(header::CONTENT_SECURITY_POLICY),
                "{path}"
            );
        }
        assert!(is_app_path("/app"));
        assert!(is_app_path("/app/x"));
        assert!(!is_app_path("/application"));
        assert!(serves_app(dir.path()));
        assert!(!serves_app(site().path()));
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
