//! Desktop app updates (ADR-043), following t3code's desktop updater.
//!
//! - The shell checks 15 s after launch and then every four hours while the
//!   auto-check toggle is on. A check that cannot run is logged; a failed
//!   background check keeps an update that is already downloaded.
//! - When a check finds a newer release, the shell downloads and verifies it
//!   in the background and keeps the bytes in memory. Nothing installs on its
//!   own: the view offers "Restart to update" and the person chooses when.
//! - Installing re-checks first (a release published since the download
//!   replaces it), records `{fromVersion, targetVersion}`, stops the local
//!   daemon and waits for it (`DaemonState::stop_for_update`), then hands the
//!   bytes to the installer and relaunches. On the next launch a record whose
//!   `fromVersion` is still the running version means the update did not
//!   apply, and the view says so.
//! - If the install fails, the daemon is started again, the quitting flag is
//!   cleared and the error is reported; the app keeps working.
//!
//! Check, download and install are single-flight. The view only renders: it
//! calls the `app_update_*` commands and listens for one `rein://update-state`
//! event that carries the whole [`UpdateStatus`].

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::daemon::{self, DaemonState};
use crate::diagnostics;
use crate::lifecycle::Quitting;
use crate::shutdown::UpdateStopError;
use crate::stall;
use crate::tray;
use crate::update_machine::{
    self as machine, Action, InstallAdmission, InstallOrigin, InstallRecord, UpdateStatus,
};

/// Wait this long after launch so the window and daemon get the first seconds.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);

/// Time between automatic checks.
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

/// A check that has not answered by now counts as failed, so the re-check
/// before an install can never hold up the restart for long.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// The one event the view listens to.
pub const EVENT_STATE: &str = "rein://update-state";

/// Logged reasons; the view words each failure itself, by `errorContext`.
const CHECK_FAILED: &str = "The update server could not be reached.";
const DOWNLOAD_FAILED: &str = "The update did not download.";
const INSTALL_FAILED: &str = "The update could not be installed.";

/// Shell-owned updater state.
pub struct UpdateState {
    inner: Mutex<Inner>,
}

struct Inner {
    status: UpdateStatus,
    /// The release the endpoint offered in the last successful check.
    pending: Option<Update>,
    /// A verified download, ready for the installer.
    download: Option<Downloaded>,
    /// The action in flight, if any.
    action: Option<Action>,
}

impl Inner {
    /// Every change to what the view sees goes through here, so each new
    /// state carries the next revision (the view drops older ones).
    fn apply(&mut self, reduce: impl FnOnce(&UpdateStatus) -> UpdateStatus) {
        let next = reduce(&self.status);
        self.status = machine::revised(&self.status, next);
    }
}

struct Downloaded {
    version: String,
    update: Update,
    bytes: Vec<u8>,
}

impl UpdateState {
    /// Builds the initial state: disabled when this build cannot update
    /// itself, and with the version of an update that did not apply.
    pub fn new(app: &AppHandle) -> Self {
        let current = app.package_info().version.to_string();
        let enabled = updater_enabled(app);
        let mut status = machine::initial(current.clone(), enabled, true);
        if let Some(path) = install_record_path(app) {
            status.not_applied_version = machine::read_not_applied(&path, &current);
        }
        if let Some(version) = &status.not_applied_version {
            diagnostics::warn(&format!(
                "the update to {version} did not apply; still running {current}"
            ));
        }
        if !enabled {
            diagnostics::info("updates are off: this build has no updater endpoint or key");
        }
        Self {
            inner: Mutex::new(Inner {
                status,
                pending: None,
                download: None,
                action: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn snapshot(&self) -> UpdateStatus {
        self.lock().status.clone()
    }
}

/// Whether this build can update itself: the updater plugin is configured and
/// the signing key is a real one, not the development placeholder.
fn updater_enabled(app: &AppHandle) -> bool {
    let key = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|config| config.get("pubkey"))
        .and_then(|key| key.as_str())
        .unwrap_or_default()
        .trim();
    !key.is_empty() && !key.starts_with("__") && app.updater().is_ok()
}

fn install_record_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|directory| directory.join(machine::INSTALL_RECORD_FILE))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn emit(app: &AppHandle, status: &UpdateStatus) {
    let _ = app.emit(EVENT_STATE, status);
    crate::remote_updates::announce_available(app, status);
}

/// Applies a reducer and announces the result.
fn update_status(
    app: &AppHandle,
    reduce: impl FnOnce(&UpdateStatus) -> UpdateStatus,
) -> UpdateStatus {
    let status = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        inner.apply(reduce);
        inner.status.clone()
    };
    emit(app, &status);
    status
}

fn quitting(app: &AppHandle) -> bool {
    app.state::<Quitting>().is_set()
}

/// The state after the endpoint offered `update`. An offer that is not newer
/// than the download already here (a stale or rolled-back feed) changes
/// nothing: the download stays ready.
fn offered(status: &UpdateStatus, update: &Update, checked_at: u64) -> UpdateStatus {
    if machine::is_stale_offer(status.downloaded_version.as_deref(), &update.version) {
        machine::on_no_update(status, checked_at)
    } else {
        machine::on_update_available(status, &update.version, update.body.clone(), checked_at)
    }
}

async fn check_endpoint(app: &AppHandle) -> Result<Option<Update>, String> {
    let updater = app.updater().map_err(|error| error.to_string())?;
    match tokio::time::timeout(CHECK_TIMEOUT, updater.check()).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("the check timed out".to_owned()),
    }
}

/// Takes the single action slot for `action`, unless another action runs,
/// updates are off, or the app is quitting.
fn admit(app: &AppHandle, action: Action) -> bool {
    let state = app.state::<UpdateState>();
    let mut inner = state.lock();
    if !inner.status.enabled || inner.action.is_some() || quitting(app) {
        return false;
    }
    inner.action = Some(action);
    true
}

/// Frees the action slot and returns the state.
fn release(app: &AppHandle) -> UpdateStatus {
    let state = app.state::<UpdateState>();
    let mut inner = state.lock();
    inner.action = None;
    inner.status.clone()
}

/// One check, run by whoever holds the action slot. Returns the offered
/// release, if any.
async fn check_held(app: &AppHandle) -> Option<Update> {
    update_status(app, |status| machine::on_check_start(status, now_ms()));
    let outcome = check_endpoint(app).await;
    let checked_at = now_ms();
    let (status, offer) = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        let offer = match outcome {
            Ok(Some(update)) => {
                inner.apply(|status| offered(status, &update, checked_at));
                inner.pending = Some(update.clone());
                Some(update)
            }
            Ok(None) => {
                inner.pending = None;
                inner.apply(|status| machine::on_no_update(status, checked_at));
                None
            }
            Err(error) => {
                diagnostics::info(&format!("update check did not complete: {error}"));
                inner.apply(|status| machine::on_check_failure(status, CHECK_FAILED, checked_at));
                None
            }
        };
        (inner.status.clone(), offer)
    };
    emit(app, &status);
    offer
}

/// Downloads and verifies `update`, run by whoever holds the action slot,
/// keeping the bytes in memory. Returns the version now ready; a download
/// already here stays ready when this one fails.
///
/// A download that receives nothing for [`stall::DOWNLOAD_STALL`] fails like
/// any other, so a dead connection cannot hold the action slot forever.
async fn download_held(app: &AppHandle, update: Update) -> Result<String, ()> {
    update_status(app, machine::on_download_start);
    diagnostics::info(&format!("downloading rein {}", update.version));

    let mut received = 0_u64;
    let mut last_percent = Some(0);
    let progress = stall::Progress::new();
    let download = update.download(
        |chunk, total| {
            progress.touch();
            received = received.saturating_add(chunk as u64);
            let percent = machine::percent(received, total);
            if percent != last_percent {
                last_percent = percent;
                update_status(app, |status| machine::on_download_progress(status, percent));
            }
        },
        || {},
    );
    let result = match stall::until_stalled(download, &progress, stall::DOWNLOAD_STALL).await {
        Ok(downloaded) => downloaded.map_err(|error| error.to_string()),
        Err(stalled) => Err(stalled.to_string()),
    };

    let (status, ready) = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        let ready = match result {
            Ok(bytes) => {
                diagnostics::info(&format!("downloaded rein {}", update.version));
                let version = update.version.clone();
                inner.apply(|status| machine::on_download_complete(status, &version));
                inner.download = Some(Downloaded {
                    version: version.clone(),
                    update,
                    bytes,
                });
                Ok(version)
            }
            Err(error) => {
                diagnostics::warn(&format!("update download failed: {error}"));
                let retained_notes = inner
                    .download
                    .as_ref()
                    .and_then(|download| download.update.body.clone());
                inner.apply(|status| {
                    machine::on_download_failure(status, DOWNLOAD_FAILED, retained_notes)
                });
                Err(())
            }
        };
        (inner.status.clone(), ready)
    };
    emit(app, &status);
    ready
}

/// One check. With `auto_download`, a newer release starts downloading in
/// the background. A check while another action runs changes nothing.
pub(crate) async fn run_check(app: &AppHandle, auto_download: bool) -> UpdateStatus {
    if !admit(app, Action::Check) {
        return app.state::<UpdateState>().snapshot();
    }
    check_held(app).await;
    let status = release(app);
    if auto_download && machine::can_download(&status) {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            run_download(&handle).await;
        });
    }
    status
}

/// Downloads the offered release, unless another action runs.
pub(crate) async fn run_download(app: &AppHandle) -> UpdateStatus {
    let update = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        let ready = machine::can_download(&inner.status) && inner.action.is_none();
        let update = inner.pending.clone().filter(|update| {
            inner.status.available_version.as_deref() == Some(update.version.as_str())
        });
        match update {
            Some(update) if ready && !quitting(app) => {
                inner.action = Some(Action::Download);
                update
            }
            _ => return inner.status.clone(),
        }
    };
    let _ = download_held(app, update).await;
    release(app)
}

/// Reserves the install action and returns the version it is admitted for,
/// or `None` when it was refused. A check that is landing gets a bounded
/// wait, as in t3code.
async fn reserve_install(app: &AppHandle, expected: Option<&str>) -> Option<String> {
    let deadline = tokio::time::Instant::now() + CHECK_TIMEOUT;
    loop {
        {
            let state = app.state::<UpdateState>();
            let mut inner = state.lock();
            let ready = inner
                .download
                .as_ref()
                .map(|download| download.version.clone());
            match machine::admit_install(
                &inner.status,
                inner.action,
                quitting(app),
                ready.as_deref(),
                expected,
            ) {
                InstallAdmission::Admitted(version) => {
                    inner.action = Some(Action::Install);
                    return Some(version);
                }
                InstallAdmission::Refused => return None,
                InstallAdmission::Wait if tokio::time::Instant::now() >= deadline => {
                    return None;
                }
                InstallAdmission::Wait => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Stops the daemon, installs the bytes of `authorized` and relaunches. The
/// caller holds the install action; it is released on every way out.
async fn install_held(app: &AppHandle, authorized: &str) -> UpdateStatus {
    let downloaded = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        // Only bytes of the admitted version are installed, whatever ran
        // in between.
        let matches = inner.status.downloaded_version.as_deref() == Some(authorized)
            && inner
                .download
                .as_ref()
                .is_some_and(|download| download.version == authorized);
        // Start the handoff before anything is stopped: the tray stops
        // hiding the window, a quit is deferred until the installer has
        // started, background checks and new installs stand down, and nothing
        // starts the daemon again behind this install. A quit already under
        // way wins: nothing has been stopped or written yet.
        if !matches || !app.state::<Quitting>().begin_handoff() {
            inner.action = None;
            return inner.status.clone();
        }
        let Some(download) = inner.download.take() else {
            app.state::<Quitting>().handoff_failed();
            inner.action = None;
            return inner.status.clone();
        };
        download
    };

    diagnostics::info(&format!(
        "stopping reind before installing rein {}",
        downloaded.version
    ));
    let stopper = app.clone();
    let deadline = std::time::Instant::now() + crate::shutdown::UPDATE_STOP_BUDGET;
    let stopped = tauri::async_runtime::spawn_blocking(move || {
        stopper.state::<DaemonState>().stop_for_update(deadline)
    })
    .await
    .unwrap_or_else(|error| {
        Err(UpdateStopError::Unverified(format!(
            "the stop did not finish: {error}"
        )))
    });
    // The installer runs only on a verified exit. Otherwise it would fail to
    // replace a running reind.exe on Windows, or relaunch onto the old
    // daemon; keep the download and let the person try again.
    if let Err(error) = stopped {
        diagnostics::warn(&format!(
            "not installing rein {}: {error}",
            downloaded.version
        ));
        return recover_failed_install(app, None, downloaded);
    }

    // Written as late as possible, right before the installer: an app that
    // exits before this point leaves no record, so the next launch cannot
    // report a false "did not apply".
    let record_path = install_record_path(app);
    if let Some(path) = &record_path {
        let record = InstallRecord {
            from_version: app.package_info().version.to_string(),
            target_version: downloaded.version.clone(),
        };
        if let Err(error) = machine::write_install_record(path, &record) {
            diagnostics::warn(&format!("could not record the update install: {error}"));
        }
    }

    diagnostics::info(&format!("installing rein {}", downloaded.version));
    // Windows: the plugin starts the installer and exits this process inside
    // `install`, skipping `RunEvent::Exit`; that is why the daemon was
    // stopped above. Elsewhere the new bundle is in place when this returns.
    match downloaded.update.install(&downloaded.bytes) {
        Ok(()) => {
            diagnostics::info("update installed; relaunching");
            // Goes through `RunEvent::Exit`: the handoff is set, the sidecar
            // is already stopped, and the single-instance lock is released
            // before the new process starts. Tauri ignores `prevent_exit` for
            // a restart, and `lib.rs` defers only other exit requests.
            app.restart()
        }
        Err(error) => {
            diagnostics::warn(&format!("update install failed: {error}"));
            recover_failed_install(app, record_path, downloaded)
        }
    }
}

/// Puts the app back the way it was after an install that failed.
///
/// The failure is published and the install action freed before the daemon
/// restart starts, and the restart runs in the background: it can wait on a
/// launch still stuck in process creation (the reason the stop timed out),
/// and the person must be able to see the error and try again meanwhile.
fn recover_failed_install(
    app: &AppHandle,
    record_path: Option<PathBuf>,
    downloaded: Downloaded,
) -> UpdateStatus {
    if let Some(path) = &record_path {
        machine::remove_install_record(path);
    }
    let mut published = None;
    // A quit asked for during the handoff was deferred; it is carried out
    // instead of bringing the app back.
    let exit_now = app.state::<Quitting>().end_failed_handoff(
        // On Windows the plugin's before-exit hook already hid the window and
        // removed the tray icon before the installer failed to start.
        || tray::restore(app),
        || {
            let status = {
                let state = app.state::<UpdateState>();
                let mut inner = state.lock();
                inner.download = Some(downloaded);
                inner.apply(|status| machine::on_install_failure(status, INSTALL_FAILED));
                inner.action = None;
                inner.status.clone()
            };
            emit(app, &status);
            published = Some(status);
        },
        || {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                if !daemon::restart_after_failed_install(&handle).await {
                    diagnostics::warn("reind did not come back after the failed update install");
                }
            });
        },
    );
    if exit_now {
        diagnostics::info("quitting as asked during the update handoff");
        app.exit(0);
    }
    published.unwrap_or_else(|| app.state::<UpdateState>().snapshot())
}

/// Checks on launch and then every four hours while the toggle is on.
pub fn spawn_background_checks(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            let auto_check = app.state::<UpdateState>().snapshot().auto_check;
            if auto_check && !quitting(&app) {
                run_check(&app, true).await;
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

/// The current update state without contacting the server.
#[tauri::command]
pub fn app_update_state(state: State<'_, UpdateState>) -> UpdateStatus {
    state.snapshot()
}

/// Checks now; a newer release starts downloading in the background. A
/// check while a download or install runs is a no-op.
#[tauri::command]
pub async fn app_update_check(app: AppHandle) -> UpdateStatus {
    run_check(&app, true).await
}

/// Retries a download that failed.
#[tauri::command]
pub async fn app_update_download(app: AppHandle) -> UpdateStatus {
    run_download(&app).await
}

/// Turns the background check on or off.
#[tauri::command]
pub fn app_update_set_auto(app: AppHandle, enabled: bool) -> UpdateStatus {
    update_status(&app, |status| machine::with_auto_check(status, enabled))
}

/// Restarts into the downloaded update.
///
/// Reserves the install first (single-flight), and only then reads the
/// version it installs: the download the person was shown, which must match
/// `expected_version` when the view sends one. Then re-checks under that
/// reservation, as t3code's `installWithExpectedVersion` does: when a newer
/// release appeared since the download, that one is downloaded and installed
/// instead; if it fails to download, the admitted one is installed. Nothing
/// else can touch the download meanwhile. Returns only when the install did
/// not happen; the state then says why.
#[tauri::command]
pub async fn app_update_install(app: AppHandle, expected_version: Option<String>) -> UpdateStatus {
    install(&app, expected_version.as_deref()).await
}

/// [`app_update_install`] (`InstallOrigin::Local`), and the install of an
/// update another rein committed (`InstallOrigin::Remote`, ADR-095). `None`
/// when the install was not admitted at all.
///
/// Only the person's own "Restart to update" re-checks the feed under the
/// reservation. A remote commit installs exactly the version it prepared and
/// the person agreed to there, so a release published since is never swapped
/// in under that consent; the asking rein proves that same version.
pub(crate) async fn install_admitted(
    app: &AppHandle,
    expected_version: Option<&str>,
    origin: InstallOrigin,
) -> Option<UpdateStatus> {
    let admitted = reserve_install(app, expected_version).await?;

    let mut authorized = admitted;
    if machine::rechecks_before_install(origin) {
        if let Some(update) = check_held(app).await {
            if machine::is_newer(&update.version, &authorized) {
                if let Ok(version) = download_held(app, update).await {
                    authorized = version;
                }
            }
        }
    }

    Some(install_held(app, &authorized).await)
}

async fn install(app: &AppHandle, expected_version: Option<&str>) -> UpdateStatus {
    match install_admitted(app, expected_version, InstallOrigin::Local).await {
        Some(status) => status,
        None => app.state::<UpdateState>().snapshot(),
    }
}
