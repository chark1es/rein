//! Recovery when the main window's web content process dies (ADR-220).
//!
//! The page runs in a process of its own (WebKit's `WebContent` /
//! `WebKitWebProcess`, WebView2's renderer). When that process crashes, runs
//! out of memory or is killed, the window goes blank. rein keeps running in
//! the tray, so the next "show window" would reveal a dead page that only
//! Quit and relaunch fixes.
//!
//! Each platform's hook reports the death here, and one policy decides
//! ([`ReloadPolicy`], t3code #37240 / #20300): reload after
//! [`RELOAD_DELAY`]; past [`RELOADS_PER_WINDOW`] reloads in
//! [`RELOAD_WINDOW`], wait until the oldest leaves the window, and meanwhile
//! show a quiet page that says the window is recovering instead of a blank
//! one. It always reloads in the end: a window is never left dead.
//!
//! - macOS: Tauri's `on_web_content_process_terminate` builder hook (its
//!   default reloads at once, with no delay or budget).
//! - Windows: WebView2's `ProcessFailed` event, for a renderer that exited or
//!   stopped answering. A browser process that exited takes the whole view
//!   with it; only a relaunch brings that back.
//! - Linux: WebKitGTK's `web-process-terminated` signal.
//!
//! The reload loads the URL `daemon::bootstrap` built (the UI with its daemon
//! endpoint), never the page's current URL, which the view rewrites as it
//! routes. Browser tabs (ADR-148) keep Tauri's own behaviour.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use crate::diagnostics;

/// How long after a death the page is reloaded.
pub const RELOAD_DELAY: Duration = Duration::from_secs(1);

/// The window [`RELOADS_PER_WINDOW`] counts reloads in.
pub const RELOAD_WINDOW: Duration = Duration::from_secs(60);

/// Reloads allowed in any [`RELOAD_WINDOW`] before the next one waits.
pub const RELOADS_PER_WINDOW: usize = 3;

/// The quiet page shown while a window that keeps crashing waits for its
/// next reload (`apps/ui/public/recovering.html`).
pub const RECOVERING_PAGE: &str = "/recovering.html";

/// What to do about one death of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recovery {
    /// When to reload the page.
    pub reload_at: Instant,
    /// Whether the page crashed so often that the reload waits: show the
    /// recovering page until then.
    pub show_recovering: bool,
}

/// When to reload the main page after its process died.
#[derive(Debug, Default)]
pub struct ReloadPolicy {
    /// When each recent reload was scheduled for, oldest first.
    recent: VecDeque<Instant>,
    /// A reload is scheduled and has not run yet.
    pending: bool,
}

impl ReloadPolicy {
    /// The page's process died at `now`. `None` when a reload is already
    /// scheduled: that one brings the page back.
    pub fn on_death(&mut self, now: Instant) -> Option<Recovery> {
        if self.pending {
            return None;
        }
        while self
            .recent
            .front()
            .is_some_and(|oldest| now.saturating_duration_since(*oldest) >= RELOAD_WINDOW)
        {
            self.recent.pop_front();
        }
        let mut reload_at = now + RELOAD_DELAY;
        let mut show_recovering = false;
        if self.recent.len() >= RELOADS_PER_WINDOW {
            let oldest_counted = self.recent[self.recent.len() - RELOADS_PER_WINDOW];
            let free_at = oldest_counted + RELOAD_WINDOW;
            if free_at > reload_at {
                reload_at = free_at;
                show_recovering = true;
            }
        }
        self.recent.push_back(reload_at);
        self.pending = true;
        Some(Recovery {
            reload_at,
            show_recovering,
        })
    }

    /// The scheduled reload ran.
    pub fn reloaded(&mut self) {
        self.pending = false;
    }
}

/// The shell's policy and the URL to reload.
#[derive(Default)]
pub struct RendererState {
    policy: Mutex<ReloadPolicy>,
    boot_url: Mutex<Option<tauri::Url>>,
    /// A relaunch for a dead WebView2 browser process was asked for.
    #[cfg_attr(not(windows), allow(dead_code))]
    relaunching: std::sync::atomic::AtomicBool,
}

impl RendererState {
    /// Remembers the URL `daemon::bootstrap` loaded, for reloads.
    pub fn set_boot_url(&self, url: tauri::Url) {
        *lock(&self.boot_url) = Some(url);
    }
}

/// The recovering page on the same origin as `boot`, with no query: the
/// endpoint's token never goes to it.
pub fn recovering_url(boot: &tauri::Url) -> tauri::Url {
    let mut url = boot.clone();
    url.set_path(RECOVERING_PAGE);
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// The main page's process died (`what` says how, for the log): reload it
/// as the policy says.
pub fn on_main_death(app: &AppHandle, what: &str) {
    let Some(state) = app.try_state::<RendererState>() else {
        return;
    };
    let Some(recovery) = lock(&state.policy).on_death(Instant::now()) else {
        diagnostics::warn(&format!(
            "the window's page ended again ({what}); a reload is already scheduled"
        ));
        return;
    };
    let wait = recovery
        .reload_at
        .saturating_duration_since(Instant::now());
    diagnostics::warn(&format!(
        "the window's page ended ({what}); reloading it in {} s",
        wait.as_secs_f32().ceil()
    ));
    let boot = lock(&state.boot_url).clone();
    if recovery.show_recovering
        && let (Some(view), Some(boot)) = (crate::main_view::webview(app), boot.as_ref())
        && let Err(error) = view.navigate(recovering_url(boot))
    {
        diagnostics::warn(&format!("could not show the recovering page: {error}"));
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rein-reload".to_owned())
        .spawn(move || {
            std::thread::sleep(wait);
            reload_main(&app, boot);
        });
    if let Err(error) = spawned {
        diagnostics::warn(&format!("could not schedule the window's reload: {error}"));
        lock(&state.policy).reloaded();
    }
}

fn reload_main(app: &AppHandle, boot: Option<tauri::Url>) {
    if let Some(state) = app.try_state::<RendererState>() {
        lock(&state.policy).reloaded();
    }
    let Some(view) = crate::main_view::webview(app) else {
        diagnostics::warn("the main window is gone; not reloading it");
        return;
    };
    // Before bootstrap loaded the UI there is nothing better than a reload.
    let reloaded = match boot {
        Some(url) => view.navigate(url),
        None => view.reload(),
    };
    match reloaded {
        Ok(()) => diagnostics::info("reloaded the window's page"),
        Err(error) => diagnostics::warn(&format!("could not reload the window's page: {error}")),
    }
}

/// macOS: Tauri's builder hook, for every webview. The main page goes
/// through the policy; a browser tab is reloaded at once, as Tauri's own
/// default does.
#[cfg(target_os = "macos")]
pub fn on_web_content_process_terminate(webview: &tauri::Webview) {
    if crate::main_view::allowed(webview.label()) {
        on_main_death(webview.app_handle(), "web content process terminated");
    } else if let Err(error) = webview.reload() {
        diagnostics::warn(&format!("could not reload a browser tab: {error}"));
    }
}

/// Windows and Linux: listens to the main view's process deaths. macOS uses
/// [`on_web_content_process_terminate`] instead.
pub fn watch(app: &AppHandle) {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let Some(view) = crate::main_view::webview(app) else {
            diagnostics::warn("the main window is missing; not watching its page");
            return;
        };
        let handle = app.clone();
        if let Err(error) = view.with_webview(move |platform| attach(platform, handle)) {
            diagnostics::warn(&format!("could not watch the window's page: {error}"));
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = app;
}

#[cfg(windows)]
fn attach(platform: tauri::webview::PlatformWebview, app: AppHandle) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    };
    use webview2_com::ProcessFailedEventHandler;

    let attached = (|| -> windows::core::Result<()> {
        // SAFETY: COM calls on the main view's live controller, on the main
        // thread `with_webview` runs this on.
        unsafe {
            let core = platform.controller().CoreWebView2()?;
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                    on_main_death(&app, "renderer process exited");
                } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
                    on_main_death(&app, "renderer stopped responding");
                } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                    // The whole view is gone; a reload cannot reach it.
                    let first = app.try_state::<RendererState>().is_some_and(|state| {
                        !state
                            .relaunching
                            .swap(true, std::sync::atomic::Ordering::SeqCst)
                    });
                    if first {
                        diagnostics::warn("the window's browser process exited; relaunching rein");
                        app.request_restart();
                    }
                }
                // Frame, GPU and utility processes recover on their own.
                Ok(())
            }));
            let mut token = 0_i64;
            core.add_ProcessFailed(&handler, &mut token)
        }
    })();
    if let Err(error) = attached {
        diagnostics::warn(&format!("could not watch the window's page: {error}"));
    }
}

#[cfg(target_os = "linux")]
fn attach(platform: tauri::webview::PlatformWebview, app: AppHandle) {
    use webkit2gtk::{WebProcessTerminationReason, WebViewExt};

    platform
        .inner()
        .connect_web_process_terminated(move |_, reason| match reason {
            // rein never ends the process itself; WebKit does so on purpose.
            WebProcessTerminationReason::TerminatedByApi => {}
            WebProcessTerminationReason::ExceededMemoryLimit => {
                on_main_death(&app, "web process exceeded its memory limit");
            }
            _ => on_main_death(&app, "web process crashed"),
        });
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_death_reloads_after_a_short_delay() {
        let now = Instant::now();
        let mut policy = ReloadPolicy::default();
        assert_eq!(
            policy.on_death(now),
            Some(Recovery {
                reload_at: now + RELOAD_DELAY,
                show_recovering: false,
            })
        );
    }

    #[test]
    fn a_second_death_before_the_reload_schedules_nothing_more() {
        let now = Instant::now();
        let mut policy = ReloadPolicy::default();
        assert!(policy.on_death(now).is_some());
        assert_eq!(policy.on_death(now + Duration::from_millis(10)), None);
        policy.reloaded();
        assert!(policy.on_death(now + Duration::from_secs(2)).is_some());
    }

    #[test]
    fn a_page_that_keeps_crashing_waits_for_the_window_and_is_never_left_dead() {
        // t3code #37240's repro: four crashes in a row.
        let start = Instant::now();
        let mut policy = ReloadPolicy::default();
        let mut now = start;
        let mut last = None;
        for _ in 0..RELOADS_PER_WINDOW {
            let recovery = policy.on_death(now).expect("a reload");
            assert!(!recovery.show_recovering);
            policy.reloaded();
            now = recovery.reload_at + Duration::from_millis(100);
            last = Some(recovery.reload_at);
        }
        let fourth = policy.on_death(now).expect("still reloaded, later");
        assert!(fourth.show_recovering, "a quiet page while it waits");
        assert_eq!(fourth.reload_at, start + RELOAD_DELAY + RELOAD_WINDOW);
        assert!(fourth.reload_at > last.unwrap());
        policy.reloaded();
        // Long after, the old crashes no longer count.
        let later = start + RELOAD_WINDOW * 5;
        let recovery = policy.on_death(later).unwrap();
        assert_eq!(recovery.reload_at, later + RELOAD_DELAY);
        assert!(!recovery.show_recovering);
    }

    #[test]
    fn the_recovering_page_never_carries_the_endpoint() {
        // Built at runtime: never a token-shaped literal.
        let token: String = std::iter::repeat_n('t', 12).collect();
        let boot = tauri::Url::parse(&format!(
            "tauri://localhost/?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token={token}#x"
        ))
        .unwrap();
        let page = recovering_url(&boot);
        assert_eq!(page.as_str(), "tauri://localhost/recovering.html");
        let dev = tauri::Url::parse("http://127.0.0.1:1420/thread/1?token=t").unwrap();
        assert_eq!(
            recovering_url(&dev).as_str(),
            "http://127.0.0.1:1420/recovering.html"
        );
    }
}
