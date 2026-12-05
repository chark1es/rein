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

use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use tower::Service;
use tower_http::services::{ServeDir, ServeFile};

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
            // ServeDir is always ready, so it is called without polling.
            match files.call(request).await {
                Ok(response) => Ok(response.map(Body::new)),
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
