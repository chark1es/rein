//! The main view stays on the app's own origin.
//!
//! Tauri counts every registered custom scheme as a local origin that may
//! call app commands, and the main view is the one webview those commands
//! answer (`main_view::only_main`). Agent-written HTML is served on the
//! `rein-preview` scheme and today only ever loads in a sandboxed frame,
//! where Tauri injects no IPC. If a regression ever let such a document, or
//! any other page, load as the main view's top-level page, it would get the
//! keychain and daemon commands. So the main view refuses to navigate
//! anywhere but the app (t3code #21445, #42999):
//!
//! - **Before a navigation** ([`allowed`]). WebView2 asks only about the
//!   top-level page, so on Windows anything but the app's origin (and the dev
//!   server in a debug build) is refused. WKWebView and WebKitGTK ask about
//!   every frame's navigation without saying which frame asked, so there the
//!   guard also lets through what the view's own frames load: previews, dev
//!   servers and the web pages an MCP App declares. Every other scheme
//!   (`file:`, other apps' schemes) is refused on all three.
//! - **When a page starts loading** ([`stays`]). Tauri reports page loads
//!   for the top-level page only, so a top-level page that is not the app's
//!   own is replaced by the app at once. This closes the gap the frame rule
//!   leaves on macOS and Linux.
//!
//! Browser tabs are separate webviews with their own policy (ADR-148); this
//! guard ignores them.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::plugin::{Builder, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Runtime, Url};

use crate::{diagnostics, main_view};

/// Whether the platform's navigation hook also asks about frames.
/// WebView2's `NavigationStarting` is top-level only.
const HOOK_SEES_FRAMES: bool = !cfg!(windows);

/// The origin the packaged app is served from on this platform.
fn app_origin() -> Url {
    let origin = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    Url::parse(origin).expect("the app's origin is a valid URL")
}

/// Same scheme, host and port.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// The app's own pages: its packaged origin (either form Tauri uses on
/// Windows), the dev server in a debug build, and an empty page.
fn is_app(url: &Url, dev: Option<&Url>) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let packaged = match url.scheme() {
        "tauri" => host.as_deref() == Some("localhost"),
        "http" | "https" => host.as_deref() == Some("tauri.localhost"),
        _ => false,
    };
    packaged || dev.is_some_and(|dev| same_origin(url, dev))
}

/// What the main view's own frames load: an `srcdoc` or `blob:`/`data:`
/// frame, a prepared preview (`rein-preview://…`; Windows serves it as
/// `http://rein-preview.localhost`, which is `http`), a dev server, and the
/// `http(s)` pages an MCP App may frame.
fn is_frame_content(url: &Url) -> bool {
    match url.scheme() {
        "rein-preview" | "http" | "https" | "blob" | "data" => true,
        "about" => url.as_str() == "about:srcdoc",
        _ => false,
    }
}

/// Whether the main view may start navigating to `url`. `sees_frames` says
/// whether the platform's hook also reports frame navigations.
pub fn allowed(url: &Url, dev: Option<&Url>, sees_frames: bool) -> bool {
    is_app(url, dev) || (sees_frames && is_frame_content(url))
}

/// Whether a top-level page the main view started loading may stay.
pub fn stays(url: &Url, dev: Option<&Url>) -> bool {
    is_app(url, dev)
}

/// The dev server the main view loads from in a debug build; none in a
/// release build.
fn dev_origin<R: Runtime>(webview: &tauri::Webview<R>) -> Option<Url> {
    use tauri::Manager as _;
    if tauri::is_dev() {
        webview.app_handle().config().build.dev_url.clone()
    } else {
        None
    }
}

/// Only the scheme and host, for the log: a path or query may carry a token.
fn origin_label(url: &Url) -> String {
    match url.host_str() {
        Some(host) => format!("{}://{host}", url.scheme()),
        None => format!("{}:", url.scheme()),
    }
}

/// How soon after one replacement another may follow, so a page that keeps
/// failing cannot spin the view.
const RETURN_BACKOFF: Duration = Duration::from_secs(2);

/// The plugin that guards the main view.
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    let last_return: Mutex<Option<Instant>> = Mutex::new(None);
    Builder::new("rein-navigation-guard")
        .on_navigation(|webview, url| {
            if webview.label() != main_view::MAIN {
                return true;
            }
            let ok = allowed(url, dev_origin(webview).as_ref(), HOOK_SEES_FRAMES);
            if !ok {
                diagnostics::warn(&format!(
                    "the main view refused to navigate to {}",
                    origin_label(url)
                ));
            }
            ok
        })
        .on_page_load(move |webview, payload| {
            if webview.label() != main_view::MAIN || payload.event() != PageLoadEvent::Started {
                return;
            }
            let dev = dev_origin(webview);
            if stays(payload.url(), dev.as_ref()) {
                return;
            }
            let now = Instant::now();
            {
                let mut last = last_return
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if last.is_some_and(|at| now.duration_since(at) < RETURN_BACKOFF) {
                    return;
                }
                *last = Some(now);
            }
            diagnostics::warn(&format!(
                "the main view started loading {}; returning to the app",
                origin_label(payload.url())
            ));
            let home = dev.unwrap_or_else(app_origin);
            if let Err(error) = webview.navigate(home) {
                diagnostics::warn(&format!(
                    "could not return the main view to the app: {error}"
                ));
            }
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("url")
    }

    fn dev() -> Url {
        url("http://127.0.0.1:1420")
    }

    #[test]
    fn the_app_and_the_dev_server_are_always_allowed() {
        for sees_frames in [false, true] {
            for raw in [
                "tauri://localhost/",
                "tauri://localhost/index.html?daemon=ws%3A%2F%2F127.0.0.1%3A1%2Fws",
                "http://tauri.localhost/",
                "https://tauri.localhost/recovering.html",
                "about:blank",
            ] {
                assert!(allowed(&url(raw), None, sees_frames), "{raw}");
                assert!(stays(&url(raw), None), "{raw}");
            }
            assert!(allowed(
                &url("http://127.0.0.1:1420/"),
                Some(&dev()),
                sees_frames
            ));
        }
    }

    #[test]
    fn a_top_level_only_hook_refuses_everything_else() {
        for raw in [
            "rein-preview://localhost/0123abcd",
            "http://rein-preview.localhost/0123abcd",
            "https://example.com/",
            "http://127.0.0.1:1420/",
            "http://127.0.0.1:5173/",
            "file:///etc/passwd",
            "data:text/html,<p>x</p>",
            "blob:tauri://localhost/1234",
            "about:srcdoc",
            "rein://pair?x=1",
        ] {
            assert!(!allowed(&url(raw), None, false), "{raw}");
        }
    }

    #[test]
    fn a_hook_that_sees_frames_lets_frame_content_through_but_no_other_scheme() {
        for raw in [
            "rein-preview://localhost/0123abcd",
            "http://127.0.0.1:5173/",
            "https://widgets.example.com/app",
            "about:srcdoc",
            "blob:tauri://localhost/1234",
            "data:text/html,<p>x</p>",
        ] {
            assert!(allowed(&url(raw), None, true), "{raw}");
        }
        for raw in [
            "file:///etc/passwd",
            "rein://pair?x=1",
            "asset://localhost/x",
            "ipc://localhost/cmd",
            "ftp://example.com/",
            "javascript:alert(1)",
        ] {
            assert!(!allowed(&url(raw), None, true), "{raw}");
        }
    }

    #[test]
    fn a_top_level_page_that_is_not_the_app_never_stays() {
        for raw in [
            "rein-preview://localhost/0123abcd",
            "http://rein-preview.localhost/0123abcd",
            "https://example.com/",
            "http://127.0.0.1:5173/",
            "http://tauri.localhost.example.com/",
            "tauri://elsewhere/",
            "data:text/html,<p>x</p>",
            "about:srcdoc",
        ] {
            assert!(!stays(&url(raw), Some(&dev())), "{raw}");
        }
        // The dev server counts only when one is configured.
        assert!(!stays(&url("http://127.0.0.1:1420/"), None));
        assert!(stays(&url("http://127.0.0.1:1420/x"), Some(&dev())));
    }

    #[test]
    fn the_platform_origin_is_the_app() {
        assert!(stays(&app_origin(), None));
        assert_eq!(HOOK_SEES_FRAMES, !cfg!(windows));
    }
}
