//! Shell settings that must be known before the UI loads.
//!
//! "Keep running in tray" changes where the window's close button puts the
//! window (closing never quits; see `lifecycle::close_target`), so the Rust
//! shell reads it during setup and owns the file. The view reads and
//! writes the same value through `shell_settings` and
//! `shell_set_keep_in_tray`. The other startup switch, "Open at login", is the
//! autostart plugin's own registration and needs no file here.
//!
//! A tray icon can fail to be created (no appindicator, a locked-down desktop,
//! an unsupported session). Hiding the window when there is no tray would
//! leave the app with no window and no way back, so the shell records whether
//! the tray exists and only honours the choice when it does; without it the
//! window is minimized instead (or, on macOS, hidden to the Dock).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::diagnostics;
use crate::lifecycle::{self, CloseTarget};

/// File name under the app's configuration directory.
const FILE_NAME: &str = "shell.json";

/// The shell's persisted choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellSettings {
    /// Closing the main window hides it to the tray instead of minimizing it.
    pub keep_in_tray: bool,
}

/// What the view reads: the persisted choice plus live shell capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ShellSettingsView {
    pub keep_in_tray: bool,
    /// Whether this run actually created a tray icon.
    pub tray_available: bool,
    /// Where closing the window puts it now, so the view can say so.
    pub close_target: CloseTarget,
}

/// The copy the window handler reads on every close request.
#[derive(Default)]
pub struct ShellSettingsState(pub Mutex<ShellSettings>);

/// Whether the tray icon was created during setup.
#[derive(Default)]
pub struct TrayAvailability(pub AtomicBool);

fn lock(state: &ShellSettingsState) -> MutexGuard<'_, ShellSettings> {
    state.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the close button puts the window in this run.
///
/// The tray needs both the choice and a working tray icon; otherwise the
/// window would disappear with no way to bring it back.
pub fn close_target(state: &ShellSettingsState, tray: &TrayAvailability) -> CloseTarget {
    target_for(lock(state).keep_in_tray, tray)
}

fn target_for(keep_in_tray: bool, tray: &TrayAvailability) -> CloseTarget {
    lifecycle::close_target(
        keep_in_tray,
        tray.0.load(Ordering::Relaxed),
        cfg!(target_os = "macos"),
    )
}

fn file_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|directory| directory.join(FILE_NAME))
        .map_err(|error| format!("the app configuration directory is unavailable: {error}"))
}

fn read_from(path: &Path) -> ShellSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return ShellSettings::default();
    };
    match serde_json::from_str::<ShellSettings>(&raw) {
        Ok(settings) => settings,
        Err(error) => {
            diagnostics::warn(&format!(
                "ignoring unreadable shell settings at {}: {error}",
                path.display()
            ));
            ShellSettings::default()
        }
    }
}

fn write_to(path: &Path, settings: ShellSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&settings)
        .map_err(|error| format!("could not encode the shell settings: {error}"))?;
    write_atomic(path, format!("{body}\n").as_bytes())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Writes a small file through a synced temporary file and a rename: a crash
/// or a power cut leaves the old file or the new one (ADR-262).
pub(crate) fn write_atomic(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let staging = path.with_extension("json.part");
    let written = (|| {
        let mut file = fs::File::create(&staging)?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&staging);
        return written;
    }
    // Make the rename itself durable, not just the bytes it points at.
    #[cfg(unix)]
    if let Some(Ok(directory)) = path.parent().map(fs::File::open) {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Reads a list the shell keeps. `None` is a missing or unreadable file, or
/// one that was moved out of the way of the next save, by the daemon's rule
/// (ADR-262): a damaged file becomes `<name>.corrupt-<time>.json`, and whole
/// JSON of another shape, which a newer rein wrote, waits as
/// `<name>.unread.json`. With no file at `path` one that waits is taken back
/// once it reads.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let kept = path.with_extension("unread.json");
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let value = serde_json::from_slice(&fs::read(&kept).ok()?).ok()?;
            let _ = fs::rename(&kept, path);
            return Some(value);
        }
        Err(error) => {
            diagnostics::warn(&format!("could not read {}: {error}", path.display()));
            return None;
        }
    };
    let error = match serde_json::from_slice(&raw) {
        Ok(value) => return Some(value),
        Err(error) => error,
    };
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let aside = path.with_extension(format!("corrupt-{seconds}.json"));
    let to = if serde_json::from_slice::<serde::de::IgnoredAny>(&raw).is_ok() {
        // An older one that waits is of no more use than a damaged one.
        if kept.exists() {
            let _ = fs::rename(&kept, &aside);
        }
        kept
    } else {
        aside
    };
    diagnostics::warn(&format!(
        "{} can't be used (line {}, column {}); moving it to {}",
        path.display(),
        error.line(),
        error.column(),
        to.display()
    ));
    let _ = fs::rename(path, &to);
    None
}

/// What was set aside in `dir`, for the stores' tests.
#[cfg(test)]
pub(crate) fn set_aside_in(dir: &Path) -> Vec<Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".corrupt-"))
        .map(|path| fs::read(path).unwrap())
        .collect()
}

/// Reads the persisted settings, falling back to "minimize on close".
pub fn load(app: &AppHandle) -> ShellSettings {
    file_path(app)
        .map(|path| read_from(&path))
        .unwrap_or_default()
}

fn view(settings: ShellSettings, tray: &TrayAvailability) -> ShellSettingsView {
    ShellSettingsView {
        keep_in_tray: settings.keep_in_tray,
        tray_available: tray.0.load(Ordering::Relaxed),
        close_target: target_for(settings.keep_in_tray, tray),
    }
}

/// What the view reads on mount.
#[tauri::command]
pub fn shell_settings(
    state: State<'_, ShellSettingsState>,
    tray: State<'_, TrayAvailability>,
) -> ShellSettingsView {
    view(*lock(&state), &tray)
}

/// Persists the tray choice and returns what is now in force.
#[tauri::command]
pub fn shell_set_keep_in_tray(
    app: AppHandle,
    state: State<'_, ShellSettingsState>,
    tray: State<'_, TrayAvailability>,
    enabled: bool,
) -> Result<ShellSettingsView, String> {
    if enabled && !tray.0.load(Ordering::Relaxed) {
        // Without a tray the window could only be hidden with no way back.
        // Refuse instead of persisting a choice that cannot apply.
        return Err(
            "No tray icon is available in this session, so closing the window would leave no way back."
                .into(),
        );
    }
    let next = ShellSettings {
        keep_in_tray: enabled,
    };
    write_to(&file_path(&app)?, next)?;
    *lock(&state) = next;
    diagnostics::info(if enabled {
        "closing the window now keeps rein in the tray"
    } else {
        "closing the window no longer hides rein in the tray"
    });
    Ok(view(next, &tray))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_path() -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "rein-shell-settings-{}-{stamp}/shell.json",
            std::process::id()
        ))
    }

    #[test]
    fn round_trips_the_tray_choice() {
        let path = scratch_path();
        write_to(&path, ShellSettings { keep_in_tray: true }).expect("write");
        assert_eq!(read_from(&path), ShellSettings { keep_in_tray: true });
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn a_failed_write_keeps_the_old_choice() {
        let path = scratch_path();
        write_to(&path, ShellSettings { keep_in_tray: true }).expect("write");
        // Nothing can be staged while a folder has the temporary file's name.
        let staging = path.with_extension("json.part");
        fs::create_dir(&staging).expect("folder");
        assert!(write_to(&path, ShellSettings::default()).is_err());
        assert_eq!(read_from(&path), ShellSettings { keep_in_tray: true });
        fs::remove_dir(&staging).expect("remove");
        write_to(&path, ShellSettings::default()).expect("write again");
        assert_eq!(read_from(&path), ShellSettings::default());
        assert!(!staging.exists());
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn a_missing_or_broken_file_means_no_tray() {
        let path = scratch_path();
        assert_eq!(read_from(&path), ShellSettings::default());

        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(&path, "{not json").expect("write");
        assert_eq!(read_from(&path), ShellSettings::default());
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn a_file_without_the_field_keeps_the_default() {
        let path = scratch_path();
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(&path, "{}\n").expect("write");
        assert!(!read_from(&path).keep_in_tray);
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn a_missing_tray_never_hides_the_window_to_it() {
        let state = ShellSettingsState(Mutex::new(ShellSettings { keep_in_tray: true }));
        let tray = TrayAvailability(AtomicBool::new(false));
        assert_ne!(close_target(&state, &tray), CloseTarget::Tray);
        tray.0.store(true, Ordering::Relaxed);
        assert_eq!(close_target(&state, &tray), CloseTarget::Tray);
        lock(&state).keep_in_tray = false;
        assert_ne!(close_target(&state, &tray), CloseTarget::Tray);
    }

    #[test]
    fn the_view_reports_what_the_shell_can_do() {
        let tray = TrayAvailability(AtomicBool::new(false));
        let without = view(ShellSettings { keep_in_tray: true }, &tray);
        assert!(!without.tray_available);
        assert_ne!(without.close_target, CloseTarget::Tray);
        tray.0.store(true, Ordering::Relaxed);
        let with = view(ShellSettings { keep_in_tray: true }, &tray);
        assert!(with.tray_available);
        assert_eq!(with.close_target, CloseTarget::Tray);
    }

    #[test]
    fn the_view_names_where_the_window_goes_on_close() {
        let tray = TrayAvailability(AtomicBool::new(true));
        let target = view(
            ShellSettings {
                keep_in_tray: false,
            },
            &tray,
        )
        .close_target;
        let expected = if cfg!(target_os = "macos") {
            "dock"
        } else {
            "taskbar"
        };
        assert_eq!(
            serde_json::to_value(target).expect("encode"),
            serde_json::json!(expected)
        );
    }
}
