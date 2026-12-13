//! What the shell does next for an update another rein asked for
//! (ADR-095), as pure functions. A port of T3 Code's `remoteUpdateFlow`.
//!
//! `remote_updates.rs` runs the steps against the real updater; these rules
//! decide them from the updater's state alone, so they are tested here.

use std::collections::VecDeque;

use crate::control::{Failure, Stage};
use crate::update_machine::{self as machine, ErrorContext, Status, UpdateStatus};

/// Checks a request may run: background races can repeat a state once.
pub const MAX_CHECKS: u32 = 2;

/// Downloads a request may start before it gives up.
pub const MAX_DOWNLOADS: u32 = 3;

/// How long a ready preparation can be committed, in milliseconds.
pub const PREPARED_TTL_MS: u64 = 5 * 60 * 1000;

/// What a request has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attempts {
    pub checks: u32,
    pub downloads: u32,
}

/// The next step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Check,
    Download,
    /// The update is downloaded and installable: the preparation is ready.
    Ready(String),
    /// A check or download runs; wait for it.
    Wait,
    /// The request ends here.
    Done(Stage),
}

/// Whether the release on offer is the one that did not apply here.
pub fn offers_not_applied_version(state: &UpdateStatus) -> bool {
    state.not_applied_version.is_some()
        && state
            .downloaded_version
            .as_ref()
            .or(state.available_version.as_ref())
            == state.not_applied_version.as_ref()
}

/// The newer release this app's updater knows of, for other reins
/// (ADR-138): the newest of the offered and the downloaded version that is
/// newer than this app. `None` for a build that cannot update itself, so a
/// development build never advertises the feed.
pub fn available_version(state: &UpdateStatus) -> Option<String> {
    if !state.enabled {
        return None;
    }
    [&state.available_version, &state.downloaded_version]
        .into_iter()
        .flatten()
        .filter(|version| machine::is_newer(version, &state.current_version))
        .fold(None::<&String>, |best, version| match best {
            Some(best) if !machine::is_newer(version, best) => Some(best),
            _ => Some(version),
        })
        .cloned()
}

/// Whether a release newer than the one downloaded here is offered: the
/// case where installing the download would fall short of the release
/// [`available_version`] advertises. Whether that download can start right
/// now (a failed check clears the download error that allows it) is
/// decided by the caller.
fn offers_newer_than_downloaded(state: &UpdateStatus) -> bool {
    match (&state.available_version, &state.downloaded_version) {
        (Some(offered), Some(downloaded)) => machine::is_newer(offered, downloaded),
        _ => false,
    }
}

fn failed(failure: Failure, message: Option<&String>) -> Step {
    Step::Done(Stage::Failed {
        failure,
        detail: message.cloned(),
    })
}

/// The next step for `state` after `attempts`.
pub fn next_step(state: &UpdateStatus, attempts: Attempts) -> Step {
    if !state.enabled || state.status == Status::Disabled {
        return failed(Failure::dev_build(), None);
    }
    // Reinstalling a version that did not apply restarts the app without
    // updating it; someone retries it there. The feed may offer a newer one
    // by now, so this is decided only after this request's own check.
    if offers_not_applied_version(state) {
        if attempts.checks == 0 {
            return Step::Check;
        }
        return failed(
            Failure::NotApplied {
                version: state.not_applied_version.clone().unwrap_or_default(),
            },
            None,
        );
    }
    // A newer release is offered than the one downloaded here (its download
    // failed, or has not started): this machine advertises that newer one
    // (`available_version`), so the preparation never reports the older
    // download ready. It downloads the newer one when it can, waits for a
    // check or download in flight, checks again when a failed check left no
    // way to download, and fails once the caps run out. The older download
    // stays for a local "Restart to update".
    if offers_newer_than_downloaded(state) {
        if machine::can_download(state) {
            if attempts.downloads >= MAX_DOWNLOADS {
                return failed(Failure::DownloadFailed, state.message.as_ref());
            }
            return Step::Download;
        }
        return match state.status {
            Status::Downloading | Status::Checking => Step::Wait,
            _ if attempts.checks < MAX_CHECKS => Step::Check,
            _ => failed(
                match state.error_context {
                    Some(ErrorContext::Download) => Failure::DownloadFailed,
                    _ => Failure::CheckFailed,
                },
                state.message.as_ref(),
            ),
        };
    }
    if machine::can_install(state) {
        if let Some(version) = &state.downloaded_version {
            return Step::Ready(version.clone());
        }
    }
    match state.status {
        Status::Downloading | Status::Checking => Step::Wait,
        Status::Available => {
            if attempts.downloads >= MAX_DOWNLOADS {
                failed(Failure::DownloadFailed, state.message.as_ref())
            } else {
                Step::Download
            }
        }
        // A background result is stale until this request checked itself.
        Status::UpToDate if attempts.checks == 0 => Step::Check,
        Status::UpToDate => Step::Done(Stage::UpToDate),
        Status::Error if attempts.checks == 0 => Step::Check,
        Status::Error => failed(
            match state.error_context {
                Some(ErrorContext::Download) => Failure::DownloadFailed,
                Some(ErrorContext::Install) => Failure::InstallFailed,
                _ => Failure::CheckFailed,
            },
            state.message.as_ref(),
        ),
        _ if attempts.checks >= MAX_CHECKS => failed(Failure::CheckFailed, None),
        _ => Step::Check,
    }
}

/// The stage another rein sees while the updater is in `state`, if any.
pub fn progress_stage(state: &UpdateStatus) -> Option<Stage> {
    match state.status {
        Status::Checking => Some(Stage::Checking),
        Status::Downloading => Some(Stage::Downloading {
            percent: state.download_percent,
        }),
        _ => None,
    }
}

/// A preparation another rein may commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub request_id: String,
    pub downloaded_version: String,
    pub expires_at_ms: u64,
    pub committing: bool,
}

/// Why a commit is not admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitRefusal {
    /// Unknown, expired, or the download changed since.
    NotPrepared,
    /// This commit is already installing.
    AlreadyCommitting,
}

/// Admits a commit of `request_id` at `now_ms`, with `downloaded` the
/// version the updater holds now. The caller marks the preparation
/// committing on `Ok`.
pub fn admit_commit(
    prepared: Option<&Prepared>,
    request_id: &str,
    now_ms: u64,
    downloaded: Option<&str>,
) -> Result<String, CommitRefusal> {
    let Some(prepared) = prepared.filter(|prepared| prepared.request_id == request_id) else {
        return Err(CommitRefusal::NotPrepared);
    };
    if prepared.committing {
        return Err(CommitRefusal::AlreadyCommitting);
    }
    if prepared.expires_at_ms <= now_ms || downloaded != Some(prepared.downloaded_version.as_str())
    {
        return Err(CommitRefusal::NotPrepared);
    }
    Ok(prepared.downloaded_version.clone())
}

/// How many cancels of requests not started here are remembered.
const CANCELLED_BEFORE_START: usize = 32;

/// The request running here, the preparation waiting for a commit, and the
/// requests cancelled before their `prepare` arrived. The daemon writes
/// `prepare` from the request's own task and `cancel` from the cancel
/// request, so a cancel can come first (T3 Code's `cancelledBeforeStart`).
#[derive(Debug, Default)]
pub struct Ledger {
    active: Option<ActiveRequest>,
    pub prepared: Option<Prepared>,
    cancelled_before_start: VecDeque<String>,
}

#[derive(Debug)]
struct ActiveRequest {
    request_id: String,
    cancelled: bool,
}

/// What to do with a `prepare`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareAdmission {
    /// Run it.
    Start,
    /// Another request runs: refuse it as busy.
    Busy,
    /// It was cancelled before it arrived: drop it without a word; the
    /// daemon already said "cancelled".
    CancelledBeforeStart,
}

impl Ledger {
    /// Admits a `prepare` of `request_id`.
    pub fn admit_prepare(&mut self, request_id: &str) -> PrepareAdmission {
        if let Some(index) = self
            .cancelled_before_start
            .iter()
            .position(|id| id == request_id)
        {
            self.cancelled_before_start.remove(index);
            return PrepareAdmission::CancelledBeforeStart;
        }
        if self.active.is_some() {
            return PrepareAdmission::Busy;
        }
        // A new preparation replaces one nobody committed.
        if self
            .prepared
            .as_ref()
            .is_some_and(|prepared| !prepared.committing)
        {
            self.prepared = None;
        }
        self.active = Some(ActiveRequest {
            request_id: request_id.to_owned(),
            cancelled: false,
        });
        PrepareAdmission::Start
    }

    /// Whether the running `request_id` was cancelled.
    pub fn is_cancelled(&self, request_id: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.request_id == request_id && active.cancelled)
    }

    /// Ends the running `request_id`, keeping a ready download as its
    /// preparation until `expires_at_ms`. False when it was cancelled: then
    /// nothing is kept and nothing is reported.
    pub fn finish_prepare(
        &mut self,
        request_id: &str,
        ready: Option<&str>,
        expires_at_ms: u64,
    ) -> bool {
        let cancelled = self.is_cancelled(request_id);
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.request_id == request_id)
        {
            self.active = None;
        }
        if cancelled {
            return false;
        }
        if let Some(version) = ready {
            self.prepared = Some(Prepared {
                request_id: request_id.to_owned(),
                downloaded_version: version.to_owned(),
                expires_at_ms,
                committing: false,
            });
        }
        true
    }

    /// Cancels `request_id`: stops it while it runs, drops its preparation
    /// unless a commit started, and otherwise remembers it so a `prepare`
    /// that arrives later is dropped.
    pub fn cancel(&mut self, request_id: &str) {
        if let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.request_id == request_id)
        {
            active.cancelled = true;
            return;
        }
        if let Some(prepared) = self
            .prepared
            .as_ref()
            .filter(|prepared| prepared.request_id == request_id)
        {
            if !prepared.committing {
                self.prepared = None;
            }
            return;
        }
        if self.cancelled_before_start.len() == CANCELLED_BEFORE_START {
            self.cancelled_before_start.pop_front();
        }
        self.cancelled_before_start.push_back(request_id.to_owned());
    }

    /// Admits a commit of `request_id` (see [`admit_commit`]), marking the
    /// preparation committing on `Ok` and dropping a stale one for good.
    pub fn admit_commit(
        &mut self,
        request_id: &str,
        now_ms: u64,
        downloaded: Option<&str>,
    ) -> Result<String, CommitRefusal> {
        let admitted = admit_commit(self.prepared.as_ref(), request_id, now_ms, downloaded);
        match &admitted {
            Ok(_) => {
                if let Some(prepared) = self.prepared.as_mut() {
                    prepared.committing = true;
                }
            }
            Err(CommitRefusal::NotPrepared) => self.forget_prepared(request_id),
            Err(CommitRefusal::AlreadyCommitting) => {}
        }
        admitted
    }

    /// Drops `request_id`'s preparation, committing or not.
    pub fn forget_prepared(&mut self, request_id: &str) {
        if self
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.request_id == request_id)
        {
            self.prepared = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Attempts = Attempts {
        checks: 0,
        downloads: 0,
    };
    const CHECKED: Attempts = Attempts {
        checks: 1,
        downloads: 0,
    };

    fn state() -> UpdateStatus {
        machine::initial("1.2.3".to_owned(), true, true)
    }

    fn with(edit: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
        let mut state = state();
        edit(&mut state);
        state
    }

    #[test]
    fn the_newest_known_release_is_announced() {
        assert_eq!(available_version(&state()), None);
        let offered = with(|state| state.available_version = Some("1.3.0".into()));
        assert_eq!(available_version(&offered).as_deref(), Some("1.3.0"));
        let both = with(|state| {
            state.available_version = Some("1.3.0".into());
            state.downloaded_version = Some("1.4.0".into());
        });
        assert_eq!(available_version(&both).as_deref(), Some("1.4.0"));
        let stale = with(|state| state.available_version = Some("1.2.3".into()));
        assert_eq!(
            available_version(&stale),
            None,
            "the running version is no update"
        );
        let mut disabled = offered.clone();
        disabled.enabled = false;
        assert_eq!(available_version(&disabled), None);
    }

    #[test]
    fn a_disabled_updater_fails_at_once() {
        let disabled = machine::initial("1.2.3".to_owned(), false, true);
        assert_eq!(
            next_step(&disabled, NONE),
            Step::Done(Stage::Failed {
                failure: Failure::dev_build(),
                detail: None
            })
        );
    }

    #[test]
    fn a_version_that_did_not_apply_is_not_installed_again() {
        let not_applied = with(|state| {
            state.status = Status::Available;
            state.available_version = Some("1.2.4".into());
            state.not_applied_version = Some("1.2.4".into());
        });
        let downloaded = with(|state| {
            state.status = Status::Downloaded;
            state.downloaded_version = Some("1.2.4".into());
            state.not_applied_version = Some("1.2.4".into());
        });
        for state in [&not_applied, &downloaded] {
            assert_eq!(next_step(state, NONE), Step::Check, "the feed may move on");
            assert_eq!(
                next_step(state, CHECKED),
                Step::Done(Stage::Failed {
                    failure: Failure::NotApplied {
                        version: "1.2.4".into()
                    },
                    detail: None
                })
            );
        }
        let newer = with(|state| {
            state.status = Status::Available;
            state.available_version = Some("1.2.5".into());
            state.not_applied_version = Some("1.2.4".into());
        });
        assert_eq!(next_step(&newer, NONE), Step::Download);
    }

    #[test]
    fn ready_only_from_a_state_the_install_accepts() {
        let downloaded = with(|state| {
            state.status = Status::Downloaded;
            state.downloaded_version = Some("1.2.4".into());
        });
        assert_eq!(next_step(&downloaded, NONE), Step::Ready("1.2.4".into()));
        let install_error = with(|state| {
            state.status = Status::Downloaded;
            state.downloaded_version = Some("1.2.4".into());
            state.error_context = Some(ErrorContext::Install);
        });
        assert_eq!(next_step(&install_error, NONE), Step::Ready("1.2.4".into()));
        let background_error = with(|state| {
            state.status = Status::Error;
            state.downloaded_version = Some("1.2.4".into());
        });
        assert_eq!(
            next_step(&background_error, NONE),
            Step::Ready("1.2.4".into())
        );
        let stale_error = with(|state| {
            state.status = Status::Error;
            state.downloaded_version = Some("1.2.4".into());
            state.error_context = Some(ErrorContext::Check);
            state.message = Some("feed unreachable".into());
        });
        assert_eq!(next_step(&stale_error, NONE), Step::Check);
        assert_eq!(
            next_step(&stale_error, CHECKED),
            Step::Done(Stage::Failed {
                failure: Failure::CheckFailed,
                detail: Some("feed unreachable".into())
            })
        );
    }

    #[test]
    fn an_available_update_downloads_until_the_cap() {
        let available = with(|state| {
            state.status = Status::Available;
            state.available_version = Some("1.2.4".into());
        });
        assert_eq!(next_step(&available, NONE), Step::Download);
        let capped = Attempts {
            checks: 1,
            downloads: MAX_DOWNLOADS,
        };
        assert_eq!(
            next_step(&available, capped),
            Step::Done(Stage::Failed {
                failure: Failure::DownloadFailed,
                detail: None
            })
        );
        let blipped = with(|state| {
            state.status = Status::Available;
            state.available_version = Some("1.2.4".into());
            state.message = Some("network blipped".into());
        });
        assert_eq!(
            next_step(&blipped, capped),
            Step::Done(Stage::Failed {
                failure: Failure::DownloadFailed,
                detail: Some("network blipped".into())
            })
        );
    }

    /// 2.5.0 runs, 2.6.0 is downloaded, then 2.7.0 is offered and its
    /// download fails: the state the reducers leave.
    fn newer_download_failed() -> UpdateStatus {
        let running = machine::initial("2.5.0".to_owned(), true, true);
        let offered = machine::on_update_available(&running, "2.6.0", None, 1);
        let downloaded =
            machine::on_download_complete(&machine::on_download_start(&offered), "2.6.0");
        let newer = machine::on_update_available(&downloaded, "2.7.0", None, 2);
        machine::on_download_failure(&machine::on_download_start(&newer), "network blipped", None)
    }

    #[test]
    fn a_failed_newer_download_is_retried_instead_of_installing_the_older_one() {
        let failed_once = newer_download_failed();
        assert_eq!(available_version(&failed_once).as_deref(), Some("2.7.0"));
        let once = Attempts {
            checks: 1,
            downloads: 1,
        };
        assert_eq!(next_step(&failed_once, once), Step::Download);
        assert_eq!(
            next_step(&failed_once, NONE),
            Step::Download,
            "a background download that failed is retried too"
        );
        let retried =
            machine::on_download_complete(&machine::on_download_start(&failed_once), "2.7.0");
        assert_eq!(
            next_step(
                &retried,
                Attempts {
                    checks: 1,
                    downloads: 2
                }
            ),
            Step::Ready("2.7.0".into())
        );
    }

    #[test]
    fn a_newer_download_that_keeps_failing_ends_in_a_failure_not_the_older_release() {
        let mut state = newer_download_failed();
        let mut attempts = Attempts {
            checks: 1,
            downloads: 1,
        };
        while attempts.downloads < MAX_DOWNLOADS {
            assert_eq!(next_step(&state, attempts), Step::Download);
            state = machine::on_download_failure(
                &machine::on_download_start(&state),
                "network blipped",
                None,
            );
            attempts.downloads += 1;
        }
        assert_eq!(
            next_step(&state, attempts),
            Step::Done(Stage::Failed {
                failure: Failure::DownloadFailed,
                detail: Some("network blipped".into())
            })
        );
        // The older download stays ready for a local "Restart to update".
        assert_eq!(state.downloaded_version.as_deref(), Some("2.6.0"));
        assert!(machine::can_install(&state));
    }

    #[test]
    fn a_failed_check_after_a_failed_newer_download_never_readies_the_older_one() {
        // The next background check fails: it clears the download error, so
        // the newer release can't be downloaded straight away, yet 2.7.0 is
        // still advertised and 2.6.0 still installable.
        let checked = machine::on_check_failure(
            &machine::on_check_start(&newer_download_failed(), 3),
            "feed unreachable",
            3,
        );
        assert_eq!(available_version(&checked).as_deref(), Some("2.7.0"));
        assert!(machine::can_install(&checked));
        assert!(!machine::can_download(&checked));
        let once = Attempts {
            checks: 0,
            downloads: 1,
        };
        assert_eq!(next_step(&checked, once), Step::Check);
        assert_eq!(
            next_step(&machine::on_check_start(&checked, 4), once),
            Step::Wait
        );
        // The check finds 2.7.0 again: it downloads, then is ready on 2.7.0.
        let found =
            machine::on_update_available(&machine::on_check_start(&checked, 4), "2.7.0", None, 4);
        let after_check = Attempts {
            checks: 1,
            downloads: 1,
        };
        assert_eq!(next_step(&found, after_check), Step::Download);
        // Every check fails: the request fails rather than install 2.6.0.
        let mut state = checked;
        let mut attempts = once;
        while attempts.checks < MAX_CHECKS {
            assert_eq!(next_step(&state, attempts), Step::Check);
            state = machine::on_check_failure(
                &machine::on_check_start(&state, 5),
                "feed unreachable",
                5,
            );
            attempts.checks += 1;
        }
        assert!(matches!(
            next_step(&state, attempts),
            Step::Done(Stage::Failed { .. })
        ));
        assert_eq!(state.downloaded_version.as_deref(), Some("2.6.0"));
        assert!(machine::can_install(&state));
    }

    #[test]
    fn background_results_are_checked_again_before_they_are_trusted() {
        let up_to_date = with(|state| state.status = Status::UpToDate);
        let error = with(|state| {
            state.status = Status::Error;
            state.error_context = Some(ErrorContext::Check);
            state.message = Some("feed unreachable".into());
        });
        assert_eq!(next_step(&up_to_date, NONE), Step::Check);
        assert_eq!(next_step(&error, NONE), Step::Check);
        assert_eq!(next_step(&up_to_date, CHECKED), Step::Done(Stage::UpToDate));
        assert_eq!(
            next_step(&error, CHECKED),
            Step::Done(Stage::Failed {
                failure: Failure::CheckFailed,
                detail: Some("feed unreachable".into())
            })
        );
    }

    #[test]
    fn running_work_is_waited_on_and_silence_is_bounded() {
        for status in [Status::Checking, Status::Downloading] {
            assert_eq!(
                next_step(&with(|state| state.status = status), NONE),
                Step::Wait
            );
        }
        assert_eq!(next_step(&state(), NONE), Step::Check, "idle");
        assert_eq!(
            next_step(
                &state(),
                Attempts {
                    checks: MAX_CHECKS,
                    downloads: 0
                }
            ),
            Step::Done(Stage::Failed {
                failure: Failure::CheckFailed,
                detail: None
            })
        );
    }

    #[test]
    fn progress_follows_the_updater() {
        assert_eq!(
            progress_stage(&with(|state| state.status = Status::Checking)),
            Some(Stage::Checking)
        );
        assert_eq!(
            progress_stage(&with(|state| {
                state.status = Status::Downloading;
                state.download_percent = Some(30);
            })),
            Some(Stage::Downloading { percent: Some(30) })
        );
        assert_eq!(progress_stage(&state()), None);
    }

    fn prepared() -> Prepared {
        Prepared {
            request_id: "r1".into(),
            downloaded_version: "1.2.4".into(),
            expires_at_ms: 1_000,
            committing: false,
        }
    }

    #[test]
    fn a_commit_installs_only_the_fresh_preparation_it_names() {
        let ready = prepared();
        assert_eq!(
            admit_commit(Some(&ready), "r1", 999, Some("1.2.4")),
            Ok("1.2.4".into())
        );
        assert_eq!(
            admit_commit(None, "r1", 0, Some("1.2.4")),
            Err(CommitRefusal::NotPrepared)
        );
        assert_eq!(
            admit_commit(Some(&ready), "r2", 0, Some("1.2.4")),
            Err(CommitRefusal::NotPrepared),
            "another id"
        );
        assert_eq!(
            admit_commit(Some(&ready), "r1", 1_000, Some("1.2.4")),
            Err(CommitRefusal::NotPrepared),
            "expired"
        );
        assert_eq!(
            admit_commit(Some(&ready), "r1", 0, Some("1.2.5")),
            Err(CommitRefusal::NotPrepared),
            "a background download replaced it"
        );
        let committing = Prepared {
            committing: true,
            ..prepared()
        };
        assert_eq!(
            admit_commit(Some(&committing), "r1", 0, Some("1.2.4")),
            Err(CommitRefusal::AlreadyCommitting)
        );
    }

    #[test]
    fn a_cancel_that_arrives_before_its_prepare_drops_that_prepare() {
        let mut ledger = Ledger::default();
        ledger.cancel("r1");
        assert_eq!(
            ledger.admit_prepare("r1"),
            PrepareAdmission::CancelledBeforeStart
        );
        // Remembered once: the id is free again, and nothing runs.
        assert_eq!(ledger.admit_prepare("r2"), PrepareAdmission::Start);
        assert_eq!(ledger.admit_prepare("r3"), PrepareAdmission::Busy);
    }

    #[test]
    fn a_cancel_during_a_preparation_keeps_nothing_and_reports_nothing() {
        let mut ledger = Ledger::default();
        assert_eq!(ledger.admit_prepare("r1"), PrepareAdmission::Start);
        assert!(!ledger.is_cancelled("r1"));
        ledger.cancel("r1");
        assert!(ledger.is_cancelled("r1"));
        assert!(!ledger.finish_prepare("r1", Some("1.2.4"), 1_000));
        assert_eq!(ledger.prepared, None);
        assert_eq!(ledger.admit_prepare("r2"), PrepareAdmission::Start);
    }

    #[test]
    fn a_ready_preparation_is_committed_once_or_cancelled_before_its_commit() {
        let mut ledger = Ledger::default();
        ledger.admit_prepare("r1");
        assert!(ledger.finish_prepare("r1", Some("1.2.4"), 1_000));
        assert_eq!(ledger.prepared, Some(prepared()));
        assert_eq!(
            ledger.admit_commit("r1", 0, Some("1.2.4")),
            Ok("1.2.4".into())
        );
        // A cancel after the commit started changes nothing.
        ledger.cancel("r1");
        assert!(
            ledger
                .prepared
                .as_ref()
                .is_some_and(|ready| ready.committing)
        );
        assert_eq!(
            ledger.admit_commit("r1", 0, Some("1.2.4")),
            Err(CommitRefusal::AlreadyCommitting)
        );

        let mut ledger = Ledger::default();
        ledger.admit_prepare("r1");
        ledger.finish_prepare("r1", Some("1.2.4"), 1_000);
        ledger.cancel("r1");
        assert_eq!(ledger.prepared, None);
        assert_eq!(
            ledger.admit_commit("r1", 0, Some("1.2.4")),
            Err(CommitRefusal::NotPrepared)
        );
        // That cancel was for a known request: a later prepare of another
        // id is not affected.
        assert_eq!(ledger.admit_prepare("r2"), PrepareAdmission::Start);
    }

    #[test]
    fn a_new_preparation_replaces_one_nobody_committed() {
        let mut ledger = Ledger::default();
        ledger.admit_prepare("r1");
        ledger.finish_prepare("r1", Some("1.2.4"), 1_000);
        assert_eq!(ledger.admit_prepare("r2"), PrepareAdmission::Start);
        assert_eq!(ledger.prepared, None);
    }

    #[test]
    fn cancels_of_requests_never_seen_are_remembered_within_a_bound() {
        let mut ledger = Ledger::default();
        for index in 0..=CANCELLED_BEFORE_START {
            ledger.cancel(&format!("old{index}"));
        }
        // The oldest fell out; the newest is still remembered.
        assert_eq!(ledger.admit_prepare("old0"), PrepareAdmission::Start);
        ledger.finish_prepare("old0", None, 0);
        assert_eq!(
            ledger.admit_prepare(&format!("old{CANCELLED_BEFORE_START}")),
            PrepareAdmission::CancelledBeforeStart
        );
    }
}
