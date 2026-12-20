//! The processes the shell starts besides the local daemon: SSH forwards
//! (ADR-142) and desktop-supervised WSL daemons (ADR-179).
//!
//! They stop on every way out: `RunEvent::Exit`, and an update install, which
//! on Windows ends this process inside the updater without `RunEvent::Exit`
//! (t3code #35018). An install that did not start brings them back.

use tauri::{AppHandle, Manager};

use crate::{diagnostics, ssh, wsl};

/// What [`stop`] stopped.
#[must_use]
pub struct Stopped {
    ssh_forwards: usize,
}

/// Stops the SSH forwards and the supervised WSL daemons.
pub fn stop(app: &AppHandle) -> Stopped {
    let ssh_forwards = app.state::<ssh::SshState>().stop_all();
    app.state::<wsl::WslState>().stop_supervised();
    Stopped { ssh_forwards }
}

/// Starts again what [`stop`] stopped.
pub fn resume(app: &AppHandle, stopped: Stopped) {
    if stopped.ssh_forwards > 0 {
        // The same call the view makes; it starts every computer's forward.
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            if ssh::ssh_forwards_run(handle).await.is_err() {
                diagnostics::warn("the SSH forwards did not start again");
            }
        });
    }
    app.state::<wsl::WslState>().resume_supervised();
    wsl::spawn_background_reconcile(app.clone());
}
