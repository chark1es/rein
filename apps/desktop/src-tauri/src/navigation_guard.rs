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
//! - **When a page commits** ([`on_started`]). Tauri reports page loads for
//!   the top-level page only, so a top-level page that is not the app's own
//!   is replaced by the app's boot page (the URL `daemon::bootstrap` loaded,
//!   with its daemon endpoint). On macOS and Linux this narrows the gap the
//!   frame rule leaves, but only on a best-effort basis: wry reports
//!   `Started` when the page *commits*, so the foreign document is already
//!   live and its scripts run until the replacement commits. It fails
//!   closed: a second foreign page within [`RETURN_BACKOFF`] of a return is
//!   replaced with `about:blank` at once, and the return to the app is
//!   scheduled for when the backoff ends, so no foreign page is ever left in
//!   the view. The structural fix is binding app commands to the app's
//!   origin (Tauri capability `remote` / AppManifest scopes), a follow-up.
//!
//! A window that shows one conversation runs the app's page too, with the
//! keychain among its commands, so the same rule holds there; a foreign page
//! that still commits closes that window instead of returning it.
//!
//! Browser tabs are separate webviews with their own policy (ADR-148); this
//! guard ignores them.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::plugin::{Builder, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Runtime, Url};

use crate::{conversation_windows, diagnostics, main_view};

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

/// The app's own pages: its packaged origin (`tauri://localhost`, and on
/// Windows `http(s)://tauri.localhost`), the dev server in a debug build,
/// and an empty page. Elsewhere `http://tauri.localhost` is whatever listens
/// on loopback port 80, so it is not the app.
fn is_app(url: &Url, dev: Option<&Url>) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let packaged = match url.scheme() {
        "tauri" => host.as_deref() == Some("localhost"),
        "http" | "https" => cfg!(windows) && host.as_deref() == Some("tauri.localhost"),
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

/// What the guard does when a top-level page commits in the main view.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// The app's own page: nothing to do.
    Stay,
    /// A foreign page: replace it with the app's boot page now.
    Home,
    /// A foreign page soon after a return: replace it with `about:blank` now
    /// and return to the app after `home_in`, when the backoff ends. Never
    /// "do nothing", which would leave the foreign page in the view.
    Blank {
        /// How long until the backoff since the last return ends.
        home_in: Duration,
    },
}

/// The guard's decision for a top-level page `url` that committed at `now`,
/// when the last return to the app was at `last`.
pub fn on_started(url: &Url, dev: Option<&Url>, last: Option<Instant>, now: Instant) -> Action {
    if stays(url, dev) {
        return Action::Stay;
    }
    match last {
        Some(at) if now.saturating_duration_since(at) < RETURN_BACKOFF => Action::Blank {
            home_in: RETURN_BACKOFF - now.saturating_duration_since(at),
        },
        _ => Action::Home,
    }
}

/// Where a return goes: the URL bootstrap loaded (it keeps the daemon
/// endpoint and WSL query, ADR-179/220) when it is the app's own, else the
/// dev server in a debug build, else the packaged origin.
pub fn home(boot: Option<&Url>, dev: Option<&Url>) -> Url {
    match boot {
        Some(boot) if is_app(boot, dev) && boot.as_str() != "about:blank" => boot.clone(),
        _ => dev.cloned().unwrap_or_else(app_origin),
    }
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

/// The guard's memory: when it last returned to the app, and whether a
/// return is already scheduled for when the backoff ends.
#[derive(Default)]
struct GuardState {
    last_return: Option<Instant>,
    return_scheduled: bool,
}

fn lock(state: &Mutex<GuardState>) -> std::sync::MutexGuard<'_, GuardState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The URL to return the main view to.
fn home_for<R: Runtime>(webview: &tauri::Webview<R>, dev: Option<&Url>) -> Url {
    use tauri::Manager as _;
    let boot = webview
        .app_handle()
        .try_state::<crate::renderer::RendererState>()
        .and_then(|state| state.boot_url());
    home(boot.as_ref(), dev)
}

fn go<R: Runtime>(webview: &tauri::Webview<R>, url: Url, what: &str) {
    if let Err(error) = webview.navigate(url) {
        diagnostics::warn(&format!("could not {what}: {error}"));
    }
}

/// The plugin that guards the main view.
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    let state: Arc<Mutex<GuardState>> = Arc::default();
    Builder::new("rein-navigation-guard")
        .on_navigation(|webview, url| {
            let conversation = conversation_windows::is_conversation(webview.label());
            if webview.label() != main_view::MAIN && !conversation {
                return true;
            }
            let ok = allowed(url, dev_origin(webview).as_ref(), HOOK_SEES_FRAMES);
            if !ok {
                diagnostics::warn(&format!(
                    "the {} view refused to navigate to {}",
                    if conversation { "conversation" } else { "main" },
                    origin_label(url)
                ));
            }
            ok
        })
        .on_page_load(move |webview, payload| {
            if conversation_windows::is_conversation(webview.label()) {
                if payload.event() == PageLoadEvent::Started
                    && !stays(payload.url(), dev_origin(webview).as_ref())
                {
                    diagnostics::warn(&format!(
                        "a conversation window started loading {}; closing it",
                        origin_label(payload.url())
                    ));
                    let _ = webview.window().destroy();
                }
                return;
            }
            if webview.label() != main_view::MAIN || payload.event() != PageLoadEvent::Started {
                return;
            }
            let dev = dev_origin(webview);
            let now = Instant::now();
            let (action, schedule) = {
                let mut guard = lock(&state);
                let action = on_started(payload.url(), dev.as_ref(), guard.last_return, now);
                let schedule = match action {
                    Action::Stay => false,
                    Action::Home => {
                        guard.last_return = Some(now);
                        false
                    }
                    Action::Blank { .. } => !std::mem::replace(&mut guard.return_scheduled, true),
                };
                (action, schedule)
            };
            match action {
                Action::Stay => {}
                Action::Home => {
                    diagnostics::warn(&format!(
                        "the main view started loading {}; returning to the app",
                        origin_label(payload.url())
                    ));
                    go(
                        webview,
                        home_for(webview, dev.as_ref()),
                        "return the main view to the app",
                    );
                }
                Action::Blank { home_in } => {
                    diagnostics::warn(&format!(
                        "the main view started loading {} again; blanking it until it can return to the app",
                        origin_label(payload.url())
                    ));
                    go(
                        webview,
                        Url::parse("about:blank").expect("about:blank is a URL"),
                        "blank the main view",
                    );
                    if schedule {
                        let webview = webview.clone();
                        let shared = Arc::clone(&state);
                        let spawned = std::thread::Builder::new()
                            .name("rein-navigation-return".to_owned())
                            .spawn(move || {
                                std::thread::sleep(home_in);
                                {
                                    let mut guard = lock(&shared);
                                    guard.return_scheduled = false;
                                    guard.last_return = Some(Instant::now());
                                }
                                let dev = dev_origin(&webview);
                                go(
                                    &webview,
                                    home_for(&webview, dev.as_ref()),
                                    "return the main view to the app",
                                );
                            });
                        if let Err(error) = spawned {
                            lock(&state).return_scheduled = false;
                            diagnostics::warn(&format!(
                                "could not schedule the main view's return to the app: {error}"
                            ));
                        }
                    }
                }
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
            let windows: &[&str] = if cfg!(windows) {
                &[
                    "http://tauri.localhost/",
                    "https://tauri.localhost/recovering.html",
                ]
            } else {
                &[]
            };
            for raw in [
                "tauri://localhost/",
                "tauri://localhost/index.html?daemon=ws%3A%2F%2F127.0.0.1%3A1%2Fws",
                "about:blank",
            ]
            .iter()
            .chain(windows)
            {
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
        // Off Windows, `tauri.localhost` over http(s) is a loopback server.
        if !cfg!(windows) {
            for raw in ["http://tauri.localhost/", "https://tauri.localhost/x"] {
                assert!(!stays(&url(raw), Some(&dev())), "{raw}");
                assert!(!allowed(&url(raw), Some(&dev()), false), "{raw}");
            }
        }
        // The dev server counts only when one is configured.
        assert!(!stays(&url("http://127.0.0.1:1420/"), None));
        assert!(stays(&url("http://127.0.0.1:1420/x"), Some(&dev())));
    }

    #[test]
    fn a_foreign_page_returns_home_and_a_second_one_soon_after_is_blanked() {
        let early = Instant::now();
        let t0 = early + RETURN_BACKOFF * 2;
        let foreign = url("https://evil.example/a");
        assert_eq!(on_started(&foreign, None, None, t0), Action::Home);
        assert_eq!(on_started(&foreign, None, Some(early), t0), Action::Home);
        // Page A committed and the guard returned at t0; A's script swapped
        // in B before home committed. B must never be left in the view.
        let b = url("rein-preview://localhost/0123abcd");
        let soon = t0 + Duration::from_millis(500);
        assert_eq!(
            on_started(&b, None, Some(t0), soon),
            Action::Blank {
                home_in: RETURN_BACKOFF - Duration::from_millis(500)
            }
        );
        assert_eq!(
            on_started(&b, None, Some(t0), t0 + RETURN_BACKOFF),
            Action::Home
        );
        // A clock that reads earlier than the last return still fails closed.
        assert!(matches!(
            on_started(&b, None, Some(soon), t0),
            Action::Blank { .. }
        ));
    }

    #[test]
    fn the_app_and_the_blank_page_always_stay() {
        let t0 = Instant::now();
        for raw in [
            "tauri://localhost/?daemon=ws%3A%2F%2F127.0.0.1%3A1%2Fws",
            app_origin().as_str(),
            "about:blank",
        ] {
            assert_eq!(on_started(&url(raw), None, Some(t0), t0), Action::Stay);
            assert_eq!(on_started(&url(raw), None, None, t0), Action::Stay);
        }
        assert_eq!(
            on_started(&url("http://127.0.0.1:1420/x"), Some(&dev()), Some(t0), t0),
            Action::Stay
        );
    }

    #[test]
    fn a_return_keeps_the_boot_query() {
        let boot = url("tauri://localhost/?daemon=ws%3A%2F%2F127.0.0.1%3A4711%2Fws&wsl_primary=1");
        assert_eq!(home(Some(&boot), None), boot);
        let dev_boot = url("http://127.0.0.1:1420/?daemon=ws%3A%2F%2F127.0.0.1%3A9%2Fws");
        assert_eq!(home(Some(&dev_boot), Some(&dev())), dev_boot);
        // Unset: the origin.
        assert_eq!(home(None, None), app_origin());
        assert_eq!(home(None, Some(&dev())), dev());
        // A boot URL that is not the app's own is never a return target.
        assert_eq!(
            home(Some(&url("https://evil.example/")), None),
            app_origin()
        );
        assert_eq!(home(Some(&url("about:blank")), None), app_origin());
    }

    #[test]
    fn the_platform_origin_is_the_app() {
        assert!(stays(&app_origin(), None));
        assert_eq!(HOOK_SEES_FRAMES, !cfg!(windows));
    }
}
