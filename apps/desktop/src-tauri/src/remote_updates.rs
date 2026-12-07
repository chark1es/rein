//! Updates another rein asks for, through the bundled daemon (ADR-089).
//!
//! The daemon forwards `prepare`, `commit` and `cancel` over the control
//! channel (`control.rs`). Prepare drives this app's own updater (ADR-043)
//! with the step rules in `remote_update.rs` until the update is downloaded,
//! and keeps a preparation for five minutes. Commit installs exactly that
//! download, with no re-check of the feed, through the same reservation and
//! handoff as "Restart to update": the daemon is
//! stopped, `reind` verified unlocked, the install recorded, and the app
//! relaunches. Every stage goes back to the daemon as a report.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};

use crate::control::{Failure, FromShell, Stage, ToShell};
use crate::diagnostics;
use crate::remote_update::{self as flow, Attempts, CommitRefusal, Prepared, Step};
use crate::update_machine::UpdateStatus;
use crate::updates::{self, UpdateState};

/// How often a waiting request looks at the updater again.
const POLL: Duration = Duration::from_millis(250);

/// The longest a preparation may run here; the daemon bounds it too.
const PREPARE_BUDGET: Duration = Duration::from_secs(20 * 60);

/// The request running now and the preparation waiting for a commit.
#[derive(Default)]
pub struct RemoteUpdates {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    active: Option<Active>,
    prepared: Option<Prepared>,
}

struct Active {
    request_id: String,
    cancelled: Arc<AtomicBool>,
}

impl RemoteUpdates {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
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

/// Handles one message from the daemon.
pub async fn handle(app: AppHandle, message: ToShell) {
    match message {
        ToShell::Prepare { request_id } => prepare(&app, request_id).await,
        ToShell::Commit { request_id } => commit(&app, request_id).await,
        ToShell::Cancel { request_id } => cancel(&app, &request_id),
    }
}

async fn prepare(app: &AppHandle, request_id: String) {
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let state = app.state::<RemoteUpdates>();
        let mut inner = state.lock();
        if inner.active.is_some() {
            drop(inner);
            report(
                app,
                &request_id,
                Stage::Failed {
                    failure: Failure::Busy,
                    detail: None,
                },
            );
            return;
        }
        // A new preparation replaces one nobody committed.
        if inner
            .prepared
            .as_ref()
            .is_some_and(|prepared| !prepared.committing)
        {
            inner.prepared = None;
        }
        inner.active = Some(Active {
            request_id: request_id.clone(),
            cancelled: Arc::clone(&cancelled),
        });
    }
    diagnostics::info("another rein asked this app to prepare an update");

    let outcome = run_prepare(app, &request_id, &cancelled).await;

    let state = app.state::<RemoteUpdates>();
    let mut inner = state.lock();
    if inner
        .active
        .as_ref()
        .is_some_and(|active| active.request_id == request_id)
    {
        inner.active = None;
    }
    if cancelled.load(Ordering::SeqCst) {
        // The daemon already said "cancelled".
        return;
    }
    if let Some(Stage::ReadyToInstall { target_version }) = &outcome {
        inner.prepared = Some(Prepared {
            request_id: request_id.clone(),
            downloaded_version: target_version.clone(),
            expires_at_ms: now_ms() + flow::PREPARED_TTL_MS,
            committing: false,
        });
    }
    drop(inner);
    if let Some(stage) = outcome {
        report(app, &request_id, stage);
    }
}

/// Runs the steps until the request ends. `None` when it was cancelled.
async fn run_prepare(app: &AppHandle, request_id: &str, cancelled: &AtomicBool) -> Option<Stage> {
    let deadline = tokio::time::Instant::now() + PREPARE_BUDGET;
    let mut attempts = Attempts::default();
    let mut last_progress = None;
    loop {
        if cancelled.load(Ordering::SeqCst) {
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

async fn commit(app: &AppHandle, request_id: String) {
    let admitted = {
        let state = app.state::<RemoteUpdates>();
        let mut inner = state.lock();
        let downloaded = snapshot(app).downloaded_version;
        let admitted = flow::admit_commit(
            inner.prepared.as_ref(),
            &request_id,
            now_ms(),
            downloaded.as_deref(),
        );
        match &admitted {
            Ok(_) => {
                if let Some(prepared) = inner.prepared.as_mut() {
                    prepared.committing = true;
                }
            }
            // A stale or replaced preparation is gone for good.
            Err(CommitRefusal::NotPrepared) => {
                if inner
                    .prepared
                    .as_ref()
                    .is_some_and(|prepared| prepared.request_id == request_id)
                {
                    inner.prepared = None;
                }
            }
            Err(CommitRefusal::AlreadyCommitting) => {}
        }
        admitted
    };
    let version = match admitted {
        Ok(version) => version,
        Err(CommitRefusal::AlreadyCommitting) => return,
        Err(CommitRefusal::NotPrepared) => {
            report(
                app,
                &request_id,
                Stage::Failed {
                    failure: Failure::NotPrepared,
                    detail: None,
                },
            );
            return;
        }
    };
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
    {
        let state = app.state::<RemoteUpdates>();
        let mut inner = state.lock();
        if inner
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.request_id == request_id)
        {
            inner.prepared = None;
        }
    }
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

fn cancel(app: &AppHandle, request_id: &str) {
    let state = app.state::<RemoteUpdates>();
    let mut inner = state.lock();
    if let Some(active) = &inner.active {
        if active.request_id == request_id {
            active.cancelled.store(true, Ordering::SeqCst);
        }
    }
    if inner
        .prepared
        .as_ref()
        .is_some_and(|prepared| prepared.request_id == request_id && !prepared.committing)
    {
        inner.prepared = None;
    }
}

/// The hello the shell writes to a daemon it just started.
pub fn hello(app: &AppHandle) -> FromShell {
    let status = app.try_state::<UpdateState>().map(|state| state.snapshot());
    FromShell::Hello {
        version: crate::control::CONTROL_VERSION,
        enabled: status.as_ref().is_some_and(|status| status.enabled),
        not_applied_version: status.and_then(|status| status.not_applied_version),
    }
}
