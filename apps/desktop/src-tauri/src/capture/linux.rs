//! Linux window capture: Wayland portals only (ADR-154).
//!
//! A Wayland app cannot see other windows, so the capture goes through the
//! xdg-desktop-portal Screenshot portal with `interactive` set: the desktop
//! shows its own picker and the person chooses the window. The portal says
//! nothing about which app it was, so there is no app name, title or app
//! text. The shortcut goes through the GlobalShortcuts portal (GNOME 48+,
//! KDE Plasma 6, Hyprland); a desktop without it can bind its own shortcut
//! to `rein --capture-window`. X11 is not supported.

use std::sync::{Mutex, PoisonError};

use ashpd::desktop::ResponseError;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::screenshot::Screenshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use tauri::AppHandle;

use super::image::{self, MAX_IMAGE_BYTES};
use super::{
    CaptureError, Permission, PermissionKind, Platform, RawCapture, ShortcutError,
    ShortcutRegistrar, TextOutcome,
};
use crate::diagnostics;

/// The id the portal knows rein's one shortcut by.
const SHORTCUT_ID: &str = "capture-window";

/// Which session this is, from the environment.
pub fn session(wayland_display: Option<&str>, session_type: Option<&str>) -> Platform {
    let wayland = wayland_display.is_some_and(|value| !value.is_empty())
        || session_type.is_some_and(|value| value.eq_ignore_ascii_case("wayland"));
    if wayland {
        Platform::Wayland
    } else {
        Platform::X11
    }
}

pub fn platform() -> Platform {
    session(
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
    )
}

pub fn supported() -> bool {
    platform() == Platform::Wayland
}

pub fn registrar() -> ShortcutRegistrar {
    if supported() {
        ShortcutRegistrar::Portal
    } else {
        ShortcutRegistrar::None
    }
}

pub fn screen_recording() -> Permission {
    Permission::NotNeeded
}

pub fn accessibility() -> Permission {
    Permission::NotNeeded
}

pub fn request(_kind: PermissionKind) {}

pub fn settings_url(_kind: PermissionKind) -> Option<&'static str> {
    None
}

pub fn capture(include_text: bool) -> Result<RawCapture, CaptureError> {
    if !supported() {
        return Err(CaptureError::Unsupported);
    }
    let answer = tauri::async_runtime::block_on(async {
        Screenshot::request()
            .interactive(true)
            .modal(true)
            .send()
            .await?
            .response()
    });
    let screenshot = match answer {
        Ok(screenshot) => screenshot,
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
            return Err(CaptureError::Cancelled);
        }
        Err(ashpd::Error::PortalNotFound(_)) => return Err(CaptureError::Unsupported),
        Err(error) => {
            diagnostics::warn(&format!("the screenshot portal failed: {error}"));
            return Err(CaptureError::Failed);
        }
    };
    let path = screenshot
        .uri()
        .to_file_path()
        .map_err(|()| CaptureError::Failed)?;
    let size = std::fs::metadata(&path)
        .map(|metadata| metadata.len())
        .map_err(|_| CaptureError::Failed)?;
    if size > MAX_IMAGE_BYTES as u64 {
        return Err(CaptureError::Failed);
    }
    let png = std::fs::read(&path).map_err(|_| CaptureError::Failed)?;
    if !image::is_png(&png) {
        diagnostics::warn("the screenshot portal returned a file that is not a PNG");
        return Err(CaptureError::Failed);
    }
    Ok(RawCapture {
        png,
        app_name: None,
        window_title: None,
        app_text: if include_text {
            TextOutcome::Unavailable
        } else {
            TextOutcome::Off
        },
    })
}

/// The GlobalShortcuts portal session holding rein's shortcut.
#[derive(Default)]
pub struct PortalShortcut {
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    error: std::sync::Arc<Mutex<Option<ShortcutError>>>,
}

impl PortalShortcut {
    pub fn error(&self) -> Option<ShortcutError> {
        *self.error.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the session, which drops the shortcut.
    pub fn close(&self) {
        if let Some(stop) = self
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = stop.send(());
        }
    }

    /// Opens a session and offers `trigger`; the desktop may confirm it,
    /// change it or decline. Replaces any earlier session.
    pub fn bind(&self, app: &AppHandle, trigger: String, label: Option<String>) {
        self.close();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
        *self.error.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let error = self.error.clone();
        let app = app.clone();
        let description = label.unwrap_or_else(|| "Capture a window into rein".to_owned());
        tauri::async_runtime::spawn(async move {
            let outcome = run(&app, &trigger, &description, stopped).await;
            if let Err(problem) = outcome {
                diagnostics::warn(&format!("the global shortcuts portal failed: {problem}"));
                *error.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(ShortcutError::PortalUnavailable);
            }
        });
    }
}

async fn run(
    app: &AppHandle,
    trigger: &str,
    description: &str,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), ashpd::Error> {
    let portal = GlobalShortcuts::new().await?;
    let session = portal.create_session().await?;
    let shortcut = NewShortcut::new(SHORTCUT_ID, description).preferred_trigger(trigger);
    portal
        .bind_shortcuts(&session, &[shortcut], None)
        .await?
        .response()?;
    let activations = portal.receive_activated().await?;
    let mut activations = std::pin::pin!(activations);
    let mut stopped = stopped;
    // Until rein closes the session or the portal ends the stream.
    while let Either::Left((Some(activated), _)) = select(activations.next(), &mut stopped).await {
        if activated.shortcut_id() == SHORTCUT_ID {
            super::trigger(app);
        }
    }
    let _ = session.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_is_told_by_its_display_or_the_session_type() {
        assert_eq!(session(Some("wayland-0"), None), Platform::Wayland);
        assert_eq!(session(None, Some("Wayland")), Platform::Wayland);
        assert_eq!(session(Some(""), Some("x11")), Platform::X11);
        assert_eq!(session(None, None), Platform::X11);
    }
}
