//! The color scheme an agent's tab is told about (ADR-251).
//!
//! On a Mac a web view's page follows the view's own appearance. On Windows
//! the scheme belongs to the tab's profile, and an agent's tab has one of its
//! own, so no other tab changes with it.

use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use tauri::Runtime;
use tokio::sync::oneshot;

/// How long the main thread may take to set it.
const APPLY_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum Scheme {
    /// Follow the desktop.
    System,
    Light,
    Dark,
}

/// Tells `webview`'s page to use `scheme`.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub async fn apply<R: Runtime>(webview: &tauri::Webview<R>, scheme: Scheme) -> Result<(), String> {
    let (send, done) = oneshot::channel();
    let send = Mutex::new(Some(send));
    webview
        .with_webview(move |platform| {
            let result = set(&platform, scheme);
            if let Some(send) = send.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = send.send(result);
            }
        })
        .map_err(|error| error.to_string())?;
    match tokio::time::timeout(APPLY_WAIT, done).await {
        Ok(Ok(result)) => result,
        _ => Err("the tab did not answer in time".into()),
    }
}

#[cfg(target_os = "macos")]
fn set(platform: &tauri::webview::PlatformWebview, scheme: Scheme) -> Result<(), String> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    let view = platform.inner().cast::<AnyObject>();
    if view.is_null() {
        return Err("the tab is closed".into());
    }
    let name = match scheme {
        Scheme::System => None,
        Scheme::Light => Some("NSAppearanceNameAqua"),
        Scheme::Dark => Some("NSAppearanceNameDarkAqua"),
    };
    // SAFETY: the tab's live WKWebView, an NSView, on the main thread
    // (`with_webview`). `appearanceNamed:` answers an object AppKit keeps or
    // nil, and `setAppearance:` takes either: nil follows the window again.
    unsafe {
        let appearance: *mut AnyObject = match name {
            Some(name) => {
                let name = NSString::from_str(name);
                msg_send![class!(NSAppearance), appearanceNamed: &*name]
            }
            None => std::ptr::null_mut(),
        };
        if name.is_some() && appearance.is_null() {
            return Err("this Mac has no such appearance".into());
        }
        let _: () = msg_send![&*view, setAppearance: appearance];
    }
    Ok(())
}

#[cfg(windows)]
fn set(platform: &tauri::webview::PlatformWebview, scheme: Scheme) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT, ICoreWebView2_13,
    };
    use windows::core::Interface as _;

    // SAFETY: COM calls on the tab's live controller, on the main thread
    // (`with_webview`).
    unsafe {
        platform
            .controller()
            .CoreWebView2()
            .and_then(|core| core.cast::<ICoreWebView2_13>())
            .and_then(|core| core.Profile())
            .and_then(|profile| {
                profile.SetPreferredColorScheme(match scheme {
                    Scheme::System => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
                    Scheme::Light => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
                    Scheme::Dark => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
                })
            })
            .map_err(|error| error.to_string())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
#[allow(dead_code)]
fn set(_platform: &tauri::webview::PlatformWebview, _scheme: Scheme) -> Result<(), String> {
    Err("the built-in browser is not available on this system".into())
}

#[cfg(test)]
mod tests {
    use super::Scheme;

    #[test]
    fn schemes_have_the_protocol_s_names() {
        for (name, scheme) in [
            ("\"system\"", Scheme::System),
            ("\"light\"", Scheme::Light),
            ("\"dark\"", Scheme::Dark),
        ] {
            assert_eq!(serde_json::from_str::<Scheme>(name).unwrap(), scheme);
        }
        assert!(serde_json::from_str::<Scheme>("\"sepia\"").is_err());
    }
}
