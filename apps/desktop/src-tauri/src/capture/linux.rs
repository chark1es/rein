//! Linux window capture: Wayland portals only (ADR-154).
//!
//! A Wayland app cannot see other windows, so the capture goes through the
//! xdg-desktop-portal Screenshot portal with `interactive` set: the desktop
//! shows its own picker and the person chooses the window. The portal says
//! nothing about which app it was, so there is no app name, title or app
//! text. The shortcut goes through the GlobalShortcuts portal (GNOME 48+,
//! KDE Plasma 6, Hyprland); a desktop without it can bind its own shortcut
//! to `rein --capture-window`. X11 is not supported.
//!
//! On GNOME the desktop's portal also keeps its own copy of each screenshot
//! in the Pictures folder; rein reads it and leaves it there (the person's
//! file, not rein's to delete), and Settings says so.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ashpd::desktop::ResponseError;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::screenshot::Screenshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::stream;
use tauri::AppHandle;

use super::image::{self, MAX_IMAGE_BYTES};
use super::lifecycle::{self, PortalState};
use super::{
    CaptureError, Permission, PermissionKind, Platform, RawCapture, ShortcutRegistrar, TextOutcome,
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

/// How long the desktop's picker may stay open before rein gives up, so a
/// portal that never answers cannot block every later capture.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub fn capture(include_text: bool) -> Result<RawCapture, CaptureError> {
    if !supported() {
        return Err(CaptureError::Unsupported);
    }
    let answer = tauri::async_runtime::block_on(async {
        let request = async {
            Screenshot::request()
                .interactive(true)
                .modal(true)
                .send()
                .await?
                .response()
        };
        tokio::time::timeout(SCREENSHOT_TIMEOUT, request).await
    });
    let screenshot = match answer {
        Err(_elapsed) => {
            diagnostics::warn("the screenshot portal did not answer in time");
            return Err(CaptureError::Failed);
        }
        Ok(Ok(screenshot)) => screenshot,
        Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => {
            return Err(CaptureError::Cancelled);
        }
        Ok(Err(ashpd::Error::PortalNotFound(_))) => return Err(CaptureError::Unsupported),
        Ok(Err(error)) => {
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

/// The session rein holds with the GlobalShortcuts portal.
struct Active {
    id: u64,
    trigger: String,
    stop: tokio::sync::oneshot::Sender<()>,
}

#[derive(Default)]
struct Inner {
    sessions: u64,
    active: Option<Active>,
    state: Option<PortalState>,
}

/// rein's one shortcut with the GlobalShortcuts portal, and what the
/// desktop said of it.
#[derive(Default)]
pub struct PortalShortcut {
    inner: Arc<Mutex<Inner>>,
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PortalShortcut {
    /// What the desktop made of the shortcut.
    pub fn state(&self) -> PortalState {
        lock(&self.inner).state.clone().unwrap_or(PortalState::Idle)
    }

    /// Ends the session, which drops the shortcut.
    pub fn close(&self, app: &AppHandle) {
        let changed = {
            let mut inner = lock(&self.inner);
            let active = inner.active.take();
            if let Some(active) = active {
                let _ = active.stop.send(());
            }
            inner.state.replace(PortalState::Idle) != Some(PortalState::Idle)
        };
        if changed {
            super::status_changed(app);
        }
    }

    /// Offers `trigger` in a new session, replacing any earlier one; the
    /// desktop may confirm it, change it or decline. The same trigger bound
    /// or waiting already is left alone, so the desktop is not asked again.
    pub fn bind(&self, app: &AppHandle, trigger: String, label: Option<String>) {
        let (id, stopped) = {
            let mut inner = lock(&self.inner);
            let held = inner.active.as_ref().map(|active| active.trigger.as_str());
            let state = inner.state.clone().unwrap_or(PortalState::Idle);
            if !lifecycle::needs_rebind(held, &state, &trigger) {
                return;
            }
            if let Some(old) = inner.active.take() {
                let _ = old.stop.send(());
            }
            inner.sessions += 1;
            let id = inner.sessions;
            let (stop, stopped) = tokio::sync::oneshot::channel();
            inner.active = Some(Active {
                id,
                trigger: trigger.clone(),
                stop,
            });
            inner.state = Some(PortalState::Pending);
            (id, stopped)
        };
        super::status_changed(app);
        let shared = self.inner.clone();
        let app = app.clone();
        let description = label.unwrap_or_else(|| "Capture a window into rein".to_owned());
        tauri::async_runtime::spawn(async move {
            let report = |state: PortalState| {
                let current = {
                    let mut inner = lock(&shared);
                    let current = inner.active.as_ref().is_some_and(|active| active.id == id);
                    if current && inner.state.as_ref() != Some(&state) {
                        inner.state = Some(state);
                        true
                    } else {
                        false
                    }
                };
                if current {
                    super::status_changed(&app);
                }
            };
            if let Err(problem) = run(&app, &trigger, &description, stopped, &report).await {
                diagnostics::warn(&format!("the global shortcuts portal failed: {problem}"));
                report(PortalState::Unavailable);
            }
        });
    }
}

enum PortalEvent {
    Activated(String),
    Changed(Vec<(String, String)>),
    Closed,
}

/// One session, from bind to close. The session is closed on every way
/// out: rein replacing or closing it, the desktop declining, the portal
/// ending it, or an error.
async fn run(
    app: &AppHandle,
    trigger: &str,
    description: &str,
    stopped: tokio::sync::oneshot::Receiver<()>,
    report: &impl Fn(PortalState),
) -> Result<(), ashpd::Error> {
    let portal = GlobalShortcuts::new().await?;
    let session = portal.create_session().await?;
    let mut stopped = stopped;
    let listen = async {
        let shortcut = NewShortcut::new(SHORTCUT_ID, description).preferred_trigger(trigger);
        let answer = portal
            .bind_shortcuts(&session, &[shortcut], None)
            .await?
            .response();
        let bound = match answer {
            Ok(bound) => bound,
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
                report(PortalState::Declined);
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let state = lifecycle::portal_outcome(
            SHORTCUT_ID,
            bound
                .shortcuts()
                .iter()
                .map(|shortcut| (shortcut.id(), shortcut.trigger_description())),
        );
        let is_bound = matches!(state, PortalState::Bound { .. });
        report(state);
        if !is_bound {
            return Ok(());
        }
        let activated = portal
            .receive_activated()
            .await?
            .map(|event| PortalEvent::Activated(event.shortcut_id().to_owned()));
        let changed = portal.receive_shortcuts_changed().await?.map(|event| {
            PortalEvent::Changed(
                event
                    .shortcuts()
                    .iter()
                    .map(|shortcut| {
                        (
                            shortcut.id().to_owned(),
                            shortcut.trigger_description().to_owned(),
                        )
                    })
                    .collect(),
            )
        });
        let closed = session
            .receive_closed()
            .await?
            .map(|()| PortalEvent::Closed);
        let events = stream::select(activated, stream::select(changed, closed));
        let mut events = std::pin::pin!(events);
        while let Some(event) = events.next().await {
            match event {
                PortalEvent::Activated(id) if id == SHORTCUT_ID => super::trigger(app),
                PortalEvent::Activated(_) => {}
                PortalEvent::Changed(shortcuts) => report(lifecycle::portal_outcome(
                    SHORTCUT_ID,
                    shortcuts
                        .iter()
                        .map(|(id, trigger)| (id.as_str(), trigger.as_str())),
                )),
                PortalEvent::Closed => break,
            }
        }
        // The portal ended the session on its own.
        report(PortalState::Unavailable);
        Ok(())
    };
    let listen = std::pin::pin!(listen);
    let outcome = match select(listen, &mut stopped).await {
        Either::Left((outcome, _)) => outcome,
        // rein replaced or closed the session.
        Either::Right(_) => Ok(()),
    };
    let _ = session.close().await;
    outcome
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
