//! The main window and its view, found by label (ADR-148).
//!
//! While a browser tab is open the main window holds more than one webview,
//! and Tauri no longer counts it as a "webview window":
//! `get_webview_window("main")` answers `None` and a command that takes a
//! `WebviewWindow` fails. The shell therefore looks the window and the view
//! up separately, which works with or without tabs.
//!
//! [`only_main`] wraps the shell's command handler so a command answers the
//! main view and nothing else: a browser tab is another webview in the same
//! window, and Tauri's own rule for app commands looks at a page's origin,
//! not at which webview asked. The one exception is a window that shows a
//! single conversation: it runs the app's own page and may use the few
//! commands `conversation_windows` lists.

use tauri::ipc::Invoke;
use tauri::{Manager, Runtime, Webview, Window};

/// The main window's label, and its view's.
pub const MAIN: &str = "main";

/// The main window.
#[cfg(any(target_os = "macos", windows))]
pub fn window<R: Runtime, M: Manager<R>>(manager: &M) -> Option<Window<R>> {
    manager.get_window(MAIN)
}

/// The main window's view (the app's own page).
#[cfg(any(target_os = "macos", windows))]
pub fn webview<R: Runtime, M: Manager<R>>(manager: &M) -> Option<Webview<R>> {
    manager.get_webview(MAIN)
}

/// The main window. Linux has no browser tabs (and no lookup by window
/// label without Tauri's multiwebview feature): the window is always a plain
/// webview window there.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn window<R: Runtime, M: Manager<R>>(manager: &M) -> Option<Window<R>> {
    manager
        .get_webview_window(MAIN)
        .map(|main| main.as_ref().window())
}

/// The main window's view (the app's own page).
#[cfg(not(any(target_os = "macos", windows)))]
pub fn webview<R: Runtime, M: Manager<R>>(manager: &M) -> Option<Webview<R>> {
    manager
        .get_webview_window(MAIN)
        .map(|main| main.as_ref().clone())
}

/// Whether a command from the webview labelled `label` may run.
pub fn allowed(label: &str) -> bool {
    label == MAIN
}

/// Answers commands from the main view, and the listed ones from a
/// conversation window; any other webview's command is refused before it runs.
pub fn only_main<R: Runtime>(
    handler: impl Fn(Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke: Invoke<R>| {
        let label = invoke.message.webview_ref().label();
        if allowed(label) || crate::conversation_windows::may_run(label, invoke.message.command()) {
            handler(invoke)
        } else {
            invoke
                .resolver
                .reject("this page may not use rein's commands");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_view_is_answered() {
        assert!(allowed("main"));
        assert!(!allowed("browser-t1"));
        assert!(!allowed("Main"));
        assert!(!allowed(""));
    }
}
