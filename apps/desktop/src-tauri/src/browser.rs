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
//! - Each tab has a navigation policy ([`browser_url::Policy`]) held here and
//!   checked on every top-level navigation, whoever starts it: a thread on
//!   another computer never reaches this desktop's own loopback or private
//!   network except through its forwards, and an agent reaches loopback only
//!   on its thread's listed ports. A refusal is reported (`Blocked`) so the
//!   view can route a listed port through the thread's forward.
//! - The shell's commands answer the main webview only ([`crate::main_view::only_main`]),
//!   and the capability is bound to the `main` webview, not the window. That
//!   capability is what keeps a tab from hearing rein's events: `emit_to`
//!   alone would not, since Tauri's JS filter lets an `Any` listener in every
//!   webview hear it, but a tab may not call `plugin:event|listen` at all.
//! - Storage is the browser's own: a profile folder (Windows) or data store
//!   (macOS 14+) apart from the app's. An agent's tab keeps nothing: a
//!   non-persistent store on macOS, and on Windows a private window in a
//!   data folder of its own that is deleted when the tab closes.
//! - A person's tab saves downloads to the Downloads folder under a name made
//!   safe, from addresses its policy allows; an agent's tab refuses them, and
//!   the view hears of both (`browser_download.rs`, ADR-259).
//! - A page cannot open windows (a popup becomes a new tab the view decides
//!   on), and files dropped on a page never reach Tauri.
//! - While a page has the keyboard the shell takes only the chords the view
//!   asked for (`browser_keys.rs`, ADR-259); no page script takes part.
//! - Find on page asks the webview itself (`browser_find.rs`, ADR-271); the
//!   view hears whether and how often the text is there, never the page's words.
//! - A dialog an agent's page opens waits for the view's answer
//!   (`browser_dialog.rs`) instead of showing one of the platform's own.
//! - A tab of a thread on another computer may send its loopback names to a
//!   SOCKS listener of the shell (`proxy`, ADR-216, `browser_socks.rs`), so
//!   its pages keep their `localhost` address. WebView2 takes it as browser
//!   arguments; a Mac (14 and later) sets it on the tab's data store before
//!   the tab loads anything, then proves with two probe loads that WebKit
//!   really sends `localhost` and `127.0.0.1` through it, else the tab is
//!   refused (`refused:proxy`) and the view uses a plain forward. A Mac's
//!   proxied tab loads only those two loopback names; the policy sends any
//!   other back to the view as not forwarded, for it to load as `localhost`.
//!   A listener that is gone refuses the tab with `refused:proxy_gone`, which
//!   the view answers by asking for a new one. Such a tab keeps cookies in a
//!   profile of its computer's own.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
#[cfg(any(target_os = "macos", windows))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
#[cfg(any(target_os = "macos", windows))]
use tauri::{Emitter, EventTarget, Manager};

use crate::browser_appearance::Scheme;
use crate::browser_download::Downloads;
#[cfg(any(target_os = "macos", windows))]
use crate::browser_url;
use crate::browser_url::Policy;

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

/// Chords the view may take from a page, at most.
#[cfg(any(target_os = "macos", windows))]
const MAX_KEYS: usize = 64;

/// Largest initialization script a tab may get, in bytes.
#[cfg(any(target_os = "macos", windows))]
const MAX_INIT_SCRIPT: usize = 64 * 1024;

/// What the shell keeps about one open tab.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
struct Tab {
    /// Where the tab's pages may go.
    policy: Policy,
    /// It is an agent's (`ephemeral`), with storage of its own.
    agent: bool,
    /// An agent's tab's own data folder (Windows), deleted when it closes.
    #[cfg_attr(not(windows), allow(dead_code))]
    scratch: Option<std::path::PathBuf>,
    /// The shell is proving the tab's proxy (macOS): its own probe loads go
    /// anywhere and nothing about them reaches the view.
    probing: bool,
    /// The tab started on `about:blank` while its proxy was set (macOS): the
    /// view hears nothing of that page.
    quiet_blank: bool,
}

/// The open tabs, by id.
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct Browsers {
    tabs: Mutex<HashMap<String, Tab>>,
    /// SOCKS listeners whose persistent data store has been proved (macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    proven: Mutex<HashSet<String>>,
    /// One probe at a time: probes of a listener share its results.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    probe_turn: tokio::sync::Mutex<()>,
    downloads: Mutex<Downloads>,
    /// The chords the view takes from a page that has the keyboard, and
    /// whether the keyboard goes back to the view with each (`browser_keys`).
    keys: Mutex<HashMap<String, bool>>,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
impl Browsers {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Tab>> {
        self.tabs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The tab's policy; a tab the record lost allows nothing local.
    fn policy(&self, tab: &str) -> Policy {
        self.lock()
            .get(tab)
            .map(|tab| tab.policy.clone())
            .unwrap_or_default()
    }

    fn downloads(&self) -> std::sync::MutexGuard<'_, Downloads> {
        self.downloads.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn keys(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        self.keys.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether the view takes `chord` from a page, and if so whether the
    /// keyboard goes back to the view with it.
    pub fn wants_key(&self, chord: &str) -> Option<bool> {
        self.keys().get(chord).copied()
    }

    fn probing(&self, tab: &str) -> bool {
        self.lock().get(tab).is_some_and(|tab| tab.probing)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn set_probing(&self, tab: &str, probing: bool) {
        if let Some(open) = self.lock().get_mut(tab) {
            open.probing = probing;
        }
    }

    /// Whether a page-load report about `url` stays in the shell: the
    /// `about:blank` a proxied tab starts on (macOS), until its first real
    /// page, and anything while a probe runs.
    fn quiet(&self, tab: &str, url: &str) -> bool {
        let mut tabs = self.lock();
        let Some(open) = tabs.get_mut(tab) else {
            return false;
        };
        if open.probing {
            return true;
        }
        if !open.quiet_blank {
            return false;
        }
        if url == "about:blank" {
            return true;
        }
        open.quiet_blank = false;
        false
    }

    /// Whether the view hears nothing of the tab's page right now (its
    /// title, say): it is being proved, or still on its first blank page.
    fn hushed(&self, tab: &str) -> bool {
        self.lock()
            .get(tab)
            .is_some_and(|tab| tab.probing || tab.quiet_blank)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn end_quiet(&self, tab: &str) {
        if let Some(open) = self.lock().get_mut(tab) {
            open.quiet_blank = false;
        }
    }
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
    /// Whether an agent's tab can be kept from storing anything: the app
    /// hosts agents' tabs only where it can.
    pub private_tabs: bool,
    /// Whether an agent's page's dialogs wait for an answer
    /// (`browser_dialog`).
    pub dialogs: bool,
    /// Whether an agent's tab can be shown light or dark
    /// (`browser_appearance`).
    pub appearance: bool,
    /// Whether a tab can send its loopback names to a SOCKS listener
    /// (`browser_open`'s `proxy`, ADR-216): WebView2 always, macOS 14 and
    /// later.
    pub socks: bool,
    /// The only loopback names a proxied tab's pages may load, when not all
    /// of them: on a Mac, the two its probe proves. The view loads any other
    /// as `localhost`. Left out where every loopback name goes through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socks_hosts: Option<Vec<&'static str>>,
    /// Whether `browser_find` finds text in a tab's page (ADR-271).
    pub find: bool,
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
    /// A page in an agent's tab opened a dialog, and waits for
    /// `browser_dialog` with this `id`.
    Dialog {
        tab: String,
        id: u64,
        dialog: &'static str,
        message: String,
        default_text: Option<String>,
    },
    /// The page asked for a new window; the view may open a tab for it.
    NewWindow {
        tab: String,
        url: String,
    },
    /// A navigation was cancelled because a tab never loads that URL, or
    /// its policy does not allow it (`not_forwarded`, `private`).
    Blocked {
        tab: String,
        url: String,
        reason: String,
        /// Whether it was the page's own (top-level) navigation: always on
        /// Windows, where only those are asked about; unknown (`None`) on
        /// macOS, which asks about every frame's.
        top: Option<bool>,
    },
    /// The page sent a file. `id` finds a saved one again
    /// (`browser_show_download`).
    Download {
        tab: String,
        state: DownloadState,
        name: String,
        id: Option<u64>,
    },
    /// The person pressed a chord the view takes while the page had the
    /// keyboard (`browser_keys`).
    Key {
        tab: String,
        chord: String,
    },
    /// How many matches the text of `browser_find` has, and which one the page
    /// shows, counted from 1 (Windows).
    #[cfg(windows)]
    Found {
        tab: String,
        current: Option<u32>,
        total: u32,
    },
}

/// What became of a file a page sent.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum DownloadState {
    Saving,
    Saved,
    Failed,
    /// A failure was reported that may have been a refused one's instead, and
    /// nothing since: it may have failed, or still run.
    Unclear,
    /// An agent's tab, an address the tab may not load, or too many at once.
    Refused,
}

#[tauri::command]
pub fn browser_capabilities<R: Runtime>(app: AppHandle<R>) -> Capabilities {
    let _ = &app;
    #[cfg(target_os = "macos")]
    let private_tabs = true;
    #[cfg(windows)]
    let private_tabs = agent_scratch_root(&app).is_some();
    #[cfg(not(any(target_os = "macos", windows)))]
    let private_tabs = false;
    #[cfg(target_os = "macos")]
    let socks = macos_major() >= 14 && crate::browser_proxy::available();
    #[cfg(not(target_os = "macos"))]
    let socks = cfg!(windows);
    Capabilities {
        supported: cfg!(any(target_os = "macos", windows)),
        screenshots: cfg!(any(target_os = "macos", windows)),
        private_tabs,
        dialogs: cfg!(any(target_os = "macos", windows)),
        appearance: cfg!(any(target_os = "macos", windows)),
        socks,
        socks_hosts: (socks && crate::browser_url::PROXY_NAMES_ONLY)
            .then(|| crate::browser_url::PROBED_HOSTS.to_vec()),
        find: cfg!(any(target_os = "macos", windows)),
    }
}

/// Where agents' tabs keep their throwaway data folders (Windows).
#[cfg(windows)]
fn agent_scratch_root<R: Runtime>(app: &AppHandle<R>) -> Option<std::path::PathBuf> {
    let root = app
        .path()
        .app_local_data_dir()
        .ok()?
        .join("browser")
        .join("agent");
    std::fs::create_dir_all(&root).ok()?;
    Some(root)
}

/// Deletes an agent tab's data folder. WebView2 may hold its files for a
/// moment after the tab closes, so it is tried again for a few seconds;
/// whatever is left is deleted the next time the view starts.
#[cfg(windows)]
fn delete_scratch(dir: std::path::PathBuf) {
    std::thread::spawn(move || {
        for _ in 0..20 {
            if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

#[cfg(not(any(target_os = "macos", windows)))]
fn unsupported<T>() -> Result<T, String> {
    Err("the built-in browser is not available on this system".into())
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) fn emit<R: Runtime>(app: &AppHandle<R>, event: TabEvent) {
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
fn checked<R: Runtime>(
    app: &AppHandle<R>,
    raw: &str,
    policy: &Policy,
) -> Result<tauri::Url, String> {
    browser_url::check_with(raw, dev_origin(app).as_ref(), policy)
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

/// Decides on a file `tab`'s page sends, and follows it to its end. `keeps`
/// is whether this tab may save files at all: a person's may, an agent's not.
#[cfg(any(target_os = "macos", windows))]
fn on_download<R: Runtime>(
    app: &AppHandle<R>,
    tab: &str,
    keeps: bool,
    event: tauri::webview::DownloadEvent<'_>,
) -> bool {
    use crate::browser_download::{REFUSAL_ENDS_WITHIN, safe_name, shown};
    use tauri::webview::DownloadEvent;

    let browsers = app.state::<Browsers>();
    let report = |state: DownloadState, name: String, id: Option<u64>| {
        emit(
            app,
            TabEvent::Download {
                tab: tab.to_owned(),
                state,
                name,
                id,
            },
        );
    };
    match event {
        DownloadEvent::Requested { url, destination } => {
            let suggested = shown(destination);
            // macOS asks no navigation rule about a link marked `download`,
            // so the tab's policy is checked here as well.
            let allowed = keeps
                && browser_url::check_navigation(
                    url.clone(),
                    dev_origin(app).as_ref(),
                    &browsers.policy(tab),
                )
                .is_ok();
            let path = app.path().download_dir().ok().filter(|_| allowed);
            let path = path.and_then(|dir| {
                browsers.downloads().start(
                    tab,
                    url.as_str(),
                    &dir,
                    &suggested,
                    std::time::Instant::now(),
                )
            });
            match path {
                Some(path) => {
                    report(DownloadState::Saving, shown(&path), None);
                    *destination = path;
                    true
                }
                None => {
                    browsers
                        .downloads()
                        .refuse(tab, url.as_str(), std::time::Instant::now());
                    report(DownloadState::Refused, safe_name(&suggested), None);
                    false
                }
            }
        }
        DownloadEvent::Finished {
            url, success, path, ..
        } => {
            let ended = browsers.downloads().end(
                tab,
                url.as_str(),
                success,
                path,
                std::time::Instant::now(),
            );
            // A refused one ends too; the view has heard of it already.
            if let Some(path) = ended {
                let name = shown(&path);
                if success {
                    #[cfg(target_os = "macos")]
                    crate::browser_download::quarantine(&path);
                    let id = browsers.downloads().keep(path);
                    report(DownloadState::Saved, name, Some(id));
                } else {
                    report(DownloadState::Failed, name, None);
                }
            } else if !success {
                // Perhaps not the refused one's: say so if nothing follows.
                let app = app.clone();
                let tab = tab.to_owned();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(REFUSAL_ENDS_WITHIN).await;
                    let now = std::time::Instant::now();
                    let overdue = app.state::<Browsers>().downloads().overdue(&tab, now);
                    for path in overdue {
                        emit(
                            &app,
                            TabEvent::Download {
                                tab: tab.clone(),
                                state: DownloadState::Unclear,
                                name: shown(&path),
                                id: None,
                            },
                        );
                    }
                });
            }
            true
        }
        _ => true,
    }
}

/// The user agent Safari itself sends, for `version` of it. A WKWebView
/// leaves out the last two words, which some sites take for an app that
/// embeds their sign-in page and refuse. The rest is what WebKit sends: it
/// froze the system's and the engine's numbers in both long ago.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn safari_user_agent(version: &str) -> Option<String> {
    let plain = !version.is_empty()
        && version.len() <= 16
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    plain.then(|| {
        format!(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{version} Safari/605.1.15"
        )
    })
}

/// Whether Safari and the system's WebKit are one engine, by their build
/// numbers (`20618.1.15.11.12`): the first two parts name the release. An
/// older macOS can have a newer Safari that brings an engine of its own, and
/// its version would then promise pages what a tab cannot do.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn same_engine(safari: &str, webkit: &str) -> bool {
    fn release(build: &str) -> Option<(&str, &str)> {
        let mut parts = build.split('.');
        Some((parts.next()?, parts.next()?))
    }
    release(safari).is_some() && release(safari) == release(webkit)
}

/// The user agent for this Mac's tabs: Safari's, when Safari runs on the very
/// engine the tabs do. Otherwise none, and WebKit's own stands.
#[cfg(target_os = "macos")]
fn mac_user_agent() -> Option<String> {
    use objc2_foundation::{NSBundle, NSString};

    fn read(path: &str, key: &str) -> Option<String> {
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(path))?;
        let value = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))?;
        Some(value.downcast::<NSString>().ok()?.to_string())
    }
    const SAFARI: &str = "/Applications/Safari.app";
    const WEBKIT: &str = "/System/Library/Frameworks/WebKit.framework";
    let safari = read(SAFARI, "CFBundleVersion")?;
    let webkit = read(WEBKIT, "CFBundleVersion")?;
    if !same_engine(&safari, &webkit) {
        return None;
    }
    safari_user_agent(&read(SAFARI, "CFBundleShortVersionString")?)
}

/// The macOS major version, for the data store rule below.
#[cfg(target_os = "macos")]
pub(crate) fn macos_major() -> isize {
    objc2_foundation::NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
}

/// The browser's own persistent storage, apart from the app's: its default
/// profile, or for a tab proxied through the SOCKS listener named `proxy`,
/// that listener's computer's own (ADR-216).
#[cfg(any(target_os = "macos", windows))]
fn with_profile<R: Runtime>(
    app: &AppHandle<R>,
    builder: tauri::webview::WebviewBuilder<R>,
    proxy: Option<&str>,
) -> tauri::webview::WebviewBuilder<R> {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        // A named data store needs macOS 14; before it WebKit would fall back
        // to the app's own store, so an older Mac browses without keeping
        // anything instead.
        if macos_major() >= 14 {
            builder.profile_identifier(proxy.map_or(PROFILE_STORE, browser_url::profile_id))
        } else {
            builder.incognito(true)
        }
    }
    #[cfg(windows)]
    {
        let folder = proxy.map_or_else(|| "default".to_owned(), browser_url::profile_folder);
        match app.path().app_local_data_dir() {
            Ok(dir) => builder.data_directory(dir.join("browser").join(folder)),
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

/// Opens a tab on `url`, placed at `layout`, unfocused: a tab opened in the
/// background (an agent's) must not take the keyboard. `ephemeral` keeps
/// nothing (an agent's tab); otherwise the browser's own profile is used.
/// `policy` is where its pages may go; `init_script` runs at the start of
/// every document in every frame (an agent's tab's input lock). `proxy` names
/// the SOCKS listener (`forward_socks`) its loopback names go to (ADR-216).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn browser_open<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    forwards: tauri::State<'_, crate::port_forward::Forwards>,
    tab: String,
    url: String,
    ephemeral: bool,
    layout: Layout,
    policy: Policy,
    init_script: Option<String>,
    proxy: Option<String>,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        use tauri::WebviewUrl;
        use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};

        if !browser_url::valid_tab_id(&tab) {
            return Err("that is not a tab id".into());
        }
        if init_script
            .as_ref()
            .is_some_and(|script| script.len() > MAX_INIT_SCRIPT)
        {
            return Err(format!(
                "a tab's script may be at most {MAX_INIT_SCRIPT} bytes"
            ));
        }
        let url = checked(&app, &url, &policy)?;
        let label = browser_url::label(&tab);
        // The listener this tab's loopback names go to: one the shell made
        // and still listening. A gone one is not a failed proxy: the view
        // asks for a new listener.
        let socks = match &proxy {
            Some(key) => Some((
                key.clone(),
                forwards
                    .kept(key)
                    .filter(|forward| forward.is_socks() && forward.is_listening())
                    .ok_or_else(|| "refused:proxy_gone".to_owned())?,
            )),
            None => None,
        };
        // An agent's tab on Windows gets a data folder of its own, so even a
        // WebView2 that cannot open a private window keeps nothing in the
        // app's or the browser's profile. No folder, no agent's tab.
        #[cfg(windows)]
        let scratch = if ephemeral {
            let dir = agent_scratch_root(&app)
                .map(|root| root.join(&tab))
                .ok_or_else(|| "refused:private_storage".to_owned())?;
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).map_err(|_| "refused:private_storage".to_owned())?;
            Some(dir)
        } else {
            None
        };
        #[cfg(not(windows))]
        let scratch: Option<std::path::PathBuf> = None;
        {
            let mut tabs = state.lock();
            if tabs.contains_key(&tab) || app.get_webview(&label).is_some() {
                return Err("that tab is already open".into());
            }
            if tabs.len() >= MAX_TABS {
                return Err(format!("at most {MAX_TABS} tabs can be open"));
            }
            tabs.insert(
                tab.clone(),
                Tab {
                    policy,
                    agent: ephemeral,
                    scratch: scratch.clone(),
                    probing: false,
                    // A Mac sets the proxy before the first real page.
                    quiet_blank: cfg!(target_os = "macos") && socks.is_some(),
                },
            );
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
        let download_tab = tab.clone();
        let dev = dev_origin(&app);
        // A Mac starts a proxied tab on a blank page: its proxy is set on the
        // data store once the webview exists, before anything loads.
        #[cfg(target_os = "macos")]
        let first = if socks.is_some() {
            tauri::Url::parse("about:blank").map_err(|error| error.to_string())?
        } else {
            url.clone()
        };
        #[cfg(not(target_os = "macos"))]
        let first = url.clone();
        let mut builder = WebviewBuilder::new(&label, WebviewUrl::External(first))
            .on_navigation(move |target| {
                let browsers = nav_app.state::<Browsers>();
                // The shell's own probe loads (macOS), which only it starts.
                if browsers.probing(&nav_tab) {
                    return true;
                }
                let policy = browsers.policy(&nav_tab);
                match browser_url::check_navigation(target.clone(), dev.as_ref(), &policy) {
                    Ok(_) => true,
                    Err(refused) => {
                        emit(
                            &nav_app,
                            TabEvent::Blocked {
                                tab: nav_tab.clone(),
                                url: target.to_string(),
                                reason: refused.code().to_owned(),
                                // WebView2's NavigationStarting is top-level
                                // only; WKWebView asks for every frame.
                                top: if cfg!(windows) { Some(true) } else { None },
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
            .on_download(move |webview, event| {
                on_download(webview.app_handle(), &download_tab, !ephemeral, event)
            })
            .on_page_load(move |webview, payload| {
                let url = payload.url().to_string();
                if webview.state::<Browsers>().quiet(&load_tab, &url) {
                    return;
                }
                let tab = load_tab.clone();
                let event = match payload.event() {
                    PageLoadEvent::Started => TabEvent::Loading { tab, url },
                    PageLoadEvent::Finished => TabEvent::Loaded { tab, url },
                };
                emit(webview.app_handle(), event);
            })
            .on_document_title_changed(move |webview, title| {
                if webview.state::<Browsers>().hushed(&title_tab) {
                    return;
                }
                emit(
                    webview.app_handle(),
                    TabEvent::Title {
                        tab: title_tab.clone(),
                        title,
                    },
                );
            })
            .disable_drag_drop_handler()
            .zoom_hotkeys_enabled(false)
            .focused(false);
        #[cfg(target_os = "macos")]
        if let Some(agent) = mac_user_agent() {
            builder = builder.user_agent(&agent);
        }
        if let Some(script) = init_script {
            builder = builder.initialization_script_for_all_frames(script);
        }
        builder = if ephemeral {
            #[cfg(windows)]
            if let Some(dir) = &scratch {
                builder = builder.data_directory(dir.clone());
            }
            builder.incognito(true)
        } else {
            with_profile(&app, builder, socks.as_ref().map(|(key, _)| key.as_str()))
        };
        // WebView2 takes its proxy when its browser starts, one per data
        // folder: a proxied tab's folder is its computer's (or its own).
        #[cfg(windows)]
        if let Some((_, forward)) = &socks {
            builder =
                builder.additional_browser_args(&browser_url::socks_browser_args(forward.port()));
        }

        let (position, size) = placement(&layout);
        let webview = match window.add_child(builder, position, size) {
            Ok(webview) => webview,
            Err(error) => {
                forget(&state, &tab);
                return Err(format!("could not open the tab: {error}"));
            }
        };
        apply_layout(&webview, &layout);
        if ephemeral {
            let dialog_app = app.clone();
            let dialog_tab = tab.clone();
            // A tab whose dialogs cannot be hooked still opens: they then
            // behave as the platform has them.
            let _ = crate::browser_dialog::install(&webview, tab.clone(), move |opening| {
                emit(
                    &dialog_app,
                    TabEvent::Dialog {
                        tab: dialog_tab.clone(),
                        id: opening.id,
                        dialog: opening.kind,
                        message: opening.message,
                        default_text: opening.default_text,
                    },
                );
            })
            .await;
        }
        crate::browser_keys::watch(&app, &webview, &tab);
        #[cfg(windows)]
        crate::browser_find::watch(&app, &webview, &tab);
        #[cfg(target_os = "macos")]
        if let Some((key, forward)) = socks {
            let persistent = !ephemeral;
            if let Err(error) =
                prepare_proxy(&state, &webview, &tab, &key, &forward, persistent).await
            {
                crate::browser_dialog::forget(&app, &tab);
                forget(&state, &tab);
                let _ = webview.close();
                return Err(error);
            }
            if url.as_str() == "about:blank" {
                state.end_quiet(&tab);
            }
            if let Err(error) = webview.navigate(url) {
                crate::browser_dialog::forget(&app, &tab);
                forget(&state, &tab);
                let _ = webview.close();
                return Err(error.to_string());
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = socks;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (
            app,
            state,
            forwards,
            tab,
            url,
            ephemeral,
            layout,
            policy,
            init_script,
            proxy,
        );
        unsupported()
    }
}

/// How long a probe load may take to reach the listener (macOS).
#[cfg(target_os = "macos")]
const PROBE_WAIT: Duration = Duration::from_secs(3);

/// Sets a Mac tab's proxy and proves it (ADR-216): the tab loads
/// `http://localhost:<listener>/` and `http://127.0.0.1:<listener>/`, and
/// each must reach the listener as a SOCKS request naming that host. A page
/// that reached it directly (WebKit skipped the proxy) or nothing at all
/// refuses the tab: its pages would otherwise load this Mac's own servers.
/// A persistent store, once proved, is not probed again.
#[cfg(target_os = "macos")]
async fn prepare_proxy<R: Runtime>(
    state: &Browsers,
    webview: &tauri::Webview<R>,
    tab: &str,
    key: &str,
    forward: &std::sync::Arc<rein_port_forward::Forward>,
    persistent: bool,
) -> Result<(), String> {
    use rein_port_forward::Probe;

    crate::browser_proxy::apply(webview, forward.port()).await?;
    let proven = |state: &Browsers| {
        state
            .proven
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(key)
    };
    if persistent && proven(state) {
        return Ok(());
    }
    let _turn = state.probe_turn.lock().await;
    if persistent && proven(state) {
        return Ok(());
    }
    state.set_probing(tab, true);
    // Only while the probe runs is a request for the listener's own port a
    // probe; a listed server on that port number is routed at any other time.
    forward.probing(true);
    let mut result = Ok(());
    for &host in browser_url::PROBED_HOSTS {
        forward.clear_probes();
        let probe = format!("http://{host}:{}/", forward.port());
        let Ok(probe) = tauri::Url::parse(&probe) else {
            result = Err("refused:proxy".to_owned());
            break;
        };
        if webview.navigate(probe).is_err() {
            result = Err("refused:proxy".to_owned());
            break;
        }
        let listener = std::sync::Arc::clone(forward);
        let heard = tauri::async_runtime::spawn_blocking(move || listener.wait_probe(PROBE_WAIT))
            .await
            .ok()
            .flatten();
        if heard != Some(Probe::Proxied(host.to_owned())) {
            result = Err("refused:proxy".to_owned());
            break;
        }
    }
    forward.probing(false);
    state.set_probing(tab, false);
    if result.is_ok() && persistent {
        state
            .proven
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_owned());
    }
    result
}

/// Drops a tab's record, and deletes an agent tab's data folder.
#[cfg(any(target_os = "macos", windows))]
fn forget(state: &Browsers, tab: &str) {
    let removed = state.lock().remove(tab);
    state.downloads().forget(tab);
    #[cfg(windows)]
    if let Some(dir) = removed.and_then(|tab| tab.scratch) {
        delete_scratch(dir);
    }
    #[cfg(not(windows))]
    let _ = removed;
}

/// Sets where a tab's pages may go from now on (the thread's forwards
/// changed, or the view routed a page through one).
#[tauri::command]
pub fn browser_policy(
    state: tauri::State<'_, Browsers>,
    tab: String,
    policy: Policy,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        match state.lock().get_mut(&tab) {
            Some(open) => {
                open.policy = policy;
                Ok(())
            }
            None => Err("that tab is closed".into()),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (state, tab, policy);
        unsupported()
    }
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

/// Loads `url` in a tab, within the tab's policy.
#[tauri::command]
pub fn browser_navigate<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    tab: String,
    url: String,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let webview = tab_webview(&app, &tab)?;
        let url = checked(&app, &url, &state.policy(&tab))?;
        webview.navigate(url).map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state, tab, url);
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

/// Runs `script` in a page and answers with its result as JSON text.
#[cfg(any(target_os = "macos", windows))]
pub(crate) async fn evaluate<R: Runtime>(
    webview: &tauri::Webview<R>,
    script: String,
) -> Result<String, String> {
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
        evaluate(&tab_webview(&app, &tab)?, script).await
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, script);
        unsupported()
    }
}

/// Answers the dialog `id` an agent's page has open: OK (`accept`) or
/// Cancel, with a prompt's `text` (its default when left out).
#[tauri::command]
pub async fn browser_dialog<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
    id: u64,
    accept: bool,
    text: Option<String>,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        tab_webview(&app, &tab)?;
        crate::browser_dialog::answer(&app, tab, id, accept, text).await
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, id, accept, text);
        unsupported()
    }
}

/// Shows an agent's page in light or dark mode, or as the desktop is. Only
/// an agent's tab: on Windows the scheme is its profile's, which a person's
/// tabs share.
#[tauri::command]
pub async fn browser_appearance<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    tab: String,
    scheme: Scheme,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let webview = tab_webview(&app, &tab)?;
        if state.lock().get(&tab).is_none_or(|tab| !tab.agent) {
            return Err("only an agent's tab has an appearance of its own".into());
        }
        crate::browser_appearance::apply(&webview, scheme).await
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state, tab, scheme);
        unsupported()
    }
}

/// Finds `text` in a tab's page: a new search when `fresh` (the text
/// changed, or the page did), else the next match, or the one before when
/// `back`. Empty text ends the search. Answers whether there is one; nothing
/// when the search counts its matches and reports them (`TabEvent::Found`).
#[tauri::command]
pub async fn browser_find<R: Runtime>(
    app: AppHandle<R>,
    tab: String,
    text: String,
    back: bool,
    fresh: bool,
) -> Result<Option<bool>, String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        if text.len() > crate::browser_find::MAX_TEXT {
            return Err("that is too long to find".into());
        }
        crate::browser_find::find(&tab_webview(&app, &tab)?, &tab, text, back, fresh).await
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, tab, text, back, fresh);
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

/// Sets the chords the view takes from a page that has the keyboard, each with
/// whether the keyboard goes back to the view (`browser_keys.rs`).
#[tauri::command]
pub fn browser_keys(
    state: tauri::State<'_, Browsers>,
    chords: HashMap<String, bool>,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        if chords.len() > MAX_KEYS {
            return Err(format!("at most {MAX_KEYS} chords can be taken"));
        }
        *state.keys() = chords;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (state, chords);
        unsupported()
    }
}

/// Shows a file a tab saved in the Finder or Explorer. The view names it by
/// the id it was reported with, never by a path.
#[tauri::command]
pub fn browser_show_download<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, Browsers>,
    id: u64,
) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        use tauri_plugin_opener::OpenerExt;

        let path = state
            .downloads()
            .saved(id)
            .ok_or_else(|| "that download is not known any more".to_owned())?;
        app.opener()
            .reveal_item_in_dir(path)
            .map_err(|error| format!("could not show the file: {error}"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (app, state, id);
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
        // Its dialog first: the page's script is still waiting for it.
        crate::browser_dialog::forget(&app, &tab);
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
        // The view that asked for them is gone, or asks again.
        state.keys().clear();
        let tabs: Vec<(String, Tab)> = state.lock().drain().collect();
        for (tab, _) in &tabs {
            crate::browser_dialog::forget(app, tab);
            state.downloads().forget(tab);
        }
        for (tab, _) in &tabs {
            if let Some(webview) = app.get_webview(&browser_url::label(tab)) {
                let _ = webview.close();
            }
        }
        // Agents' data folders go with them, and so does any an earlier run
        // left behind. Each is named now, so a tab opened right after keeps
        // its own.
        #[cfg(windows)]
        if let Some(entries) = agent_scratch_root(app).and_then(|root| std::fs::read_dir(root).ok())
        {
            for entry in entries.flatten() {
                delete_scratch(entry.path());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_tab_names_safari_only_by_a_plain_version() {
        assert_eq!(
            safari_user_agent("18.3.1").as_deref(),
            Some(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3.1 Safari/605.1.15"
            )
        );
        for odd in ["", "18.", "18 beta", "18\r\nX: y", "1.2.3.4.5.6.7.8.9.10"] {
            assert_eq!(safari_user_agent(odd), None, "{odd:?}");
        }
    }

    #[test]
    fn a_newer_safari_on_an_older_system_is_another_engine() {
        assert!(same_engine("20618.1.15.11.12", "20618.1.15.11.12"));
        assert!(same_engine("20618.1.15.11.12", "20618.1.15.111.8"));
        assert!(!same_engine("20621.1.15.11.10", "20618.1.15.11.12"));
        assert!(!same_engine("20618.2.12.11.6", "20618.1.15.11.12"));
        assert!(!same_engine("20618", "20618"));
        assert!(!same_engine("", ""));
    }

    #[test]
    fn the_shell_takes_only_the_chords_the_view_asked_for() {
        let browsers = Browsers::default();
        assert_eq!(browsers.wants_key("mod+k"), None);
        *browsers.keys() = HashMap::from([("mod+k".into(), true), ("mod+r".into(), false)]);
        assert_eq!(browsers.wants_key("mod+k"), Some(true));
        assert_eq!(browsers.wants_key("mod+r"), Some(false));
        assert_eq!(browsers.wants_key("mod+c"), None);
    }
}
