//! The built-in browser's tabs (ADR-148).
//!
//! Each tab is a child webview of the main window, labelled `browser-<id>`,
//! placed over the right panel's Browser tab by the view (`browser_layout`).
//! Only macOS and Windows have them: Tauri 2.12 packs a Linux child webview
//! into the window's `GtkBox`, where it cannot be placed, and building the
//! main view as a child there drops its edge resizing (see ADR-148). On Linux
//! `browser_capabilities` says so and every other command refuses.
//!
//! What keeps a page away from rein:
//!
//! - A tab loads only what [`crate::browser_url`] allows: `http:`/`https:` on
//!   any origin but the app's own, and `about:blank`. Tauri treats the app's
//!   own origin and the shell's schemes as local; a page there could reach
//!   the shell's commands, so it never loads one. A page's own navigation to
//!   anything else (a `file:` link, `javascript:`) is cancelled.
//! - The shell's commands answer the main webview only ([`crate::main_view::only_main`]),
//!   the capability is bound to the `main` webview, not the window, and
//!   events go to `main` alone, so a tab can neither call nor overhear rein.
//! - Storage is the browser's own: a profile folder (Windows) or data store
//!   (macOS 14+) apart from the app's, or none at all for an agent's tab or
//!   an older macOS, which use a non-persistent store.
//! - Downloads are refused, a page cannot open windows (a popup becomes a new
//!   tab the view decides on), and files dropped on a page never reach Tauri.

use std::collections::HashSet;
use std::sync::Mutex;
#[cfg(any(target_os = "macos", windows))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
#[cfg(any(target_os = "macos", windows))]
use tauri::{Emitter, EventTarget, Manager};

#[cfg(any(target_os = "macos", windows))]
use crate::browser_url;

/// Tabs one app may hold open at once.
#[cfg(any(target_os = "macos", windows))]
const MAX_TABS: usize = 12;

/// How long a script may take before its answer is given up on.
#[cfg(any(target_os = "macos", windows))]
const EVAL_WAIT: Duration = Duration::from_secs(5);

/// Largest script the view may run in a tab, in bytes.
#[cfg(any(target_os = "macos", windows))]
const MAX_SCRIPT: usize = 256 * 1024;

/// The event the view hears a tab's news on.
#[cfg(any(target_os = "macos", windows))]
pub const EVENT: &str = "rein://browser";

/// The open tabs, by id.
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct Browsers {
    tabs: Mutex<HashSet<String>>,
}

/// Where a tab's page sits, in the main view's CSS pixels.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct Layout {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Page zoom (a viewport preset larger than the panel shrinks the page).
    pub zoom: f64,
    pub visible: bool,
}

/// What this shell's browser can do.
#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub supported: bool,
    /// Whether `browser_screenshot` works here.
    pub screenshots: bool,
}

/// News about a tab, sent to the main view only.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum TabEvent {
    /// A page started loading.
    Loading {
        tab: String,
        url: String,
    },
    /// A page finished loading.
    Loaded {
        tab: String,
        url: String,
    },
    Title {
        tab: String,
        title: String,
    },
    /// The page asked for a new window; the view may open a tab for it.
    NewWindow {
        tab: String,
        url: String,
    },
    /// A navigation was cancelled because a tab never loads that URL.
    Blocked {
        tab: String,
        url: String,
        reason: String,
    },
}

#[tauri::command]
pub fn browser_capabilities() -> Capabilities {
    Capabilities {
        supported: cfg!(any(target_os = "macos", windows)),
        screenshots: cfg!(any(target_os = "macos", windows)),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn unsupported<T>() -> Result<T, String> {
    Err("the built-in browser is not available on this system".into())
}

#[cfg(any(target_os = "macos", windows))]
fn emit<R: Runtime>(app: &AppHandle<R>, event: TabEvent) {
    let _ = app.emit_to(EventTarget::webview(crate::main_view::MAIN), EVENT, event);
}

/// The dev server the main view loads from, in a dev build only.
#[cfg(any(target_os = "macos", windows))]
fn dev_origin<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::Url> {
    if tauri::is_dev() {
        app.config().build.dev_url.clone()
    } else {
        None
    }
}

#[cfg(any(target_os = "macos", windows))]
fn checked<R: Runtime>(app: &AppHandle<R>, raw: &str) -> Result<tauri::Url, String> {
    browser_url::check(raw, dev_origin(app).as_ref())
        .map_err(|refused| format!("refused:{}", refused.code()))
}

#[cfg(any(target_os = "macos", windows))]
fn tab_webview<R: Runtime>(app: &AppHandle<R>, tab: &str) -> Result<tauri::Webview<R>, String> {
    if !browser_url::valid_tab_id(tab) {
        return Err("that is not a tab id".into());
    }
    app.get_webview(&browser_url::label(tab))
        .ok_or_else(|| "that tab is closed".into())
}

/// The macOS major version, for the data store rule below.
#[cfg(target_os = "macos")]
fn macos_major() -> isize {
    objc2_foundation::NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
}

/// The browser's own persistent storage, apart from the app's.
#[cfg(any(target_os = "macos", windows))]
fn with_profile<R: Runtime>(
    app: &AppHandle<R>,
    builder: tauri::webview::WebviewBuilder<R>,
) -> tauri::webview::WebviewBuilder<R> {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        // A named data store needs macOS 14; before it WebKit would fall back
        // to the app's own store, so an older Mac browses without keeping
        // anything instead.
        if macos_major() >= 14 {
            builder.data_store_identifier(PROFILE_STORE)
        } else {
            builder.incognito(true)
        }
    }
    #[cfg(windows)]
    {
        match app.path().app_local_data_dir() {
            Ok(dir) => builder.data_directory(dir.join("browser").join("default")),
            Err(_) => builder.incognito(true),
        }
    }
}

/// The macOS data store the browser's default profile keeps its pages' data
/// in: a fixed identifier of its own, never the app's default store.
#[cfg(target_os = "macos")]
const PROFILE_STORE: [u8; 16] = [
    0x72, 0x65, 0x69, 0x6e, 0x2d, 0x62, 0x72, 0x6f, 0x77, 0x73, 0x65, 0x72, 0x2d, 0x70, 0x31, 0x01,
];

/// Opens a tab on `url`, placed at `layout`. `ephemeral` keeps nothing
/// (an agent's tab); otherwise the browser's own profile is used.
#[tauri::command]
pub async fn browser_open<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    tab: String,
    url: String,
    ephemeral: bool,
    layout: Layout,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        use tauri::WebviewUrl;
        use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};

        if !browser_url::valid_tab_id(&tab) {
            return Err("that is not a tab id".into());
        }
        let url = checked(&app, &url)?;
        let label = browser_url::label(&tab);
        {
            let mut tabs = state.tabs.lock().unwrap_or_else(|p| p.into_inner());
            if tabs.contains(&tab) || app.get_webview(&label).is_some() {
                return Err("that tab is already open".into());
            }
            if tabs.len() >= MAX_TABS {
                return Err(format!("at most {MAX_TABS} tabs can be open"));
            }
            tabs.insert(tab.clone());
        }
        let window = match crate::main_view::window(&app) {
            Some(window) => window,
            None => {
                forget(&state, &tab);
                return Err("the main window is missing".into());
            }
        };

        let nav_app = app.clone();
        let nav_tab = tab.clone();
        let popup_app = app.clone();
        let popup_tab = tab.clone();
        let load_tab = tab.clone();
        let title_tab = tab.clone();
        let dev = dev_origin(&app);
        let mut builder = WebviewBuilder::new(&label, WebviewUrl::External(url))
            .on_navigation(move |target| {
                match browser_url::check_url(target.clone(), dev.as_ref()) {
                    Ok(_) => true,
                    Err(refused) => {
                        emit(
                            &nav_app,
                            TabEvent::Blocked {
                                tab: nav_tab.clone(),
                                url: target.to_string(),
                                reason: refused.code().to_owned(),
                            },
                        );
                        false
                    }
                }
            })
            .on_new_window(move |target, _features| {
                emit(
                    &popup_app,
                    TabEvent::NewWindow {
                        tab: popup_tab.clone(),
                        url: target.to_string(),
                    },
                );
                NewWindowResponse::Deny
            })
            .on_download(|_webview, _event| false)
            .on_page_load(move |webview, payload| {
                let url = payload.url().to_string();
                let tab = load_tab.clone();
                let event = match payload.event() {
                    PageLoadEvent::Started => TabEvent::Loading { tab, url },
                    PageLoadEvent::Finished => TabEvent::Loaded { tab, url },
                };
                emit(webview.app_handle(), event);
            })
            .on_document_title_changed(move |webview, title| {
                emit(
                    webview.app_handle(),
                    TabEvent::Title {
                        tab: title_tab.clone(),
                        title,
                    },
                );
            })
            .disable_drag_drop_handler()
            .zoom_hotkeys_enabled(false);
        builder = if ephemeral {
            builder.incognito(true)
        } else {
            with_profile(&app, builder)
        };

        let (position, size) = placement(&layout);
        match window.add_child(builder, position, size) {
            Ok(webview) => {
                apply_layout(&webview, &layout);
                Ok(())
            }
            Err(error) => {
                forget(&state, &tab);
                Err(format!("could not open the tab: {error}"))
            }
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state, tab, url, ephemeral, layout);
        unsupported()
    }
}

#[cfg(any(target_os = "macos", windows))]
fn forget(state: &Browsers, tab: &str) {
    state
        .tabs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(tab);
}

/// A layout's position and size, at least one pixel each way.
#[cfg(any(target_os = "macos", windows))]
fn placement(layout: &Layout) -> (tauri::LogicalPosition<f64>, tauri::LogicalSize<f64>) {
    fn finite(value: f64) -> f64 {
        if value.is_finite() { value } else { 0.0 }
    }
    (
        tauri::LogicalPosition::new(finite(layout.x).max(0.0), finite(layout.y).max(0.0)),
        tauri::LogicalSize::new(
            finite(layout.width).max(1.0),
            finite(layout.height).max(1.0),
        ),
    )
}

#[cfg(any(target_os = "macos", windows))]
fn apply_layout<R: Runtime>(webview: &tauri::Webview<R>, layout: &Layout) {
    let (position, size) = placement(layout);
    let _ = webview.set_position(position);
    let _ = webview.set_size(size);
    let zoom = if layout.zoom.is_finite() {
        layout.zoom.clamp(0.25, 1.0)
    } else {
        1.0
    };
    let _ = webview.set_zoom(zoom);
    if layout.visible {
        let _ = webview.show();
    } else {
        let _ = webview.hide();
    }
}

/// Places, sizes, zooms and shows or hides a tab.
#[tauri::command]
pub fn browser_layout<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
    layout: Layout,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        apply_layout(&tab_webview(&app, &tab)?, &layout);
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, layout);
        unsupported()
    }
}

/// Loads `url` in a tab.
#[tauri::command]
pub fn browser_navigate<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
    url: String,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let webview = tab_webview(&app, &tab)?;
        let url = checked(&app, &url)?;
        webview.navigate(url).map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, url);
        unsupported()
    }
}

/// Goes back (`-1`) or forward (`1`) in a tab's history.
#[tauri::command]
pub fn browser_go<R: Runtime>(app: AppHandle<R>, tab: String, step: i8) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let step = match step {
            -1 => -1,
            1 => 1,
            _ => return Err("a step is -1 or 1".into()),
        };
        tab_webview(&app, &tab)?
            .eval(format!("history.go({step})"))
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, step);
        unsupported()
    }
}

#[tauri::command]
pub fn browser_reload<R: Runtime>(app: AppHandle<R>, tab: String) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        tab_webview(&app, &tab)?
            .reload()
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab);
        unsupported()
    }
}

/// Gives a tab the keyboard.
#[tauri::command]
pub fn browser_focus<R: Runtime>(app: AppHandle<R>, tab: String) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        tab_webview(&app, &tab)?
            .set_focus()
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab);
        unsupported()
    }
}

/// Runs one of the view's scripts (the element picker, the accessibility
/// snapshot, an agent's click or typing) in a tab and answers with its
/// result as JSON text. The script must return a JSON-serialisable value
/// synchronously; the view's scripts catch their own errors and return them
/// as values, because a thrown error comes back as nothing on Windows.
#[tauri::command]
pub async fn browser_eval<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
    script: String,
) -> Result<String, String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        if script.len() > MAX_SCRIPT {
            return Err(format!("a script may be at most {MAX_SCRIPT} bytes"));
        }
        let webview = tab_webview(&app, &tab)?;
        let (send, answer) = tokio::sync::oneshot::channel::<String>();
        let send = Mutex::new(Some(send));
        webview
            .eval_with_callback(script, move |result| {
                if let Some(send) = send.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = send.send(result);
                }
            })
            .map_err(|error| error.to_string())?;
        match tokio::time::timeout(EVAL_WAIT, answer).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(_)) => Err("the tab closed".into()),
            Err(_) => Err("the page did not answer in time".into()),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, script);
        unsupported()
    }
}

/// A PNG of what a tab shows, at the screen's resolution.
#[tauri::command]
pub async fn browser_screenshot<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
) -> Result<tauri::ipc::Response, String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let webview = tab_webview(&app, &tab)?;
        let png = crate::browser_capture::capture(&webview).await?;
        Ok(tauri::ipc::Response::new(png))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab);
        unsupported()
    }
}

#[tauri::command]
pub fn browser_close<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    tab: String,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        forget(&state, &tab);
        if let Ok(webview) = tab_webview(&app, &tab) {
            webview.close().map_err(|error| error.to_string())?;
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state, tab);
        Ok(())
    }
}

/// Closes every tab: the view calls it when it starts, so a reload or an
/// interface update never leaves a page it no longer knows about.
#[tauri::command]
pub fn browser_close_all<R: Runtime>(app: AppHandle<R>, state: tauri::State<'_, Browsers>) {
    close_all(&app, &state);
}

/// Closes every browser tab (also before the app exits, so the main window is
/// a plain webview window again when its state is saved).
pub fn close_all<R: Runtime>(app: &AppHandle<R>, state: &Browsers) {
    #[cfg(any(target_os = "macos", windows))]
    {
        let tabs: Vec<String> = state
            .tabs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .collect();
        for tab in tabs {
            if let Some(webview) = app.get_webview(&browser_url::label(&tab)) {
                let _ = webview.close();
            }
        }
        // A tab the record lost (it never should) is closed by its label.
        for (label, webview) in app.webviews() {
            if browser_url::tab_of(&label).is_some() {
                let _ = webview.close();
            }
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state);
    }
}
