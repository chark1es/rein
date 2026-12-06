//! What the shell does next for an update another rein asked for
//! (ADR-089), as pure functions. A port of T3 Code's `remoteUpdateFlow`.
//!
//! `remote_updates.rs` runs the steps against the real updater; these rules
//! decide them from the updater's state alone, so they are tested here.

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
}
