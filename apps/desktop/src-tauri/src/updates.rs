//! Desktop app updates (ADR-043), following t3code's desktop updater.
//!
//! - The shell checks 15 s after launch and then hourly by the wall clock
//!   while the auto-check toggle is on, so a laptop that slept checks soon
//!   after it wakes; a failed check is tried once more two minutes later
//!   (`CheckSchedule`, t3code #47132). A failed check keeps an update that is
//!   already downloaded or offered.
//! - When a check finds a newer release, the shell downloads it to a file in
//!   the app's cache folder and verifies it; memory keeps only the path
//!   (`update_files`). Nothing installs on its own: the view offers "Restart
//!   to update" and the person chooses when.
//! - A download that breaks off is resumed from the bytes it has
//!   (`update_resume`). A bundle that arrives but cannot be used is left alone
//!   by the background for a day (`DownloadRetry`); Retry always works. The
//!   verified file outlives the app: the next launch verifies it again
//!   instead of downloading it (ADR-261).
//! - Installing re-checks first (a release published since the download
//!   replaces it), reads the file back and verifies it before anything
//!   stops (a file that is gone, cut short or corrupt is downloaded once
//!   more; if that fails, nothing stops and the download can be retried),
//!   records
//!   `{fromVersion, targetVersion, startedAtMs}`, stops the local daemon and
//!   waits for it (`DaemonState::stop_for_update`), stops the SSH forwards and
//!   supervised WSL daemons (`owned_children`), then hands the file's bytes to
//!   the installer and relaunches. On the next launch a record whose
//!   `fromVersion` is still the running version means the update did not
//!   apply, and the view says so. On Windows, a launch while the installer
//!   still runs exits instead, and one that cannot tell starts no daemon and
//!   looks again until five minutes after the install began before saying
//!   so (t3code #52091). One [`LaunchDecision`] drives both the daemon start
//!   and the notice.
//! - If the install fails, the daemon and the other children are started
//!   again, the quitting flag is cleared and the error is reported; the app
//!   keeps working.
//!
//! Check, download and install are single-flight. The view only renders: it
//! calls the `app_update_*` commands and listens for one `rein://update-state`
//! event that carries the whole [`UpdateStatus`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

use crate::daemon::{self, DaemonState};
use crate::diagnostics;
use crate::lifecycle::Quitting;
use crate::managed_updates;
use crate::owned_children;
use crate::shutdown::UpdateStopError;
use crate::stall;
use crate::tray;
use crate::update_files;
use crate::update_machine::{
    self as machine, Action, CheckSchedule, DownloadRetry, InstallAdmission, InstallOrigin,
    InstallRecord, InstallRecordState, InstallerProbe, LaunchDecision, UpdateStatus,
};

use crate::update_resume::{self as resume, Answer, Held};

/// Wait this long after launch so the window and daemon get the first seconds.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);

/// How often the background loop asks whether a check is due
/// ([`CheckSchedule::due`] decides by the wall clock).
const CHECK_TICK: Duration = Duration::from_secs(60);

/// The folder in the app's cache that holds the downloaded update.
const UPDATE_DIR: &str = "updates";

/// What the download says it is. Generic on purpose.
const USER_AGENT: &str = "rein-desktop-updater";

/// A check that has not answered by now counts as failed, so the re-check
/// before an install can never hold up the restart for long.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a launch held back by an install that may still be running
/// looks again.
const INSTALL_POLL: Duration = Duration::from_secs(2);

/// The one event the view listens to.
pub const EVENT_STATE: &str = "rein://update-state";

/// Logged reasons; the view words each failure itself, by `errorContext`.
const CHECK_FAILED: &str = "The update server could not be reached.";
const DOWNLOAD_FAILED: &str = "The update did not download.";
const INSTALL_FAILED: &str = "The update could not be installed.";

/// Shell-owned updater state.
pub struct UpdateState {
    inner: Mutex<Inner>,
    /// What this launch does about an install that may not have applied.
    launch: LaunchDecision,
}

struct Inner {
    status: UpdateStatus,
    /// The release the endpoint offered in the last successful check.
    pending: Option<Update>,
    /// A verified download, ready for the installer.
    download: Option<Downloaded>,
    /// The action in flight, if any.
    action: Option<Action>,
    /// When the next background check is due.
    schedule: CheckSchedule,
}

impl Inner {
    /// Every change to what the view sees goes through here, so each new
    /// state carries the next revision (the view drops older ones).
    fn apply(&mut self, reduce: impl FnOnce(&UpdateStatus) -> UpdateStatus) {
        let next = reduce(&self.status);
        self.status = machine::revised(&self.status, next);
    }
}

/// A verified download, kept on disk; the bytes are read back only to
/// install.
struct Downloaded {
    version: String,
    update: Update,
    path: PathBuf,
}

impl UpdateState {
    /// Builds the initial state: disabled when this build cannot update
    /// itself, and with the version of an update that did not apply.
    pub fn new(app: &AppHandle) -> Self {
        let current = app.package_info().version.to_string();
        let rules = managed_updates::rules();
        let enabled = rules.allowed && updater_enabled(app);
        let mut status = rules.apply(machine::initial(current.clone(), enabled, true));
        // A finished download of a newer version is taken up again once a
        // check offers that version (`download_held`).
        if let Some(dir) = update_dir(app) {
            update_files::prune(&dir, |version| machine::is_newer(version, &current));
        }
        let record = install_record_path(app).map_or(InstallRecordState::Clear, |path| {
            machine::read_install_record(&path, &current, now_ms(), install_grace_ms())
        });
        let launch = machine::launch_decision(record, |version, started_at_ms| {
            installer_state(app, version, started_at_ms)
        });
        if let LaunchDecision::StartNotApplied(version) = &launch {
            status.not_applied_version = Some(version.clone());
        }
        if let Some(version) = &status.not_applied_version {
            diagnostics::warn(&format!(
                "the update to {version} did not apply; still running {current}"
            ));
        }
        if !rules.allowed {
            diagnostics::info("updates are off: an administrator manages this computer");
        } else if !enabled {
            diagnostics::info("updates are off: this build has no updater endpoint or key");
        }
        Self {
            inner: Mutex::new(Inner {
                status,
                pending: None,
                download: None,
                action: None,
                schedule: CheckSchedule::default(),
            }),
            launch,
        }
    }

    /// Whether this launch should leave the running installer alone.
    pub fn installer_running(&self) -> bool {
        self.launch == LaunchDecision::LeaveToInstaller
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
    !key.is_empty() && !key.starts_with("__") && updater(app).is_ok()
}

/// The updater for this computer: the build's own endpoint, or only the
/// administrator's feed when the policy names one. The signing key is the
/// build's either way.
fn updater(app: &AppHandle) -> Result<Updater, String> {
    let Some(feed) = managed_updates::rules().feed() else {
        return app.updater().map_err(|error| error.to_string());
    };
    let manifest = url::Url::parse(&feed.manifest_url()).map_err(|error| error.to_string())?;
    let feed = feed.clone();
    app.updater_builder()
        .endpoints(vec![manifest])
        .map_err(|error| error.to_string())?
        .configure_client(move |client| client.redirect(managed_updates::within_feed(feed.clone())))
        .build()
        .map_err(|error| error.to_string())
}

/// The release the endpoint offered, as the policy lets this app use it: none
/// when the version is not allowed, and downloaded from the feed when the
/// policy names one.
fn allowed_offer(offer: Option<Update>) -> Result<Option<Update>, String> {
    let Some(mut update) = offer else {
        return Ok(None);
    };
    let rules = managed_updates::rules();
    if let Some(refusal) = rules.version_refusal(&update.version) {
        diagnostics::info(&format!("not offering an update: {refusal}"));
        return Ok(None);
    }
    update.download_url = rules.download_url(&update.version, &update.download_url)?;
    Ok(Some(update))
}

/// How long an old-version launch gives a running installer. Only the
/// Windows installer runs after the app has exited; elsewhere the new bundle
/// is in place before the relaunch.
fn install_grace_ms() -> u64 {
    if cfg!(windows) {
        machine::INSTALL_APPLY_GRACE_MS
    } else {
        0
    }
}

/// What the Windows installer of `version`, started at `started_at_ms`, is
/// doing, judged by its files in the temp folder.
#[cfg(windows)]
fn installer_state(app: &AppHandle, version: &str, started_at_ms: u64) -> InstallerProbe {
    update_files::probe_installer(
        &std::env::temp_dir(),
        &app.package_info().name,
        version,
        started_at_ms,
        update_files::open_for_writing,
    )
}

/// Only the Windows installer runs after the app exits; elsewhere the grace
/// is zero and nothing asks.
#[cfg(not(windows))]
fn installer_state(_app: &AppHandle, _version: &str, _started_at_ms: u64) -> InstallerProbe {
    InstallerProbe::Unknown
}

/// Runs before the daemon starts. While an install may still be running and
/// nothing could tell ([`LaunchDecision::Wait`]), nothing starts: an old
/// `reind.exe` would hold files the installer replaces. It looks again every
/// [`INSTALL_POLL`] until the installer is seen running (the app exits and
/// leaves it to open the new version), seen ended, or the grace has passed
/// (the install did not apply, and the view says so). Returns whether the
/// launch goes on.
pub async fn settle_pending_install(app: &AppHandle) -> bool {
    let LaunchDecision::Wait {
        target,
        remaining_ms,
    } = app.state::<UpdateState>().launch.clone()
    else {
        return true;
    };
    diagnostics::info(&format!(
        "an install of {target} may still be running; waiting before starting reind"
    ));
    let current = app.package_info().version.to_string();
    // The record's clock decides, but a clock set back cannot stretch the
    // wait past the grace this launch was given.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(remaining_ms);
    let decision = loop {
        tokio::time::sleep(INSTALL_POLL).await;
        let record = install_record_path(app).map_or(InstallRecordState::Clear, |path| {
            machine::read_install_record(&path, &current, now_ms(), install_grace_ms())
        });
        match machine::launch_decision(record, |version, started_at_ms| {
            installer_state(app, version, started_at_ms)
        }) {
            LaunchDecision::Wait { target, .. } if tokio::time::Instant::now() >= deadline => {
                break LaunchDecision::StartNotApplied(target);
            }
            LaunchDecision::Wait { .. } => {}
            decided => break decided,
        }
    };
    match decision {
        LaunchDecision::LeaveToInstaller => {
            diagnostics::info(
                "the update installer is still running; leaving it to open the new version",
            );
            app.exit(0);
            false
        }
        LaunchDecision::StartNotApplied(version) => {
            diagnostics::warn(&format!(
                "the update to {version} did not apply; still running {current}"
            ));
            update_status(app, |status| UpdateStatus {
                not_applied_version: Some(version),
                ..status.clone()
            });
            true
        }
        LaunchDecision::Start | LaunchDecision::Wait { .. } => true,
    }
}

fn update_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_cache_dir()
        .ok()
        .map(|directory| directory.join(UPDATE_DIR))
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
    let updater = updater(app)?;
    match tokio::time::timeout(CHECK_TIMEOUT, updater.check()).await {
        Ok(result) => allowed_offer(result.map_err(|error| error.to_string())?),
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
        inner.schedule.record(checked_at, outcome.is_err());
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

/// The HTTP client for `update`'s download, with the proxy and timeout the
/// updater was configured with, as the plugin's own download uses them.
///
/// TLS comes from the plugin's reqwest features; its `check`, which always
/// runs before a download, installs the crypto provider.
fn download_client(update: &Update) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().user_agent(USER_AGENT);
    if let Some(feed) = managed_updates::rules().feed() {
        builder = builder.redirect(managed_updates::within_feed(feed.clone()));
    }
    if let Some(timeout) = update.timeout {
        builder = builder.timeout(timeout);
    }
    if update.no_proxy {
        builder = builder.no_proxy();
    } else if let Some(proxy) = &update.proxy {
        let proxy = reqwest::Proxy::all(proxy.as_str()).map_err(|error| error.to_string())?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|error| error.to_string())
}

/// Why a download failed.
struct FetchError {
    reason: String,
    /// The bundle arrived but could not be used, or not kept: fetching it
    /// again soon would only end the same way ([`DownloadRetry`]).
    unusable: bool,
}

impl FetchError {
    /// The connection or the server failed.
    fn link(reason: impl ToString) -> Self {
        Self {
            reason: reason.to_string(),
            unusable: false,
        }
    }

    /// The file could not be written, or is not what was signed.
    fn unusable(reason: impl ToString) -> Self {
        Self {
            reason: reason.to_string(),
            unusable: true,
        }
    }
}

/// Streams `update` into a file in `dir`, verifies its signature, and
/// returns the verified file. Memory holds one chunk at a time while it
/// downloads, and the whole bundle only for the moment of the check. A
/// connection that breaks is taken up again where it stopped, up to
/// [`resume::RETRIES`] times; a download that fails or is dropped leaves no
/// file behind. `on_progress` gets the bytes held and the file's size.
async fn fetch_to_disk(
    update: &Update,
    dir: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, FetchError> {
    update_files::prepare_dir(dir).map_err(FetchError::unusable)?;
    let mut part = update_files::PartFile::create(update_files::part_path(dir, &update.version))
        .map_err(FetchError::unusable)?;
    let client = download_client(update).map_err(FetchError::link)?;
    let mut held = Held::default();
    let mut retry = 0;
    loop {
        let outcome = fetch_once(&client, update, &mut part, &mut held, &mut on_progress).await?;
        let reason = match outcome {
            Answer::Complete => break,
            Answer::Retry(reason) => reason,
            Answer::StartOver(reason) => {
                part.restart().map_err(FetchError::unusable)?;
                reason
            }
            Answer::Fail(reason) => return Err(FetchError::link(reason)),
            // Read to its end within the attempt.
            Answer::Continues | Answer::Whole => continue,
        };
        if retry >= resume::RETRIES {
            return Err(FetchError::link(reason));
        }
        let wait = resume::wait(retry);
        retry += 1;
        diagnostics::info(&format!(
            "the update download was interrupted ({reason}); trying again in {} s",
            wait.as_secs()
        ));
        tokio::time::sleep(wait).await;
    }
    let written = part.finish().map_err(FetchError::unusable)?;

    // The plugin verifies a buffer; read the file back once, off the async
    // threads, and keep it only when the signature holds. A check or rename
    // that fails drops `written`, which removes it.
    let verifier = update.clone();
    let ready = update_files::ready_path(dir, &update.version);
    tauri::async_runtime::spawn_blocking(move || {
        verify_file(&verifier, written.path())?;
        written.publish(&ready).map_err(|error| error.to_string())?;
        Ok(ready)
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|verified: Result<PathBuf, String>| verified)
    .map_err(FetchError::unusable)
}

/// One request of a download, written to `part` from where `held` ends:
/// [`Answer::Complete`] once the whole file is there, else what to do next.
/// An error is about the file on disk.
async fn fetch_once(
    client: &reqwest::Client,
    update: &Update,
    part: &mut update_files::PartFile,
    held: &mut Held,
    on_progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<Answer, FetchError> {
    use reqwest::header::{ACCEPT, HeaderValue};

    let mut headers = update.headers.clone();
    if !headers.contains_key(ACCEPT) {
        headers.insert(ACCEPT, HeaderValue::from_static("application/octet-stream"));
    }
    headers.extend(held.resume_headers());
    // Errors leave out the URL: a release asset's link can carry a signed
    // query, and these errors reach the log.
    let mut response = match client
        .get(update.download_url.clone())
        .headers(headers)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return Ok(Answer::Retry(error.without_url().to_string())),
    };
    match held.on_answer(response.status(), response.headers()) {
        Answer::Continues => {}
        Answer::Whole => part.restart().map_err(FetchError::unusable)?,
        other => return Ok(other),
    }
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                part.write(&chunk).map_err(FetchError::unusable)?;
                held.bytes = held.bytes.saturating_add(chunk.len() as u64);
                on_progress(held.bytes, held.total);
            }
            Ok(None) => return Ok(held.on_end().err().unwrap_or(Answer::Complete)),
            Err(error) => return Ok(Answer::Retry(error.without_url().to_string())),
        }
    }
}

/// Reads the file at `path` back and checks it against `update`'s signature.
/// Returns the exact bytes that were checked. Synchronous.
fn verify_file(update: &Update, path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    update.verify(&bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// The finished download of `update` an earlier launch left in `dir`, when it
/// is still what was signed. A file that is not (cut short, corrupt) goes.
async fn kept_download(update: &Update, dir: &Path) -> Option<PathBuf> {
    let ready = update_files::ready_path(dir, &update.version);
    let verifier = update.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if !ready.is_file() {
            return None;
        }
        match verify_file(&verifier, &ready) {
            Ok(_) => {
                diagnostics::info("the update an earlier launch downloaded is still good");
                Some(ready)
            }
            Err(error) => {
                diagnostics::warn(&format!(
                    "the update an earlier launch downloaded can't be used ({error})"
                ));
                let _ = std::fs::remove_file(&ready);
                None
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn download_retry_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|directory| directory.join(machine::DOWNLOAD_RETRY_FILE))
}

/// Whether the background may download the offered release now.
fn background_may_download(app: &AppHandle, status: &UpdateStatus) -> bool {
    let Some(version) = status.available_version.as_deref() else {
        return false;
    };
    let failed = download_retry_path(app)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<DownloadRetry>(&bytes).ok());
    machine::may_download_in_background(failed.as_ref(), version, now_ms())
}

/// Notes a bundle that could not be used, or forgets the note once one could.
fn note_download(app: &AppHandle, version: &str, unusable: bool) {
    let Some(path) = download_retry_path(app) else {
        return;
    };
    if !unusable {
        let _ = std::fs::remove_file(path);
        return;
    }
    let written = serde_json::to_vec(&DownloadRetry::after_failure(version, now_ms()))
        .map_err(std::io::Error::other)
        .and_then(|bytes| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, bytes)
        });
    if let Err(error) = written {
        diagnostics::warn(&format!("could not record the failed download: {error}"));
    }
}

/// Downloads and verifies `update` to disk, run by whoever holds the action
/// slot (so one download at a time). Returns the version now ready; a
/// download already here stays ready when this one fails. Once this one is
/// ready, every other finished download goes, also one an earlier launch
/// never installed; only what a check offers now is kept beside it.
///
/// A download that receives nothing for [`stall::DOWNLOAD_STALL`] fails like
/// any other, so a dead connection cannot hold the action slot forever.
async fn download_held(app: &AppHandle, update: Update) -> Result<String, ()> {
    update_status(app, machine::on_download_start);
    diagnostics::info(&format!("downloading rein {}", update.version));

    let mut last_percent = Some(0);
    let progress = stall::Progress::new();
    let dir = update_dir(app);
    let kept = match &dir {
        Some(dir) => kept_download(&update, dir).await,
        None => None,
    };
    let result = match (dir, kept) {
        (_, Some(path)) => Ok(path),
        (None, None) => Err(FetchError::link("the app has no cache folder")),
        (Some(dir), None) => {
            let download = fetch_to_disk(&update, &dir, |received, total| {
                progress.touch();
                let percent = machine::percent(received, total);
                if percent != last_percent {
                    last_percent = percent;
                    update_status(app, |status| machine::on_download_progress(status, percent));
                }
            });
            match stall::until_stalled(download, &progress, stall::DOWNLOAD_STALL).await {
                Ok(downloaded) => downloaded,
                Err(stalled) => Err(FetchError::link(stalled)),
            }
        }
    };
    match &result {
        Ok(_) => note_download(app, &update.version, false),
        Err(error) if error.unusable => note_download(app, &update.version, true),
        // The connection's failure says nothing about the bundle.
        Err(_) => {}
    }

    let (status, ready) = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        let ready = match result {
            Ok(path) => {
                diagnostics::info(&format!("downloaded rein {}", update.version));
                let version = update.version.clone();
                inner.apply(|status| machine::on_download_complete(status, &version));
                if let Some(dir) = path.parent() {
                    let mut keep = vec![path.clone()];
                    if let Some(pending) = &inner.pending {
                        keep.push(update_files::ready_path(dir, &pending.version));
                    }
                    update_files::prune_finished(dir, &keep);
                }
                inner.download = Some(Downloaded {
                    version: version.clone(),
                    update,
                    path,
                });
                Ok(version)
            }
            Err(error) => {
                diagnostics::warn(&format!("update download failed: {}", error.reason));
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

/// Reads the downloaded file of `authorized` back and checks its signature,
/// off the async threads: the exact bytes the installer gets.
async fn read_verified(app: &AppHandle, authorized: &str) -> Result<Vec<u8>, String> {
    let (path, update) = {
        let state = app.state::<UpdateState>();
        let inner = state.lock();
        inner
            .download
            .as_ref()
            .filter(|download| download.version == authorized)
            .map(|download| (download.path.clone(), download.update.clone()))
            .ok_or_else(|| "no download of this version is kept".to_owned())?
    };
    tauri::async_runtime::spawn_blocking(move || verify_file(&update, &path))
        .await
        .map_err(|error| error.to_string())?
}

/// Drops the download of `authorized` whose file is gone (an OS cache
/// clean-up; t3code #42035), cut short or corrupt, and returns its release
/// to download again. Nothing is ready to install meanwhile.
fn drop_bad_download(app: &AppHandle, authorized: &str) -> Option<Update> {
    let (status, update) = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        let dropped = inner
            .download
            .take_if(|download| download.version == authorized)?;
        let _ = std::fs::remove_file(&dropped.path);
        inner.apply(machine::on_download_dropped);
        (inner.status.clone(), dropped.update)
    };
    emit(app, &status);
    Some(update)
}

/// An install that got no verified file: nothing was stopped. Says the
/// download failed (it can be retried) and frees the install action.
fn abandon_install(app: &AppHandle, authorized: &str) -> UpdateStatus {
    let status = {
        let state = app.state::<UpdateState>();
        let mut inner = state.lock();
        if let Some(dropped) = inner
            .download
            .take_if(|download| download.version == authorized)
        {
            let _ = std::fs::remove_file(&dropped.path);
        }
        inner.apply(|status| {
            machine::on_download_failure(
                &machine::on_download_dropped(status),
                DOWNLOAD_FAILED,
                None,
            )
        });
        inner.action = None;
        inner.status.clone()
    };
    emit(app, &status);
    status
}

/// Stops the daemon, installs `bytes` (the verified download of
/// `authorized`) and relaunches. The caller holds the install action; it is
/// released on every way out.
async fn install_held(app: &AppHandle, authorized: &str, bytes: Vec<u8>) -> UpdateStatus {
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

    // The bytes were read back and verified before this: nothing is stopped
    // for a file that is gone or bad.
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
        return recover_failed_install(app, None, downloaded, None);
    }

    // Written as late as possible, right before the installer: an app that
    // exits before this point leaves no record, so the next launch cannot
    // report a false "did not apply".
    let record_path = install_record_path(app);
    if let Some(path) = &record_path {
        let record = InstallRecord {
            from_version: app.package_info().version.to_string(),
            target_version: downloaded.version.clone(),
            started_at_ms: Some(now_ms()),
        };
        if let Err(error) = machine::write_install_record(path, &record) {
            diagnostics::warn(&format!("could not record the update install: {error}"));
        }
    }

    diagnostics::info(&format!("installing rein {}", downloaded.version));
    // Windows: the plugin starts the installer and exits this process inside
    // `install`, skipping `RunEvent::Exit`; that is why the daemon was
    // stopped above, and why the SSH forwards and supervised WSL daemons stop
    // here. Elsewhere the new bundle is in place when this returns.
    let installed = machine::install_with_children_stopped(
        || owned_children::stop(app),
        || downloaded.update.install(&bytes),
    );
    drop(bytes);
    match installed {
        Ok(()) => {
            diagnostics::info("update installed; relaunching");
            // Goes through `RunEvent::Exit`: the handoff is set, the sidecar
            // is already stopped, and the single-instance lock is released
            // before the new process starts. Tauri ignores `prevent_exit` for
            // a restart, and `lib.rs` defers only other exit requests.
            app.restart()
        }
        Err((error, children)) => {
            diagnostics::warn(&format!("update install failed: {error}"));
            recover_failed_install(app, record_path, downloaded, Some(children))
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
    children: Option<owned_children::Stopped>,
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
            // The SSH forwards and WSL daemons the install stopped.
            if let Some(children) = children {
                owned_children::resume(app, children);
            }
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

/// Checks on launch and then whenever [`CheckSchedule`] says one is due
/// (hourly by the wall clock, and once more after a failure) while the
/// toggle is on.
pub fn spawn_background_checks(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            let due = {
                let state = app.state::<UpdateState>();
                let inner = state.lock();
                inner.status.auto_check && inner.schedule.due(now_ms())
            };
            if due && !quitting(&app) {
                let status = run_check(&app, false).await;
                if machine::can_download(&status) && background_may_download(&app, &status) {
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        run_download(&handle).await;
                    });
                }
            }
            tokio::time::sleep(CHECK_TICK).await;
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

/// Turns the background check on or off, unless an administrator decides it.
#[tauri::command]
pub fn app_update_set_auto(app: AppHandle, enabled: bool) -> UpdateStatus {
    let enabled = managed_updates::rules().auto_check.unwrap_or(enabled);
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

    // The exact bytes to install, read back and verified before anything is
    // stopped. A file that is gone, cut short or corrupt is dropped and
    // downloaded once more; if that fails too, nothing is stopped and the
    // download can be retried.
    let version = authorized.as_str();
    Some(
        machine::install_verified(
            || read_verified(app, version),
            |error| async move {
                diagnostics::warn(&format!(
                    "the downloaded update can't be installed ({error}); downloading it again"
                ));
                match drop_bad_download(app, version) {
                    Some(update) => download_held(app, update).await.is_ok(),
                    None => false,
                }
            },
            |bytes| install_held(app, version, bytes),
            || {
                diagnostics::warn("not installing: the update could not be downloaded again");
                abandon_install(app, version)
            },
        )
        .await,
    )
}

async fn install(app: &AppHandle, expected_version: Option<&str>) -> UpdateStatus {
    match install_admitted(app, expected_version, InstallOrigin::Local).await {
        Some(status) => status,
        None => app.state::<UpdateState>().snapshot(),
    }
}
