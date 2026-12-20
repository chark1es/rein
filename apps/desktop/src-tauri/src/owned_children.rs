//! The processes the shell starts besides the local daemon: SSH forwards
//! (ADR-142) and desktop-supervised WSL daemons (ADR-179).
//!
//! They stop on every way out: `RunEvent::Exit`, and an update install, which
//! on Windows ends this process inside the updater without `RunEvent::Exit`
//! (t3code #35018). An install that did not start brings them back.
//!
//! Stopping also closes both registries to new starts: a start serialised
//! behind the stop, a queued restore or an add finishing meanwhile spawns
//! nothing, and a restore or WSL start from before a stop (and a later
//! resume) is stale and spawns nothing either.

use tauri::{AppHandle, Manager};

use crate::{diagnostics, ssh, wsl};

/// What [`stop`] stopped.
#[must_use]
pub struct Stopped {
    ssh_forwards: usize,
}

/// Stops the SSH forwards and the supervised WSL daemons, and starts none
/// until [`resume`].
pub fn stop(app: &AppHandle) -> Stopped {
    let ssh_forwards = app.state::<ssh::SshState>().close_all();
    app.state::<wsl::WslState>().stop_supervised();
    Stopped { ssh_forwards }
}

/// Starts again what [`stop`] stopped.
pub fn resume(app: &AppHandle, stopped: Stopped) {
    // Reopened even when none ran, so the view can still start them later.
    let generation = app.state::<ssh::SshState>().reopen();
    if stopped.ssh_forwards > 0 {
        // Starts every computer's forward, unless the app quits (or stops
        // them again) before this runs.
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            if ssh::restore_forwards(handle, generation).await.is_err() {
                diagnostics::warn("the SSH forwards did not start again");
            }
        });
    }
    app.state::<wsl::WslState>().resume_supervised();
    wsl::spawn_background_reconcile(app.clone());
}
