//! The desktop updater's state, as pure functions.
//!
//! `updates.rs` owns the side effects (checking, downloading, stopping the
//! daemon, installing); every change to what the view sees goes through one of
//! these reducers, so the rules can be tested without a network or an app.
//!
//! The view receives the whole [`UpdateStatus`] in one `rein://update-state`
//! event and renders from it alone.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The install record's file name in the app data directory.
pub const INSTALL_RECORD_FILE: &str = "update-install.json";

/// Where the updater is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// This build cannot update itself (no endpoint or signing key).
    Disabled,
    /// Enabled, not checked yet.
    Idle,
    Checking,
    UpToDate,
    /// A newer release exists and is not downloaded yet.
    Available,
    Downloading,
    /// The newer release is downloaded and verified; restarting installs it.
    Downloaded,
    Error,
}

/// Which action the last error came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorContext {
    Check,
    Download,
    Install,
}

/// Everything the view needs to draw the update pill and Settings → About.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// Whether this build can update itself.
    pub enabled: bool,
    pub status: Status,
    /// Version of the running app.
    pub current_version: String,
    /// The newer version the endpoint offers.
    pub available_version: Option<String>,
    /// The version whose installer is downloaded and ready.
    pub downloaded_version: Option<String>,
    /// Release notes for the offered version, when the manifest has them.
    pub release_notes: Option<String>,
    /// 0–100 while downloading; `None` when the size is unknown.
    pub download_percent: Option<u8>,
    /// Milliseconds since the Unix epoch of the last check.
    pub checked_at: Option<u64>,
    /// A short sentence about the last failure.
    pub message: Option<String>,
    pub error_context: Option<ErrorContext>,
    /// Whether the person can retry the failed or pending action.
    pub can_retry: bool,
    /// Whether the background check runs.
    pub auto_check: bool,
    /// An install of this version was started, but the app relaunched on the
    /// old version.
    pub not_applied_version: Option<String>,
    /// The administrator who decides how this app updates, if one does.
    pub managed_by: Option<String>,
    /// That administrator also decides `auto_check`.
    pub auto_check_locked: bool,
    /// The administrator's policy file could not be read, so updates are off.
    pub policy_unreadable: bool,
    /// Goes up by one with every change. Events and command replies can
    /// reach the view out of order; it keeps the highest revision it saw.
    pub revision: u64,
}

/// Written just before installing, read on the next launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRecord {
    pub from_version: String,
    pub target_version: String,
    /// When the installer was started, in milliseconds since the Unix epoch.
    /// Missing in records older releases wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
}

/// How long an installer may still be running after it was started. The
/// Windows installer can take over a minute (Defender scans the payload), and
/// a launch of the old version in that time is not a failed install (t3code
/// #52091).
pub const INSTALL_APPLY_GRACE_MS: u64 = 5 * 60 * 1000;

/// The version that failed to apply, when the app still runs the version the
/// install started from.
pub fn not_applied_version(record: &InstallRecord, app_version: &str) -> Option<String> {
    (record.from_version == app_version && record.target_version != app_version)
        .then(|| record.target_version.clone())
}

/// What an install record says to a launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallRecordState {
    /// No install is pending: there is no record, or the update applied.
    Clear,
    /// The app still runs the version the install started from.
    NotApplied(String),
    /// The same, but the installer was started (at `started_at_ms`) less
    /// than `grace_ms` ago and may still be running; ask again in
    /// `remaining_ms`.
    MayBeInstalling {
        target: String,
        started_at_ms: u64,
        remaining_ms: u64,
    },
}

/// What a look at the Windows installer's files could tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Only the Windows probe (and the tests) see a running or ended installer.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub enum InstallerProbe {
    /// This install's installer has its file open: it is still running.
    Running,
    /// This install's installer program is there and nothing holds it: it
    /// finished or failed.
    Finished,
    /// Nothing could be told: no file of this install, the folder could not
    /// be read, access was refused, or an MSI (msiexec runs it without
    /// holding the file).
    Unknown,
}

/// What a launch does about an install that may not have applied. Starting
/// the daemon and the "did not apply" notice follow from this one answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchDecision {
    /// No install pending: start as usual.
    Start,
    /// The install did not apply: start, and say so.
    StartNotApplied(String),
    /// The installer is still running: exit before starting anything, and
    /// leave it to open the new version.
    LeaveToInstaller,
    /// It may still be running and nothing could tell: start nothing yet
    /// (an old daemon would hold files the installer replaces), and decide
    /// again until `remaining_ms` has passed.
    Wait { target: String, remaining_ms: u64 },
}

/// The launch decision for `state`. `probe` looks for the installer of a
/// version started at a time, and runs only while the install may still be
/// running, so a locked file can hold a launch back for at most the grace.
pub fn launch_decision(
    state: InstallRecordState,
    probe: impl FnOnce(&str, u64) -> InstallerProbe,
) -> LaunchDecision {
    match state {
        InstallRecordState::Clear => LaunchDecision::Start,
        InstallRecordState::NotApplied(version) => LaunchDecision::StartNotApplied(version),
        InstallRecordState::MayBeInstalling {
            target,
            started_at_ms,
            remaining_ms,
        } => match probe(&target, started_at_ms) {
            InstallerProbe::Running => LaunchDecision::LeaveToInstaller,
            InstallerProbe::Finished => LaunchDecision::StartNotApplied(target),
            InstallerProbe::Unknown => LaunchDecision::Wait {
                target,
                remaining_ms,
            },
        },
    }
}

/// Reads `record` for a launch of `app_version` at `now_ms`. With a zero
/// `grace_ms` (installers that finish before the app relaunches) or a record
/// without a start time, an install that did not apply is reported at once.
pub fn install_record_state(
    record: &InstallRecord,
    app_version: &str,
    now_ms: u64,
    grace_ms: u64,
) -> InstallRecordState {
    let Some(target) = not_applied_version(record, app_version) else {
        return InstallRecordState::Clear;
    };
    // A start time in the future (the clock moved back) counts as now.
    let started_at_ms = record.started_at_ms.map(|started| started.min(now_ms));
    let remaining_ms = started_at_ms.map_or(0, |started| {
        grace_ms.saturating_sub(now_ms.saturating_sub(started))
    });
    match started_at_ms {
        Some(started_at_ms) if remaining_ms > 0 => InstallRecordState::MayBeInstalling {
            target,
            started_at_ms,
            remaining_ms,
        },
        _ => InstallRecordState::NotApplied(target),
    }
}

/// Saves the record before an install starts, creating the directory.
pub fn write_install_record(path: &Path, record: &InstallRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

/// Deletes the record; a missing file is fine.
pub fn remove_install_record(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Reads the record on launch. Keeps the file while an install did not
/// apply or may still be running; otherwise (it applied, or the file is
/// missing or unreadable) removes it.
pub fn read_install_record(
    path: &Path,
    app_version: &str,
    now_ms: u64,
    grace_ms: u64,
) -> InstallRecordState {
    let state = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<InstallRecord>(&bytes).ok())
        .map_or(InstallRecordState::Clear, |record| {
            install_record_state(&record, app_version, now_ms, grace_ms)
        });
    if state == InstallRecordState::Clear {
        remove_install_record(path);
    }
    state
}

pub fn initial(current_version: String, enabled: bool, auto_check: bool) -> UpdateStatus {
    UpdateStatus {
        enabled,
        status: if enabled {
            Status::Idle
        } else {
            Status::Disabled
        },
        current_version,
        available_version: None,
        downloaded_version: None,
        release_notes: None,
        download_percent: None,
        checked_at: None,
        message: None,
        error_context: None,
        can_retry: false,
        auto_check,
        not_applied_version: None,
        managed_by: None,
        auto_check_locked: false,
        policy_unreadable: false,
        revision: 0,
    }
}

/// `next` as the state after `previous`: one revision later. The reducers
/// copy the revision along; only this advances it.
pub fn revised(previous: &UpdateStatus, next: UpdateStatus) -> UpdateStatus {
    UpdateStatus {
        revision: previous.revision + 1,
        ..next
    }
}

pub fn on_check_start(state: &UpdateStatus, checked_at: u64) -> UpdateStatus {
    let downloaded = state.downloaded_version.is_some();
    // The notes of an offer stay with it: a check that fails keeps the offer.
    let offered = downloaded || state.available_version.is_some();
    UpdateStatus {
        status: Status::Checking,
        checked_at: Some(checked_at),
        release_notes: if offered {
            state.release_notes.clone()
        } else {
            None
        },
        download_percent: downloaded.then_some(100),
        message: None,
        error_context: None,
        can_retry: false,
        ..state.clone()
    }
}

/// A failed check keeps an already-downloaded update ready to install, and
/// an offered one on screen, ready to download (t3code #47132): a check that
/// fails on a laptop that just woke takes nothing away.
pub fn on_check_failure(state: &UpdateStatus, message: &str, checked_at: u64) -> UpdateStatus {
    if state.available_version.is_some() && state.downloaded_version.is_none() {
        return UpdateStatus {
            status: Status::Available,
            message: None,
            checked_at: Some(checked_at),
            download_percent: None,
            error_context: None,
            can_retry: false,
            ..state.clone()
        };
    }
    if state.downloaded_version.is_some() {
        return UpdateStatus {
            status: Status::Downloaded,
            message: None,
            checked_at: Some(checked_at),
            download_percent: Some(100),
            error_context: None,
            can_retry: true,
            ..state.clone()
        };
    }
    UpdateStatus {
        status: Status::Error,
        message: Some(message.to_owned()),
        checked_at: Some(checked_at),
        download_percent: None,
        error_context: Some(ErrorContext::Check),
        can_retry: true,
        ..state.clone()
    }
}

/// A release is offered. When it is not the downloaded one, a download that
/// is already here stays (`downloaded_version`) until the newer one has
/// downloaded, so a failed newer download never takes "Restart to update"
/// away. The shell routes an offer that is not newer than the download to
/// [`on_no_update`].
pub fn on_update_available(
    state: &UpdateStatus,
    version: &str,
    release_notes: Option<String>,
    checked_at: u64,
) -> UpdateStatus {
    let is_downloaded = state.downloaded_version.as_deref() == Some(version);
    let keep_notes = is_downloaded && release_notes.is_none();
    UpdateStatus {
        status: if is_downloaded {
            Status::Downloaded
        } else {
            Status::Available
        },
        available_version: Some(version.to_owned()),
        downloaded_version: state.downloaded_version.clone(),
        release_notes: if keep_notes {
            state.release_notes.clone()
        } else {
            release_notes
        },
        download_percent: is_downloaded.then_some(100),
        checked_at: Some(checked_at),
        message: None,
        error_context: None,
        can_retry: is_downloaded,
        ..state.clone()
    }
}

pub fn on_no_update(state: &UpdateStatus, checked_at: u64) -> UpdateStatus {
    if state.downloaded_version.is_some() {
        return UpdateStatus {
            status: Status::Downloaded,
            available_version: state.downloaded_version.clone(),
            download_percent: Some(100),
            checked_at: Some(checked_at),
            message: None,
            error_context: None,
            can_retry: true,
            ..state.clone()
        };
    }
    UpdateStatus {
        status: Status::UpToDate,
        available_version: None,
        downloaded_version: None,
        release_notes: None,
        download_percent: None,
        checked_at: Some(checked_at),
        message: None,
        error_context: None,
        can_retry: false,
        ..state.clone()
    }
}

pub fn on_download_start(state: &UpdateStatus) -> UpdateStatus {
    UpdateStatus {
        status: Status::Downloading,
        download_percent: Some(0),
        message: None,
        error_context: None,
        can_retry: false,
        ..state.clone()
    }
}

pub fn on_download_progress(state: &UpdateStatus, percent: Option<u8>) -> UpdateStatus {
    UpdateStatus {
        status: Status::Downloading,
        download_percent: percent.map(|value| value.min(100)),
        message: None,
        error_context: None,
        can_retry: false,
        ..state.clone()
    }
}

/// The downloaded file could not be read back or failed its signature check
/// and was dropped: nothing is ready to install, so a failure after this
/// offers the download again rather than "Restart to update".
pub fn on_download_dropped(state: &UpdateStatus) -> UpdateStatus {
    UpdateStatus {
        downloaded_version: None,
        ..state.clone()
    }
}

/// Installs the downloaded update only once its exact bytes are read back
/// and verified, before anything is stopped.
///
/// `read_verified` reads the downloaded file and checks its signature. When
/// that fails (the file is gone, cut short or corrupt), `download_again`
/// drops it and downloads it once more, saying whether a fresh verified file
/// is in place; one more read of it must pass too. Only then does
/// `stop_and_install` run (it stops the daemon and the children and hands the
/// bytes to the installer). Without verified bytes `abandon` runs instead:
/// nothing was stopped, and the download can be retried.
pub async fn install_verified<B, T, RF, DF, IF>(
    mut read_verified: impl FnMut() -> RF,
    download_again: impl FnOnce(String) -> DF,
    stop_and_install: impl FnOnce(B) -> IF,
    abandon: impl FnOnce() -> T,
) -> T
where
    RF: std::future::Future<Output = Result<B, String>>,
    DF: std::future::Future<Output = bool>,
    IF: std::future::Future<Output = T>,
{
    let bytes = match read_verified().await {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            if download_again(error).await {
                read_verified().await.ok()
            } else {
                None
            }
        }
    };
    match bytes {
        Some(bytes) => stop_and_install(bytes).await,
        None => abandon(),
    }
}

/// A failed download goes back to `available` (with the error) so the
/// download can be retried; with nothing to retry it is a plain error. When
/// an older download is still here, it stays ready to install, with its own
/// release notes (`retained_notes`), and the error is about the newer one.
pub fn on_download_failure(
    state: &UpdateStatus,
    message: &str,
    retained_notes: Option<String>,
) -> UpdateStatus {
    if state.downloaded_version.is_some() {
        return UpdateStatus {
            status: Status::Downloaded,
            release_notes: retained_notes,
            message: Some(message.to_owned()),
            download_percent: Some(100),
            error_context: Some(ErrorContext::Download),
            can_retry: true,
            ..state.clone()
        };
    }
    let retryable = state.available_version.is_some();
    UpdateStatus {
        status: if retryable {
            Status::Available
        } else {
            Status::Error
        },
        message: Some(message.to_owned()),
        download_percent: None,
        error_context: Some(ErrorContext::Download),
        can_retry: retryable,
        ..state.clone()
    }
}

pub fn on_download_complete(state: &UpdateStatus, version: &str) -> UpdateStatus {
    UpdateStatus {
        status: Status::Downloaded,
        available_version: Some(version.to_owned()),
        downloaded_version: Some(version.to_owned()),
        download_percent: Some(100),
        message: None,
        error_context: None,
        can_retry: true,
        ..state.clone()
    }
}

/// The download stays; the person can try the restart again.
pub fn on_install_failure(state: &UpdateStatus, message: &str) -> UpdateStatus {
    UpdateStatus {
        status: Status::Downloaded,
        message: Some(message.to_owned()),
        error_context: Some(ErrorContext::Install),
        can_retry: true,
        ..state.clone()
    }
}

pub fn with_auto_check(state: &UpdateStatus, auto_check: bool) -> UpdateStatus {
    UpdateStatus {
        auto_check,
        ..state.clone()
    }
}

/// Whether a downloaded update can be installed from this state.
pub fn can_install(state: &UpdateStatus) -> bool {
    state.downloaded_version.is_some()
        && (state.status == Status::Downloaded
            || (state.status == Status::Error
                && matches!(state.error_context, None | Some(ErrorContext::Install))))
}

/// Whether a download can start from this state: a release is offered that
/// is not the one already downloaded, and nothing else runs.
pub fn can_download(state: &UpdateStatus) -> bool {
    state.available_version.is_some()
        && state.available_version != state.downloaded_version
        && (state.status == Status::Available
            || (matches!(state.status, Status::Error | Status::Downloaded)
                && state.error_context == Some(ErrorContext::Download)))
}

/// How often the background check runs, by the wall clock.
pub const CHECK_INTERVAL_MS: u64 = 60 * 60 * 1000;

/// A background check that failed is tried once more after this long.
pub const CHECK_RETRY_MS: u64 = 2 * 60 * 1000;

/// When the next background check is due (t3code #47132).
///
/// Measured on the wall clock, not a sleep: on macOS and Linux a sleeping
/// laptop does not advance a monotonic timer, so "every hour" by `sleep`
/// meant every awake hour. The shell asks [`CheckSchedule::due`] on a short
/// tick, so a check runs soon after wake when an hour has passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckSchedule {
    /// When the last check ran (any check: background, by hand, before an
    /// install).
    last_ms: Option<u64>,
    /// When the one retry after a failed check is due.
    retry_at_ms: Option<u64>,
}

impl CheckSchedule {
    /// Whether a background check should run at `now_ms`.
    pub fn due(&self, now_ms: u64) -> bool {
        let Some(last) = self.last_ms else {
            return true;
        };
        // The clock moved back: the elapsed time means nothing.
        if now_ms < last {
            return true;
        }
        self.retry_at_ms.is_some_and(|at| now_ms >= at) || now_ms - last >= CHECK_INTERVAL_MS
    }

    /// Notes a check that ran at `now_ms`. A failed one is retried once,
    /// [`CHECK_RETRY_MS`] later; a failed retry waits for the next hour.
    pub fn record(&mut self, now_ms: u64, failed: bool) {
        let was_retry = self.retry_at_ms.is_some_and(|at| now_ms >= at);
        self.last_ms = Some(now_ms);
        self.retry_at_ms = (failed && !was_retry).then(|| now_ms.saturating_add(CHECK_RETRY_MS));
    }
}

/// The file in the app's data folder that holds a [`DownloadRetry`].
pub const DOWNLOAD_RETRY_FILE: &str = "update-retry.json";

/// How long the background leaves alone a version whose download arrived but
/// could not be used.
pub const DOWNLOAD_RETRY_MS: u64 = 24 * 60 * 60 * 1000;

/// A version whose bundle arrived whole and could not be used (a proxy that
/// changed it, a full disk). Every hourly check would fetch all of it again,
/// for nothing (ADR-261). A download the connection broke is not recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRetry {
    pub version: String,
    /// When the background may try once more, in milliseconds since the Unix
    /// epoch.
    pub retry_at_ms: u64,
}

impl DownloadRetry {
    /// `version` failed at `now_ms`.
    pub fn after_failure(version: &str, now_ms: u64) -> Self {
        Self {
            version: version.to_owned(),
            retry_at_ms: now_ms.saturating_add(DOWNLOAD_RETRY_MS),
        }
    }
}

/// Whether the background may download `version` at `now_ms`. A person's own
/// Retry never asks this.
pub fn may_download_in_background(
    failed: Option<&DownloadRetry>,
    version: &str,
    now_ms: u64,
) -> bool {
    failed.is_none_or(|failed| {
        failed.version != version
            || now_ms >= failed.retry_at_ms
            // The clock moved back: the wait means nothing.
            || failed.retry_at_ms - now_ms > DOWNLOAD_RETRY_MS
    })
}

/// Runs an installer with the shell's other children stopped first: on
/// Windows the installer ends this process without `RunEvent::Exit`, so SSH
/// forwards and supervised WSL daemons would otherwise outlive it and hold
/// their ports (t3code #35018). When the installer did not start, what was
/// stopped comes back with the error, for the caller to start again once it
/// brings the app back (not when a quit asked for meanwhile ends it).
pub fn install_with_children_stopped<T, E>(
    stop_children: impl FnOnce() -> T,
    install: impl FnOnce() -> Result<(), E>,
) -> Result<(), (E, T)> {
    let stopped = stop_children();
    install().map_err(|error| (error, stopped))
}

/// The updater action in flight. Check, download and install are
/// single-flight: one at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Check,
    Download,
    Install,
}

/// The answer to "Restart to update".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallAdmission {
    /// The install action is reserved for this version: the one whose bytes
    /// are downloaded, which the person was shown.
    Admitted(String),
    /// A check is landing; ask again once it has.
    Wait,
    /// Not now: something else runs, nothing is ready, or the download is not
    /// the version the person confirmed.
    Refused,
}

/// Decides whether an install may reserve the single action slot.
///
/// Reserving comes first and the version is read under the same lock, so a
/// background check cannot replace the download between the person's
/// confirmation and the install. `ready` is the version of the verified
/// download on disk; `expected` the version the view showed, when it sent one.
pub fn admit_install(
    state: &UpdateStatus,
    in_flight: Option<Action>,
    quitting: bool,
    ready: Option<&str>,
    expected: Option<&str>,
) -> InstallAdmission {
    if quitting {
        return InstallAdmission::Refused;
    }
    match in_flight {
        Some(Action::Check) => return InstallAdmission::Wait,
        Some(_) => return InstallAdmission::Refused,
        None => {}
    }
    let Some(ready) = ready else {
        return InstallAdmission::Refused;
    };
    let shown = state.downloaded_version.as_deref() == Some(ready);
    let confirmed = expected.is_none_or(|expected| expected == ready);
    if can_install(state) && shown && confirmed {
        InstallAdmission::Admitted(ready.to_owned())
    } else {
        InstallAdmission::Refused
    }
}

/// Who asked for an install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOrigin {
    /// The person's "Restart to update" in this app.
    Local,
    /// Another rein committed a preparation of this app's update (ADR-095).
    Remote,
}

/// Whether an install re-checks the feed under its reservation and installs a
/// release newer than the admitted one. Only a local one does: a remote
/// commit's consent covers exactly the version it prepared.
pub fn rechecks_before_install(origin: InstallOrigin) -> bool {
    origin == InstallOrigin::Local
}

/// Whether `candidate` is a newer version than `current`, by semver; two
/// versions that do not parse are newer when they differ.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(current),
    ) {
        (Ok(candidate), Ok(current)) => candidate > current,
        _ => candidate != current,
    }
}

/// Whether an offered version should leave the download alone: it is older
/// than what is already downloaded (a stale or rolled-back feed).
pub fn is_stale_offer(downloaded: Option<&str>, offered: &str) -> bool {
    downloaded.is_some_and(|downloaded| downloaded != offered && !is_newer(offered, downloaded))
}

/// Whole-number percent of `downloaded` out of `total`, when the total is known.
pub fn percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    let percent = downloaded.saturating_mul(100) / total;
    Some(percent.min(100) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> UpdateStatus {
        initial("1.2.1".to_owned(), true, true)
    }

    fn downloaded(version: &str) -> UpdateStatus {
        let available = on_update_available(&base(), version, Some("notes".to_owned()), 1);
        on_download_complete(&on_download_start(&available), version)
    }

    #[test]
    fn a_bundle_that_could_not_be_used_is_fetched_once_a_day() {
        let failed = DownloadRetry::after_failure("1.3.0", 1_000);
        let may = |version, now_ms| may_download_in_background(Some(&failed), version, now_ms);
        assert!(may_download_in_background(None, "1.3.0", 1_000));
        assert!(!may("1.3.0", 1_000));
        assert!(!may("1.3.0", 1_000 + CHECK_INTERVAL_MS));
        assert!(may("1.3.0", 1_000 + DOWNLOAD_RETRY_MS));
        assert!(may("1.4.0", 1_000), "another release is another bundle");
        assert!(may("1.3.0", 0), "a clock set back never stretches the wait");
        let json = serde_json::to_string(&failed).unwrap();
        assert_eq!(json, r#"{"version":"1.3.0","retryAtMs":86401000}"#);
        assert_eq!(
            serde_json::from_str::<DownloadRetry>(&json).unwrap(),
            failed
        );
    }

    #[test]
    fn only_a_local_install_swaps_in_a_newer_release() {
        assert!(rechecks_before_install(InstallOrigin::Local));
        assert!(!rechecks_before_install(InstallOrigin::Remote));
    }

    #[test]
    fn starts_idle_or_disabled() {
        assert_eq!(base().status, Status::Idle);
        let disabled = initial("1.2.1".to_owned(), false, true);
        assert_eq!(disabled.status, Status::Disabled);
        assert!(!disabled.enabled);
    }

    #[test]
    fn a_check_moves_to_checking_and_records_the_time() {
        let next = on_check_start(&base(), 42);
        assert_eq!(next.status, Status::Checking);
        assert_eq!(next.checked_at, Some(42));
        assert_eq!(next.download_percent, None);
    }

    #[test]
    fn a_check_with_a_download_keeps_its_notes_and_percent() {
        let next = on_check_start(&downloaded("1.3.0"), 5);
        assert_eq!(next.release_notes.as_deref(), Some("notes"));
        assert_eq!(next.download_percent, Some(100));
    }

    #[test]
    fn a_failed_check_without_a_download_is_a_retryable_error() {
        let next = on_check_failure(&on_check_start(&base(), 1), "offline", 2);
        assert_eq!(next.status, Status::Error);
        assert_eq!(next.error_context, Some(ErrorContext::Check));
        assert_eq!(next.message.as_deref(), Some("offline"));
        assert!(next.can_retry);
    }

    #[test]
    fn a_failed_background_check_keeps_the_downloaded_update() {
        let ready = downloaded("1.3.0");
        let next = on_check_failure(&on_check_start(&ready, 1), "offline", 2);
        assert_eq!(next.status, Status::Downloaded);
        assert_eq!(next.downloaded_version.as_deref(), Some("1.3.0"));
        assert_eq!(next.message, None);
        assert_eq!(next.error_context, None);
        assert!(can_install(&next));
    }

    #[test]
    fn a_failed_check_keeps_an_offer_that_is_not_downloaded_yet() {
        let offered = on_update_available(&base(), "1.3.0", Some("Fixes".to_owned()), 1);
        let next = on_check_failure(&on_check_start(&offered, 2), "offline", 3);
        assert_eq!(next.status, Status::Available);
        assert_eq!(next.available_version.as_deref(), Some("1.3.0"));
        assert_eq!(next.release_notes.as_deref(), Some("Fixes"));
        assert_eq!(next.checked_at, Some(3));
        assert_eq!(next.message, None);
        assert_eq!(next.error_context, None);
        assert!(can_download(&next), "the download can still start");

        // An offer whose download failed stays retryable too.
        let failed = on_download_failure(&on_download_start(&offered), "network", None);
        let next = on_check_failure(&on_check_start(&failed, 4), "offline", 5);
        assert_eq!(next.status, Status::Available);
        assert!(can_download(&next));
    }

    #[test]
    fn the_background_check_is_due_hourly_by_the_wall_clock() {
        let mut schedule = CheckSchedule::default();
        assert!(schedule.due(0), "the first check runs at once");
        schedule.record(1_000, false);
        assert!(!schedule.due(1_000 + CHECK_INTERVAL_MS - 1));
        assert!(schedule.due(1_000 + CHECK_INTERVAL_MS));
        // A laptop that slept through the hour checks on the next tick.
        assert!(schedule.due(1_000 + 9 * CHECK_INTERVAL_MS));
        assert!(schedule.due(500), "the clock moved back");
    }

    #[test]
    fn a_failed_check_is_retried_once_two_minutes_later() {
        let mut schedule = CheckSchedule::default();
        schedule.record(0, true);
        assert!(!schedule.due(CHECK_RETRY_MS - 1));
        assert!(schedule.due(CHECK_RETRY_MS));
        // The retry fails too: the next try is an hour after it.
        schedule.record(CHECK_RETRY_MS, true);
        assert!(!schedule.due(CHECK_RETRY_MS * 2));
        assert!(!schedule.due(CHECK_RETRY_MS + CHECK_INTERVAL_MS - 1));
        assert!(schedule.due(CHECK_RETRY_MS + CHECK_INTERVAL_MS));
        // A later failed check gets its own retry.
        let later = CHECK_RETRY_MS + CHECK_INTERVAL_MS;
        schedule.record(later, true);
        assert!(schedule.due(later + CHECK_RETRY_MS));
        // A check that worked clears the retry.
        schedule.record(later + 10, false);
        assert!(!schedule.due(later + CHECK_RETRY_MS));
    }

    #[test]
    fn children_stop_before_the_installer_and_come_back_only_when_it_fails() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let result: Result<(), (&str, ())> = install_with_children_stopped(
            || calls.borrow_mut().push("stop"),
            || {
                calls.borrow_mut().push("install");
                Ok(())
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(*calls.borrow(), ["stop", "install"]);

        calls.borrow_mut().clear();
        let result = install_with_children_stopped(
            || {
                calls.borrow_mut().push("stop");
                3
            },
            || {
                calls.borrow_mut().push("install");
                Err("did not start")
            },
        );
        assert_eq!(
            result,
            Err(("did not start", 3)),
            "what was stopped comes back to be started again"
        );
        assert_eq!(*calls.borrow(), ["stop", "install"]);
    }

    #[test]
    fn an_offered_release_is_available_with_its_notes() {
        let next = on_update_available(&base(), "1.3.0", Some("Fixes".to_owned()), 9);
        assert_eq!(next.status, Status::Available);
        assert_eq!(next.available_version.as_deref(), Some("1.3.0"));
        assert_eq!(next.release_notes.as_deref(), Some("Fixes"));
        assert!(!next.can_retry);
        assert!(can_download(&next));
    }

    #[test]
    fn the_already_downloaded_release_stays_downloaded() {
        let next = on_update_available(&downloaded("1.3.0"), "1.3.0", None, 9);
        assert_eq!(next.status, Status::Downloaded);
        assert_eq!(next.release_notes.as_deref(), Some("notes"));
        assert_eq!(next.download_percent, Some(100));
    }

    #[test]
    fn a_newer_release_downloads_while_the_older_download_is_kept() {
        let next = on_update_available(&downloaded("1.3.0"), "1.4.0", None, 9);
        assert_eq!(next.status, Status::Available);
        assert_eq!(next.available_version.as_deref(), Some("1.4.0"));
        assert_eq!(next.downloaded_version.as_deref(), Some("1.3.0"));
        assert!(can_download(&next));
        assert!(!can_install(&next), "the newer one is about to download");

        let done = on_download_complete(&on_download_start(&next), "1.4.0");
        assert_eq!(done.downloaded_version.as_deref(), Some("1.4.0"));
        assert!(can_install(&done));
        assert!(!can_download(&done));
    }

    #[test]
    fn a_failed_newer_download_keeps_the_older_one_installable() {
        let offered = on_update_available(&downloaded("1.3.0"), "1.4.0", Some("new".to_owned()), 9);
        let failed = on_download_failure(
            &on_download_start(&offered),
            "network",
            Some("notes".to_owned()),
        );
        assert_eq!(failed.status, Status::Downloaded);
        assert_eq!(failed.downloaded_version.as_deref(), Some("1.3.0"));
        assert_eq!(failed.available_version.as_deref(), Some("1.4.0"));
        assert_eq!(failed.release_notes.as_deref(), Some("notes"));
        assert_eq!(failed.error_context, Some(ErrorContext::Download));
        assert_eq!(failed.download_percent, Some(100));
        assert!(can_install(&failed), "Restart to update stays");
        assert!(can_download(&failed), "the newer one can be retried");

        let retried = on_download_complete(&on_download_start(&failed), "1.4.0");
        assert_eq!(retried.downloaded_version.as_deref(), Some("1.4.0"));
        assert_eq!(retried.error_context, None);
    }

    #[test]
    fn no_update_is_up_to_date_unless_something_is_downloaded() {
        let next = on_no_update(&on_check_start(&base(), 1), 2);
        assert_eq!(next.status, Status::UpToDate);
        assert_eq!(next.available_version, None);

        let kept = on_no_update(&downloaded("1.3.0"), 3);
        assert_eq!(kept.status, Status::Downloaded);
        assert_eq!(kept.available_version.as_deref(), Some("1.3.0"));
    }

    #[test]
    fn download_progress_and_completion() {
        let available = on_update_available(&base(), "1.3.0", None, 1);
        let started = on_download_start(&available);
        assert_eq!(started.status, Status::Downloading);
        assert_eq!(started.download_percent, Some(0));
        assert!(!can_download(&started), "a second download cannot start");
        let halfway = on_download_progress(&started, Some(42));
        assert_eq!(halfway.download_percent, Some(42));
        let unknown = on_download_progress(&started, None);
        assert_eq!(unknown.download_percent, None);
        let done = on_download_complete(&halfway, "1.3.0");
        assert_eq!(done.status, Status::Downloaded);
        assert_eq!(done.downloaded_version.as_deref(), Some("1.3.0"));
        assert!(done.can_retry);
        assert!(can_install(&done));
    }

    #[test]
    fn a_failed_download_can_be_retried() {
        let available = on_update_available(&base(), "1.3.0", None, 1);
        let failed = on_download_failure(&on_download_start(&available), "network", None);
        assert_eq!(failed.status, Status::Available);
        assert_eq!(failed.error_context, Some(ErrorContext::Download));
        assert!(failed.can_retry);
        assert!(can_download(&failed));
        assert!(!can_install(&failed));

        let nothing = on_download_failure(&base(), "network", None);
        assert_eq!(nothing.status, Status::Error);
        assert!(!nothing.can_retry);
    }

    #[test]
    fn a_failed_install_keeps_the_download_for_another_try() {
        let failed = on_install_failure(&downloaded("1.3.0"), "installer did not start");
        assert_eq!(failed.status, Status::Downloaded);
        assert_eq!(failed.error_context, Some(ErrorContext::Install));
        assert!(failed.can_retry);
        assert!(can_install(&failed));
    }

    #[test]
    fn nothing_installs_without_a_download() {
        assert!(!can_install(&base()));
        assert!(!can_install(&on_update_available(
            &base(),
            "1.3.0",
            None,
            1
        )));
    }

    #[test]
    fn an_install_waits_for_a_check_and_refuses_anything_else_in_flight() {
        let ready = downloaded("1.3.0");
        assert_eq!(
            admit_install(&ready, Some(Action::Check), false, Some("1.3.0"), None),
            InstallAdmission::Wait
        );
        for action in [Action::Download, Action::Install] {
            assert_eq!(
                admit_install(&ready, Some(action), false, Some("1.3.0"), None),
                InstallAdmission::Refused
            );
        }
        assert_eq!(
            admit_install(&ready, None, true, Some("1.3.0"), None),
            InstallAdmission::Refused,
            "not while quitting"
        );
        assert_eq!(
            admit_install(&ready, None, false, Some("1.3.0"), Some("1.3.0")),
            InstallAdmission::Admitted("1.3.0".to_owned())
        );
    }

    #[test]
    fn an_install_admits_only_the_version_the_person_confirmed() {
        // A background check replaced the download after the person saw it.
        let replaced = downloaded("1.4.0");
        assert_eq!(
            admit_install(&replaced, None, false, Some("1.4.0"), Some("1.3.0")),
            InstallAdmission::Refused
        );
        // The state and the download on disk disagree.
        assert_eq!(
            admit_install(&downloaded("1.3.0"), None, false, Some("1.2.9"), None),
            InstallAdmission::Refused
        );
        assert_eq!(
            admit_install(&downloaded("1.3.0"), None, false, None, None),
            InstallAdmission::Refused,
            "no bytes"
        );
        let downloading =
            on_download_start(&on_update_available(&downloaded("1.3.0"), "1.4.0", None, 1));
        assert_eq!(
            admit_install(&downloading, None, false, Some("1.3.0"), None),
            InstallAdmission::Refused,
            "not while a newer one downloads"
        );
    }

    #[test]
    fn every_change_gets_the_next_revision() {
        let start = base();
        assert_eq!(start.revision, 0);
        let checking = revised(&start, on_check_start(&start, 1));
        assert_eq!(checking.revision, 1);
        let available = revised(&checking, on_update_available(&checking, "1.3.0", None, 2));
        assert_eq!(available.revision, 2);
        assert_eq!(
            on_download_start(&available).revision,
            2,
            "a reducer alone does not advance it"
        );
        assert_eq!(serde_json::to_value(&available).unwrap()["revision"], 2);
    }

    #[test]
    fn newer_compares_semantic_versions() {
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(!is_newer("1.9.0", "1.10.0"));
        assert!(!is_newer("1.3.0", "1.3.0"));
        assert!(is_newer("1.3.0", "1.3.0-beta.1"));
    }

    #[test]
    fn an_older_offer_leaves_the_download_alone() {
        assert!(is_stale_offer(Some("1.4.0"), "1.3.0"));
        assert!(!is_stale_offer(Some("1.3.0"), "1.4.0"));
        assert!(!is_stale_offer(Some("1.3.0"), "1.3.0"), "the same one");
        assert!(!is_stale_offer(None, "1.3.0"), "nothing downloaded");
    }

    #[test]
    fn percent_rounds_down_and_needs_a_total() {
        assert_eq!(percent(0, Some(200)), Some(0));
        assert_eq!(percent(99, Some(200)), Some(49));
        assert_eq!(percent(500, Some(200)), Some(100));
        assert_eq!(percent(10, None), None);
        assert_eq!(percent(10, Some(0)), None);
    }

    fn record_started_at(started_at_ms: Option<u64>) -> InstallRecord {
        InstallRecord {
            from_version: "1.2.1".to_owned(),
            target_version: "1.3.0".to_owned(),
            started_at_ms,
        }
    }

    #[test]
    fn an_old_launch_while_the_installer_may_still_run_is_not_a_failed_install() {
        let grace = INSTALL_APPLY_GRACE_MS;
        let record = record_started_at(Some(10_000));
        assert_eq!(
            install_record_state(&record, "1.2.1", 10_000 + 60_000, grace),
            InstallRecordState::MayBeInstalling {
                target: "1.3.0".to_owned(),
                started_at_ms: 10_000,
                remaining_ms: grace - 60_000,
            }
        );
        assert_eq!(
            install_record_state(&record, "1.2.1", 10_000 + grace, grace),
            InstallRecordState::NotApplied("1.3.0".to_owned()),
            "past the grace it did not apply"
        );
        assert_eq!(
            install_record_state(&record, "1.2.1", 10_000, 0),
            InstallRecordState::NotApplied("1.3.0".to_owned()),
            "no grace where the install ends before the relaunch"
        );
        assert_eq!(
            install_record_state(&record_started_at(None), "1.2.1", 10_000, grace),
            InstallRecordState::NotApplied("1.3.0".to_owned()),
            "a record from an older release"
        );
        assert_eq!(
            install_record_state(&record, "1.3.0", 10_000, grace),
            InstallRecordState::Clear,
            "it applied"
        );
        assert_eq!(
            install_record_state(&record, "1.2.1", 5_000, grace),
            InstallRecordState::MayBeInstalling {
                target: "1.3.0".to_owned(),
                started_at_ms: 5_000,
                remaining_ms: grace,
            },
            "a start time ahead of the clock counts as now"
        );
    }

    #[test]
    fn one_launch_decision_gates_the_daemon_and_the_notice() {
        let may = || InstallRecordState::MayBeInstalling {
            target: "1.3.0".to_owned(),
            started_at_ms: 10_000,
            remaining_ms: 4_000,
        };
        let wait = LaunchDecision::Wait {
            target: "1.3.0".to_owned(),
            remaining_ms: 4_000,
        };
        let never = |_: &str, _: u64| -> InstallerProbe { panic!("no probe needed") };
        assert_eq!(
            launch_decision(InstallRecordState::Clear, never),
            LaunchDecision::Start
        );
        assert_eq!(
            launch_decision(InstallRecordState::NotApplied("1.3.0".into()), never),
            LaunchDecision::StartNotApplied("1.3.0".into())
        );
        let probe = |result| {
            move |version: &str, started: u64| {
                assert_eq!((version, started), ("1.3.0", 10_000));
                result
            }
        };
        assert_eq!(
            launch_decision(may(), probe(InstallerProbe::Running)),
            LaunchDecision::LeaveToInstaller
        );
        assert_eq!(
            launch_decision(may(), probe(InstallerProbe::Finished)),
            LaunchDecision::StartNotApplied("1.3.0".into())
        );
        assert_eq!(
            launch_decision(may(), probe(InstallerProbe::Unknown)),
            wait,
            "nothing told: no daemon and no notice yet"
        );
    }

    #[test]
    fn the_install_record_reports_an_update_that_did_not_apply() {
        let record = record_started_at(None);
        assert_eq!(
            not_applied_version(&record, "1.2.1").as_deref(),
            Some("1.3.0")
        );
        assert_eq!(not_applied_version(&record, "1.3.0"), None, "it applied");
        assert_eq!(not_applied_version(&record, "1.4.0"), None, "moved on");
    }

    #[test]
    fn the_install_record_round_trips_as_camel_case_json() {
        let record = record_started_at(Some(42));
        let json = serde_json::to_string(&record).unwrap();
        assert_eq!(
            json,
            r#"{"fromVersion":"1.2.1","targetVersion":"1.3.0","startedAtMs":42}"#
        );
        assert_eq!(
            serde_json::from_str::<InstallRecord>(&json).unwrap(),
            record
        );
        // A record an older release wrote still reads.
        let old: InstallRecord =
            serde_json::from_str(r#"{"fromVersion":"1.2.1","targetVersion":"1.3.0"}"#).unwrap();
        assert_eq!(old, record_started_at(None));
    }

    #[test]
    fn the_install_record_file_is_kept_only_while_the_update_did_not_apply() {
        let directory = std::env::temp_dir().join(format!(
            "rein-install-record-{}-{}",
            std::process::id(),
            line!()
        ));
        let path = directory.join(INSTALL_RECORD_FILE);
        let record = record_started_at(Some(1_000));
        write_install_record(&path, &record).unwrap();
        let read = |version: &str, now_ms: u64| {
            read_install_record(&path, version, now_ms, INSTALL_APPLY_GRACE_MS)
        };
        let not_applied = InstallRecordState::NotApplied("1.3.0".to_owned());

        assert!(matches!(
            read("1.2.1", 2_000),
            InstallRecordState::MayBeInstalling { .. }
        ));
        assert!(path.exists(), "kept while the installer may run");

        assert_eq!(read("1.2.1", 1_000 + INSTALL_APPLY_GRACE_MS), not_applied);
        assert!(path.exists(), "kept so the next launch still knows");

        assert_eq!(read("1.3.0", 2_000), InstallRecordState::Clear);
        assert!(!path.exists(), "removed once the update applied");

        assert_eq!(
            read("1.3.0", 2_000),
            InstallRecordState::Clear,
            "missing is fine"
        );

        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read("1.2.1", 2_000), InstallRecordState::Clear);
        assert!(!path.exists(), "an unreadable record is dropped");

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_status_serializes_the_way_the_view_reads_it() {
        let value = serde_json::to_value(on_install_failure(&downloaded("1.3.0"), "x")).unwrap();
        assert_eq!(value["status"], "downloaded");
        assert_eq!(value["errorContext"], "install");
        assert_eq!(value["downloadedVersion"], "1.3.0");
        assert_eq!(value["currentVersion"], "1.2.1");
        assert_eq!(
            serde_json::to_value(Status::UpToDate).unwrap(),
            "up-to-date"
        );
    }

    /// Runs a future whose steps are all ready at once.
    fn ready_now<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("the test future waited"),
        }
    }

    /// Runs [`install_verified`] with `reads` as the successive read-backs,
    /// counting reads, downloads and stops (the daemon and the children are
    /// stopped only inside `stop_and_install`). Returns what was installed
    /// (`None`: abandoned) and the three counts.
    fn install_with(
        reads: Vec<Result<&'static str, String>>,
        download_again: bool,
    ) -> (Option<&'static str>, usize, usize, usize) {
        let reads = std::cell::RefCell::new(reads.into_iter());
        let read_count = std::cell::Cell::new(0);
        let downloads = std::cell::Cell::new(0);
        let stops = std::cell::Cell::new(0);
        let installed = ready_now(install_verified(
            || {
                read_count.set(read_count.get() + 1);
                let next = reads.borrow_mut().next().expect("an unexpected read");
                std::future::ready(next)
            },
            |_| {
                downloads.set(downloads.get() + 1);
                std::future::ready(download_again)
            },
            |bytes| {
                stops.set(stops.get() + 1);
                std::future::ready(Some(bytes))
            },
            || None,
        ));
        (installed, stops.get(), read_count.get(), downloads.get())
    }

    #[test]
    fn a_verified_download_installs_without_downloading_again() {
        assert_eq!(
            install_with(vec![Ok("bytes")], true),
            (Some("bytes"), 1, 1, 0)
        );
    }

    #[test]
    fn a_bad_cached_download_is_fetched_again_before_anything_stops() {
        assert_eq!(
            install_with(vec![Err("bad signature".into()), Ok("fresh")], true),
            (Some("fresh"), 1, 2, 1)
        );
    }

    #[test]
    fn a_failed_download_again_stops_nothing_and_installs_nothing() {
        assert_eq!(
            install_with(vec![Err("truncated".into())], false),
            (None, 0, 1, 1)
        );
        // A fresh file that still doesn't verify is not installed either,
        // and is downloaded only once.
        assert_eq!(
            install_with(vec![Err("gone".into()), Err("bad signature".into())], true),
            (None, 0, 2, 1)
        );
    }

    #[test]
    fn a_dropped_download_offers_the_download_again() {
        let dropped = on_download_dropped(&downloaded("1.3.0"));
        assert_eq!(dropped.downloaded_version, None);
        let failed = on_download_failure(&dropped, "x", None);
        assert_eq!(failed.status, Status::Available);
        assert!(failed.can_retry);
        assert!(
            can_download(&failed),
            "Restart to update is not offered again"
        );
    }
}
