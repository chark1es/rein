//! One conversation in a window of its own.
//!
//! The main window opens it from a thread's menu. Each is an ordinary
//! webview window that loads the app's own page at the URL
//! `daemon::bootstrap` built, plus the conversation to show, so the page
//! connects by itself and keeps working while the main window is hidden or on
//! another thread. It keeps the system's title bar: the main window's own
//! title bar and its drag handling (`window_chrome`) follow one window only.
//!
//! The page is the app's, but the window is not the main one. It may run only
//! the commands in [`COMMANDS`]: reading this device's sign-ins, connecting to
//! its computers, previews and links. Whatever owns something shared, such as
//! browser tabs, port forwards, window capture, updates and settings, still
//! answers the main window alone (`main_view::only_main`), and
//! `navigation_guard` keeps the page on the app's origin.

use std::hash::{DefaultHasher, Hash, Hasher};

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::diagnostics;
use crate::lifecycle::Quitting;
use crate::renderer::RendererState;

/// What every conversation window's label starts with
/// (`capabilities/conversation.json` names the same prefix).
const PREFIX: &str = "conversation-";

/// The boot query parameter that names the conversation
/// (`lib/platform/conversationWindow.ts`).
const PARAM: &str = "conversation";

/// Longest thread id taken, scope included.
const MAX_THREAD: usize = 512;

/// Longest window title, in characters.
const MAX_TITLE: usize = 120;

/// The commands a conversation window may run. Opening another conversation's
/// window is not one: only the main window's thread menu offers that.
const COMMANDS: &[&str] = &[
    "conversation_window_title",
    "daemon_endpoints",
    "own_daemon",
    "daemon_state",
    "local_connect_endpoint",
    "device_info",
    "open_external",
    "keychain_get",
    "keychain_set",
    "keychain_delete",
    "preview_capabilities",
    "preview_prepare",
    "preview_release",
    "shell_quit",
    // Reads, and a request that keeps the forwards already running.
    "ssh_computers",
    "ssh_forwards_run",
    "wsl_state",
    "wsl_connect_endpoint",
];

/// Whether `label` is a conversation window's (and its page's).
pub fn is_conversation(label: &str) -> bool {
    label.starts_with(PREFIX)
}

/// Whether the page labelled `label` is a conversation window's and may run
/// `command`.
pub fn may_run(label: &str, command: &str) -> bool {
    is_conversation(label) && COMMANDS.contains(&command)
}

/// The window label for `thread`: the same thread always gets the same one,
/// so opening it again finds its window. Hashed, because a scoped id holds
/// characters a label may not.
fn label_for(thread: &str) -> String {
    let mut hasher = DefaultHasher::new();
    thread.hash(&mut hasher);
    format!("{PREFIX}{:016x}", hasher.finish())
}

/// The page to load: the main window's boot URL with the conversation added.
fn url_for(boot: &tauri::Url, thread: &str) -> tauri::Url {
    let kept: Vec<(String, String)> = boot
        .query_pairs()
        .filter(|(name, _)| name != PARAM)
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let mut url = boot.clone();
    url.set_path("/");
    url.set_fragment(None);
    url.query_pairs_mut()
        .clear()
        .extend_pairs(kept)
        .append_pair(PARAM, thread);
    url
}

/// A thread title as a window title: one line, bounded, never empty.
fn window_title(title: &str) -> String {
    let line: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TITLE)
        .collect();
    let line = line.trim();
    if line.is_empty() {
        "rein".to_owned()
    } else {
        line.to_owned()
    }
}

fn check_thread(thread: &str) -> Result<(), String> {
    if thread.is_empty() || thread.len() > MAX_THREAD || thread.chars().any(char::is_control) {
        return Err("that is not a conversation rein can open".to_owned());
    }
    Ok(())
}

/// Opens `thread` in its own window, or brings that window forward when it is
/// already open. `thread` names its computer too (`thread@@machine`).
///
/// Async on purpose: creating a window inside a synchronous command deadlocks
/// WebView2.
#[tauri::command]
pub async fn conversation_window_open(
    app: AppHandle,
    thread: String,
    title: String,
) -> Result<(), String> {
    check_thread(&thread)?;
    if app.state::<Quitting>().is_quitting() {
        return Err("rein is closing".to_owned());
    }
    let label = label_for(&thread);
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.show();
        let _ = window.unminimize();
        return window.set_focus().map_err(|error| error.to_string());
    }
    let boot = app
        .try_state::<RendererState>()
        .and_then(|state| state.boot_url())
        // Until the daemon answers it is the start page, which has no
        // computer to connect to (ADR-261).
        .filter(|boot| boot.path() != crate::daemon::STARTING_PAGE)
        .ok_or("rein is still starting")?;
    WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url_for(&boot, &thread)))
    .title(window_title(&title))
    .inner_size(960.0, 800.0)
    // Wider than the page's phone layout, whose tab bar this window lacks.
    .min_inner_size(680.0, 480.0)
    // Dropped files reach the page itself; the native drop path answers the
    // main window (`wsl::emit_native_drop`).
    .disable_drag_drop_handler()
    .build()
    .map_err(|error| {
        diagnostics::warn(&format!("could not open a conversation window: {error}"));
        format!("could not open the window: {error}")
    })?;
    Ok(())
}

/// Follows the conversation's title. Acts on the window that asked, and only
/// on a conversation window.
#[tauri::command]
pub fn conversation_window_title(window: tauri::Window, title: String) -> Result<(), String> {
    if !is_conversation(window.label()) {
        return Ok(());
    }
    window
        .set_title(&window_title(&title))
        .map_err(|error| error.to_string())
}

/// Hides every conversation window: the person asked to quit, and the process
/// follows once the daemon has stopped.
pub fn hide_all(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if is_conversation(&label) {
            let _ = window.hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> tauri::Url {
        tauri::Url::parse(raw).expect("url")
    }

    #[test]
    fn a_thread_keeps_its_window_label() {
        let one = label_for("th_1@@local");
        assert_eq!(one, label_for("th_1@@local"));
        assert_ne!(one, label_for("th_1@@machine:m_2"));
        assert!(is_conversation(&one));
        assert!(one.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn the_page_keeps_the_boot_query_and_names_the_conversation() {
        let boot = url(
            "tauri://localhost/?daemon=ws%3A%2F%2F127.0.0.1%3A1%2Fws&token=t&wsl_primary=U",
        );
        let page = url_for(&boot, "th 1@@machine:a&b");
        let pairs: Vec<_> = page.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            [
                ("daemon", "ws://127.0.0.1:1/ws"),
                ("token", "t"),
                ("wsl_primary", "U"),
                ("conversation", "th 1@@machine:a&b"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
        );
        assert_eq!(page.path(), "/");
        // Opened from a conversation window's own URL, it names one thread.
        let again = url_for(&page, "th_2");
        assert_eq!(
            again
                .query_pairs()
                .filter(|(name, _)| name == "conversation")
                .count(),
            1
        );
    }

    #[test]
    fn a_conversation_window_runs_only_its_own_commands() {
        let label = label_for("th_1");
        assert!(may_run(&label, "keychain_get"));
        assert!(may_run(&label, "conversation_window_title"));
        assert!(may_run(&label, "local_connect_endpoint"));
        for shared in [
            "conversation_window_open",
            "forward_stop_all",
            "forward_listen",
            "browser_open",
            "browser_close_all",
            "app_update_install",
            "window_capture_take",
            "shell_set_keep_in_tray",
            "ssh_remove",
            "ssh_forwards_stop",
            "wsl_set_only",
            "prompt_links_take",
            "window_start_drag",
        ] {
            assert!(!may_run(&label, shared), "{shared}");
        }
        assert!(!may_run("browser-t1", "keychain_get"));
        assert!(!may_run("main", "keychain_get"));
    }

    #[test]
    fn a_title_is_one_bounded_line() {
        assert_eq!(window_title("Fix\nthe build"), "Fix the build");
        assert_eq!(window_title(" \t "), "rein");
        assert_eq!(window_title(&"é".repeat(500)).chars().count(), MAX_TITLE);
    }

    #[test]
    fn an_unusable_thread_is_refused() {
        assert!(check_thread("th_1@@local").is_ok());
        assert!(check_thread("").is_err());
        assert!(check_thread("a\nb").is_err());
        assert!(check_thread(&"a".repeat(MAX_THREAD + 1)).is_err());
    }
}
