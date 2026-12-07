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
}

/// The version that failed to apply, when the app still runs the version the
/// install started from.
pub fn not_applied_version(record: &InstallRecord, app_version: &str) -> Option<String> {
    (record.from_version == app_version && record.target_version != app_version)
        .then(|| record.target_version.clone())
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

/// Reads the record on launch. Returns the version that did not apply and
/// keeps the file; otherwise (it applied, or the file is missing or
/// unreadable) removes it and returns `None`.
pub fn read_not_applied(path: &Path, app_version: &str) -> Option<String> {
    let version = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<InstallRecord>(&bytes).ok())
        .and_then(|record| not_applied_version(&record, app_version));
    if version.is_none() {
        remove_install_record(path);
    }
    version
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
    UpdateStatus {
        status: Status::Checking,
        checked_at: Some(checked_at),
        release_notes: if downloaded {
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

/// A failed check keeps an already-downloaded update ready to install.
pub fn on_check_failure(state: &UpdateStatus, message: &str, checked_at: u64) -> UpdateStatus {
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
/// confirmation and the install. `ready` is the version of the bytes in
/// memory; `expected` the version the view showed, when it sent one.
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
        // The state and the bytes in memory disagree.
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

    #[test]
    fn the_install_record_reports_an_update_that_did_not_apply() {
        let record = InstallRecord {
            from_version: "1.2.1".to_owned(),
            target_version: "1.3.0".to_owned(),
        };
        assert_eq!(
            not_applied_version(&record, "1.2.1").as_deref(),
            Some("1.3.0")
        );
        assert_eq!(not_applied_version(&record, "1.3.0"), None, "it applied");
        assert_eq!(not_applied_version(&record, "1.4.0"), None, "moved on");
    }

    #[test]
    fn the_install_record_round_trips_as_camel_case_json() {
        let record = InstallRecord {
            from_version: "1.2.1".to_owned(),
            target_version: "1.3.0".to_owned(),
        };
        let json = serde_json::to_string(&record).unwrap();
        assert_eq!(json, r#"{"fromVersion":"1.2.1","targetVersion":"1.3.0"}"#);
        assert_eq!(
            serde_json::from_str::<InstallRecord>(&json).unwrap(),
            record
        );
    }

    #[test]
    fn the_install_record_file_is_kept_only_while_the_update_did_not_apply() {
        let directory = std::env::temp_dir().join(format!(
            "rein-install-record-{}-{}",
            std::process::id(),
            line!()
        ));
        let path = directory.join(INSTALL_RECORD_FILE);
        let record = InstallRecord {
            from_version: "1.2.1".to_owned(),
            target_version: "1.3.0".to_owned(),
        };
        write_install_record(&path, &record).unwrap();

        assert_eq!(read_not_applied(&path, "1.2.1").as_deref(), Some("1.3.0"));
        assert!(path.exists(), "kept so the next launch still knows");

        assert_eq!(read_not_applied(&path, "1.3.0"), None);
        assert!(!path.exists(), "removed once the update applied");

        assert_eq!(read_not_applied(&path, "1.3.0"), None, "missing is fine");

        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_not_applied(&path, "1.2.1"), None);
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
}
