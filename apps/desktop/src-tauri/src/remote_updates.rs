//! Updates another rein asks for, through the bundled daemon (ADR-095).
//!
//! The daemon forwards `prepare`, `commit` and `cancel` over the control
//! channel (`control.rs`). Prepare drives this app's own updater (ADR-043)
//! with the step rules in `remote_update.rs` until the update is downloaded,
//! and keeps a preparation for five minutes. Commit installs exactly that
//! download, with no re-check of the feed, through the same reservation and
//! handoff as "Restart to update": the daemon is
//! stopped, `reind` verified unlocked, the install recorded, and the app
//! relaunches. Every stage goes back to the daemon as a report.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};

use crate::control::{Failure, FromShell, Stage, ToShell};
use crate::diagnostics;
use crate::remote_update::{self as flow, Attempts, CommitRefusal, Ledger, PrepareAdmission, Step};
use crate::update_machine::UpdateStatus;
use crate::updates::{self, UpdateState};

/// How often a waiting request looks at the updater again.
const POLL: Duration = Duration::from_millis(250);

/// The longest a preparation may run here; the daemon bounds it too.
const PREPARE_BUDGET: Duration = Duration::from_secs(20 * 60);

/// The request running now, the preparation waiting for a commit, and the
/// requests cancelled before they started.
#[derive(Default)]
pub struct RemoteUpdates {
    inner: Mutex<Ledger>,
    /// The newer release last told to the daemon; `None` before the first.
    announced: Mutex<Option<Option<String>>>,
}

impl RemoteUpdates {
    fn lock(&self) -> MutexGuard<'_, Ledger> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn announced(&self) -> MutexGuard<'_, Option<Option<String>>> {
        self.announced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records the release the updater offers now (`current`, its state
    /// re-read; `emitted` only when that cannot be read) as the value to
    /// announce; whether it differs from the last one. Re-reading means two
    /// emits that race outside the updater's lock both record the newest
    /// state, whichever runs last.
    fn record_current(&self, current: Option<&UpdateStatus>, emitted: &UpdateStatus) -> bool {
        self.changed(flow::available_version(current.unwrap_or(emitted)))
    }

    /// Records `available` as the value to announce; whether it differs from
    /// the last one.
    fn changed(&self, available: Option<String>) -> bool {
        let mut announced = self.announced();
        if announced.as_ref() == Some(&available) {
            return false;
        }
        *announced = Some(available);
        true
    }
}

fn ledger(app: &AppHandle) -> MutexGuard<'_, Ledger> {
    app.state::<RemoteUpdates>().inner().lock()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn report(app: &AppHandle, request_id: &str, state: Stage) {
    crate::daemon::send_control(
        app,
        &FromShell::Report {
            request_id: request_id.to_owned(),
            state,
        },
    );
}

fn snapshot(app: &AppHandle) -> UpdateStatus {
    app.state::<UpdateState>().snapshot()
}

/// Handles one message from the daemon, in the order the lines came: each
/// is admitted here before the next line is read, and only the long part (a
/// preparation's download, a commit's install) runs on a task of its own. So
/// a `cancel` read after its `prepare` always finds it, and one read before
/// it is remembered and drops it.
pub fn receive(app: &AppHandle, message: ToShell) {
    match message {
        ToShell::Prepare { request_id } => {
            let admission = ledger(app).admit_prepare(&request_id);
            match admission {
                PrepareAdmission::Start => {
                    diagnostics::info("another rein asked this app to prepare an update");
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move { prepare(&app, request_id).await });
                }
                PrepareAdmission::Busy => report(
                    app,
                    &request_id,
                    Stage::Failed {
                        failure: Failure::Busy,
                        detail: None,
                    },
                ),
                PrepareAdmission::CancelledBeforeStart => {
                    diagnostics::info("an update another rein cancelled is not prepared");
                }
            }
        }
        ToShell::Commit { request_id } => {
            let downloaded = snapshot(app).downloaded_version;
            let admitted = ledger(app).admit_commit(&request_id, now_ms(), downloaded.as_deref());
            match admitted {
                Ok(version) => {
                    let app = app.clone();
                    tauri::async_runtime::spawn(
                        async move { commit(&app, request_id, version).await },
                    );
                }
                Err(CommitRefusal::AlreadyCommitting) => {}
                Err(CommitRefusal::NotPrepared) => report(
                    app,
                    &request_id,
                    Stage::Failed {
                        failure: Failure::NotPrepared,
                        detail: None,
                    },
                ),
            }
        }
        ToShell::Cancel { request_id } => ledger(app).cancel(&request_id),
        ToShell::Ready { .. } => {}
    }
}

/// Runs an admitted preparation and keeps it when it is ready.
async fn prepare(app: &AppHandle, request_id: String) {
    let outcome = run_prepare(app, &request_id).await;
    let ready = match &outcome {
        Some(Stage::ReadyToInstall { target_version }) => Some(target_version.as_str()),
        _ => None,
    };
    // A cancelled one keeps nothing: the daemon already said "cancelled".
    let reports = ledger(app).finish_prepare(&request_id, ready, now_ms() + flow::PREPARED_TTL_MS);
    if let (true, Some(stage)) = (reports, outcome) {
        report(app, &request_id, stage);
    }
}

/// Runs the steps until the request ends. `None` when it was cancelled.
async fn run_prepare(app: &AppHandle, request_id: &str) -> Option<Stage> {
    let deadline = tokio::time::Instant::now() + PREPARE_BUDGET;
    let mut attempts = Attempts::default();
    let mut last_progress = None;
    loop {
        if ledger(app).is_cancelled(request_id) {
            return None;
        }
        if tokio::time::Instant::now() >= deadline {
            return Some(Stage::Failed {
                failure: Failure::DownloadFailed,
                detail: Some("the update did not download in time".to_owned()),
            });
        }
        let state = snapshot(app);
        if let Some(stage) = flow::progress_stage(&state) {
            if last_progress.as_ref() != Some(&stage) {
                report(app, request_id, stage.clone());
                last_progress = Some(stage);
            }
        }
        match flow::next_step(&state, attempts) {
            Step::Done(stage) => return Some(stage),
            Step::Ready(version) => {
                return Some(Stage::ReadyToInstall {
                    target_version: version,
                });
            }
            Step::Wait => tokio::time::sleep(POLL).await,
            Step::Check => {
                attempts.checks += 1;
                report(app, request_id, Stage::Checking);
                last_progress = Some(Stage::Checking);
                let after = updates::run_check(app, false).await;
                // Another action held the updater: this check did not run.
                if after.revision == state.revision {
                    attempts.checks -= 1;
                    tokio::time::sleep(POLL).await;
                }
            }
            Step::Download => {
                attempts.downloads += 1;
                let after = updates::run_download(app).await;
                if after.revision == state.revision {
                    attempts.downloads -= 1;
                    tokio::time::sleep(POLL).await;
                }
            }
        }
    }
}

/// Installs an admitted preparation of `version`.
async fn commit(app: &AppHandle, request_id: String, version: String) {
    diagnostics::info(&format!(
        "another rein asked this app to install rein {version}"
    ));
    report(
        app,
        &request_id,
        Stage::Installing {
            target_version: version.clone(),
        },
    );
    // Success relaunches this app (or exits into the installer); only a
    // failure returns. The daemon may already be stopped then, so the report
    // can go nowhere; the asking rein sees the machine come back on the old
    // version instead, and this app's record says the update did not apply.
    // Exactly the prepared download: no re-check swaps in a newer release
    // under the consent given for this one.
    let outcome = updates::install_admitted(
        app,
        Some(&version),
        crate::update_machine::InstallOrigin::Remote,
    )
    .await;
    ledger(app).forget_prepared(&request_id);
    let detail = outcome.and_then(|status| status.message);
    report(
        app,
        &request_id,
        Stage::Failed {
            failure: Failure::InstallFailed,
            detail,
        },
    );
}

/// The hello the shell writes to a daemon it just started.
pub fn hello(app: &AppHandle) -> FromShell {
    let status = app.try_state::<UpdateState>().map(|state| state.snapshot());
    let available = status.as_ref().and_then(flow::available_version);
    if let Some(remote) = app.try_state::<RemoteUpdates>() {
        *remote.announced() = Some(available.clone());
    }
    FromShell::Hello {
        version: crate::control::CONTROL_VERSION,
        enabled: status.as_ref().is_some_and(|status| status.enabled),
        not_applied_version: status.and_then(|status| status.not_applied_version),
        available_version: available,
    }
}

/// Tells the daemon about a change in the newer release this app knows of
/// (ADR-138), so other reins can offer to update this machine even when
/// their own build is older. Compared here, on every updater emit, so only a
/// change starts the send; the send runs on a task of its own, because the
/// updater's state changes in places that may hold the daemon's lock. Each
/// send reads the newest value announced, so a late task never puts back an
/// older one.
pub fn announce_available(app: &AppHandle, status: &UpdateStatus) {
    let Some(remote) = app.try_state::<RemoteUpdates>() else {
        return;
    };
    // Emits run outside the updater's lock, so this one's `status` may
    // already be older than the state: read the state again.
    let current = app.try_state::<UpdateState>().map(|state| state.snapshot());
    if !remote.record_current(current.as_ref(), status) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(remote) = app.try_state::<RemoteUpdates>() else {
            return;
        };
        let version = remote.announced().clone().flatten();
        crate::daemon::send_control(&app, &FromShell::Available { version });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_of_the_known_release_is_sent() {
        let remote = RemoteUpdates::default();
        // The first value is always news, even "none".
        assert!(remote.changed(None));
        assert!(!remote.changed(None), "a progress tick changes nothing");
        assert!(remote.changed(Some("2.6.0".into())));
        assert!(!remote.changed(Some("2.6.0".into())));
        assert!(remote.changed(Some("2.6.1".into())));
        assert!(remote.changed(None));
        assert_eq!(*remote.announced(), Some(None));
    }

    #[test]
    fn a_late_emit_records_the_updater_state_not_its_own_older_value() {
        let remote = RemoteUpdates::default();
        let none = crate::update_machine::initial("2.5.0".to_owned(), true, true);
        let mut offered = none.clone();
        offered.available_version = Some("2.6.0".into());
        // The emit carrying "2.6.0" runs after the state moved on to "none".
        assert!(remote.record_current(Some(&none), &offered));
        assert_eq!(*remote.announced(), Some(None));
        // Without the state to read, the emitted value stands.
        assert!(remote.record_current(None, &offered));
        assert_eq!(*remote.announced(), Some(Some("2.6.0".into())));
    }
}
