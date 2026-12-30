//! Scheduled tasks and webhook automations.
//!
//! The daemon owns one timer for every task. A task is stored in the journal
//! (so schedules, secrets and history survive a restart), the runner sleeps
//! until the next due instant instead of polling, and every run goes through
//! the existing [`ThreadManager`] entry points. Webhook deliveries render the
//! request into the prompt and start the same run path.
//!
//! Missed slots collapse into one run: a task that was due while the daemon
//! was down runs once at startup, then moves to its next real occurrence. A
//! run that is still working makes the next slot skip, and the skip is kept in
//! the bounded history. A task that continues a thread waits behind somebody
//! else's turn there instead, with at most one run waiting (ADR-268).
//!
//! # One run per slot
//!
//! Every trigger goes through [`ScheduleService::admit`], which rechecks the
//! task under a per-task lock (still enabled, still due, nothing already in
//! flight) and reserves it before a harness is asked to start. A second
//! delivery for the same task is recorded as a skip, and a slot picked by the
//! clock before a pause is refused rather than dispatched. A Once slot is
//! reserved on admission. Only a matching unaccepted launch can return it.
//!
//! # One writer per task
//!
//! All task writes share a per-task lock and run bookkeeping re-reads the
//! current row before it commits. A rotation or an edit that races a run is
//! therefore never undone by the run's snapshot, and the run history and the
//! task's advanced clock are committed in one journal transaction. When that
//! transaction fails, the task keeps its real next slot and only the run's
//! write is retried on its own backoff; no slot is ever admitted again for it.

mod dispatch;
mod math;
pub(crate) const LAUNCH_PREFIX: &str = "agent-launch:schedule-v2:";
mod webhook;

pub use math::{
    CronExpr, MAX_INTERVAL_MINUTES, ScheduleError as ScheduleMathError, daemon_timezone,
    daemon_timezone_name, describe, next_after, parse_timezone, resolve_timezone,
};
pub use webhook::{
    MAX_RENDERED_PROMPT_BYTES, UNTRUSTED_NOTICE, WebhookRequest, placeholder_count, render_prompt,
    sanitize as sanitize_webhook_request, wrap_untrusted,
};

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    HarnessKind, ProtoError, ProtoErrorCode, ScheduleDestination, ScheduleDraft, ScheduleEvent,
    ScheduleRun, ScheduleRunOutcome, ScheduleSpec, ScheduleTask, ScheduleTaskId,
    WEBHOOK_RATE_LIMIT_PER_MINUTE, WebhookFiltered,
};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedSemaphorePermit, Semaphore, broadcast};
use tokio::task::{JoinHandle, JoinSet};

use crate::journal::{Journal, JournalError, ScheduledRun};
use crate::threads::{
    Clock, CreatedThread, ManagerError, NewThread, ScheduledRunPlace, ThreadManager,
};

/// How many runs one task keeps.
pub const HISTORY_LIMIT: usize = 100;

/// Longest task name the daemon accepts, in characters.
pub const MAX_NAME_CHARS: usize = 120;

/// Longest prompt the daemon accepts, in bytes.
pub const MAX_PROMPT_BYTES: usize = 256 * 1024;

/// How often a runner with nothing scheduled re-checks the clock.
///
/// A new task, an edit and a webhook wake the runner immediately; this only
/// covers a system clock or time-zone change on a daemon with no tasks.
const IDLE_WAKE: Duration = Duration::from_secs(3600);

/// Longest single sleep of the runner, even with a slot armed further out.
///
/// Tokio's timer runs on the monotonic clock, which stops while Linux and
/// macOS are suspended: a sleep armed for a slot 15 hours out still has 15
/// awake hours to go after the lid opens. Sleeping in bounded slices and
/// re-reading the wall clock after each one makes a slot that came due during
/// a suspend fire within one slice of waking.
const MAX_RUNNER_SLEEP: Duration = Duration::from_secs(60);

/// First wait after a run that could not be recorded.
const RETRY_BASE_SECS: i64 = 30;

/// Scheduled runs that may be starting their thread at once.
///
/// Each due run starts on its own task, so one that hangs while starting (a
/// stuck git hook, a wedged harness) never holds back the others (t3code
/// #52529). The cap keeps a burst of tasks due in the same minute from
/// starting every agent at once.
const MAX_STARTING_RUNS: usize = 4;

/// How long a scheduled run's start may hold one of the
/// [`MAX_STARTING_RUNS`] places. A start still going after this gives its
/// place to the next run and is left to finish: cancelling a thread half way
/// through its creation would be worse than a late start.
const START_PLACE_DEADLINE: Duration = Duration::from_secs(120);

/// How long shutdown lets a scheduled run that is already starting finish and
/// record itself before it is cancelled. Short, so a stop still fits the
/// desktop shell's quit budget.
const SHUTDOWN_START_GRACE: Duration = Duration::from_secs(2);

/// Longest wait after repeated recording failures.
const RETRY_CAP_SECS: i64 = 3600;

/// The prefix of a webhook task's public path.
pub const WEBHOOK_PREFIX: &str = "/webhooks/";

/// How a disarm failure starts its detail in a task's history.
///
/// `open()` uses it to recognize the row an older daemon disarmed, so the
/// pause is only restored for a task that really failed to name its next slot.
const DISARM_DETAIL_PREFIX: &str = "Its schedule has no next run:";

/// Why a run failed whose thread moved to another computer.
const THREAD_DEPARTED: &str = "This task's thread continues on another computer, so the task \
     cannot run here. Create the task on that computer, or edit this one to start a new thread.";

/// Why a trigger was skipped while another one was being started.
const ALREADY_STARTING: &str = "Another run of this task was already starting.";

/// Why a slot was skipped whose task still works on its last run.
const STILL_WORKING: &str = "The previous run is still working.";

/// What the history adds to a run that waited for its turn (ADR-268). It is
/// kept, so it says what happened rather than what is.
const RUN_WAITS: &str = "Queued behind the thread's other work.";

/// Deliveries a task with filters may read in a rolling minute.
///
/// Only a delivery that matches counts against
/// [`WEBHOOK_RATE_LIMIT_PER_MINUTE`], so that a sender's other events cannot
/// use that limit up. This bounds the reading instead.
const WEBHOOK_READS_PER_MINUTE: usize = 300;

/// Why a schedule request failed.
#[derive(Debug)]
pub enum ScheduleServiceError {
    /// The task does not exist.
    NotFound(ScheduleTaskId),
    /// The fields cannot be saved as written.
    Invalid(String),
    /// The request conflicts with current state.
    Conflict(String),
    /// Durable storage failed.
    Internal(String),
}

impl std::fmt::Display for ScheduleServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no scheduled task `{id}` exists on this daemon"),
            Self::Invalid(message) => f.write_str(message),
            Self::Conflict(message) => f.write_str(message),
            Self::Internal(message) => f.write_str(message),
        }
    }
}

impl ScheduleServiceError {
    /// Maps to the wire error, preserving a user-facing hint.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::NotFound(id) => ProtoError::plain(
                ProtoErrorCode::NotFound,
                format!("no scheduled task `{id}` exists on this daemon"),
            ),
            Self::Invalid(message) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                message,
                "Fix the highlighted field and save again",
            ),
            Self::Conflict(message) => ProtoError::plain(ProtoErrorCode::Conflict, message),
            Self::Internal(message) => ProtoError::plain(ProtoErrorCode::Internal, message),
        }
    }
}

impl From<crate::journal::JournalError> for ScheduleServiceError {
    fn from(error: crate::journal::JournalError) -> Self {
        Self::Internal(format!("could not save the scheduled task: {error}"))
    }
}

/// What the HTTP endpoint should answer for a webhook delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebhookOutcome {
    /// The run was accepted and starts asynchronously.
    Accepted,
    /// The delivery does not match the task's filters, so nothing starts.
    Filtered,
    /// Another delivery for this task is starting; this one was recorded as a
    /// skip.
    Skipped,
    /// The task is waiting for recovery, and this delivery was skipped.
    Held,
    /// The daemon could not save this delivery for launch.
    Unavailable,
    /// No enabled webhook task owns this path (or it was rotated away).
    NotFound,
    /// The task is over its per-minute delivery limit.
    RateLimited,
    /// The delivery was understood but cannot be used.
    Rejected(String),
}

/// The first half of a webhook delivery: the path was accepted and a rate slot
/// taken, and the caller may now read the body.
///
/// The task itself is reserved only once the body has been read and matches
/// its filters (ADR-268): a delivery it ignores, or one that arrives slowly,
/// must not turn another one away.
///
/// Keeping this separate from [`ScheduleService::deliver_webhook`] is what lets
/// the HTTP handler reject a wrong path before it reads a single body byte.
pub enum WebhookStart {
    /// The delivery may proceed; read the request and hand it back.
    Start(Box<WebhookAdmission>),
    /// No enabled task owns the path.
    NotFound,
    /// The task is over its per-minute limit.
    RateLimited,
    /// The task or its template cannot accept a delivery.
    Rejected(String),
}

/// A webhook delivery whose path was accepted. What the task asks for is read
/// again when the delivery is decided: only what cannot change is kept here.
pub struct WebhookAdmission {
    task_id: ScheduleTaskId,
    /// The path the delivery came in on.
    path: Option<String>,
    /// The run slot taken before the body was read, when the task had no
    /// filters then.
    run_slot: Option<Instant>,
}

/// One service instance for the daemon.
#[derive(Clone)]
pub struct ScheduleService {
    inner: Arc<Inner>,
}

const HELD_RECEIPT: &str =
    "Rein cannot read the saved launch receipt or schedule. It will check again automatically.";
const HELD_THREAD: &str = "The task's previous thread is unavailable. Check the daemon log and restore the missing thread.";
const HELD_INTERRUPTED: &str =
    "The launch was interrupted. Rein will check whether the prompt arrived before trying again.";

struct LaunchHold {
    notice_due: bool,
    retry_at: DateTime<Utc>,
    reason: &'static str,
}

struct Inner {
    journal: Arc<dyn Journal>,
    manager: Arc<ThreadManager>,
    clock: Arc<dyn Clock>,
    host: rein_protocol::HostId,
    tasks: AsyncMutex<HashMap<ScheduleTaskId, ScheduleTask>>,
    /// One lock per task, serialising every read-modify-write of its row
    /// (edits, rotation, deletion and run bookkeeping).
    task_locks: Mutex<HashMap<ScheduleTaskId, Arc<AsyncMutex<()>>>>,
    /// Tasks with a run that is being admitted or started, so a second
    /// trigger cannot start the same slot.
    in_flight: Mutex<HashSet<ScheduleTaskId>>,
    /// The thread each task's most recent *started* run used.
    ///
    /// This is kept apart from the newest history entry: a skip recorded after
    /// a started run commits still has to keep refusing the next delivery
    /// while that thread works.
    started_threads: AsyncMutex<HashMap<ScheduleTaskId, rein_protocol::ThreadId>>,
    /// Holds are also the small set the runner must recheck. The timestamp
    /// keeps a repeatedly failing launch off the hot path.
    held_launches: Mutex<HashMap<ScheduleTaskId, LaunchHold>>,
    resumed: Mutex<HashMap<ScheduleTaskId, (String, dispatch::Intent)>>,
    /// Runs whose journal write failed, waiting for their own retry deadline.
    ///
    /// A retry writes only the pending run; it never re-admits the slot.
    pending: Mutex<HashMap<ScheduleTaskId, PendingWrite>>,
    /// Consecutive failed recordings per task, for the retry backoff.
    retries: Mutex<HashMap<ScheduleTaskId, u32>>,
    admission_retry: Mutex<HashMap<ScheduleTaskId, DateTime<Utc>>>,
    events: broadcast::Sender<ScheduleEvent>,
    /// Every pending wake-up, by task: the thread it wakes and when (ADR-078).
    ///
    /// Kept beside `tasks` and updated from every change announcement, so a
    /// thread's record lock can read it without waiting on `tasks`.
    wakeups: Mutex<HashMap<ScheduleTaskId, (rein_protocol::ThreadId, DateTime<Utc>)>>,
    wake: Notify,
    closed: AtomicBool,
    runner: Mutex<Option<JoinHandle<()>>>,
    /// Scheduled runs started by the runner, so shutdown can stop them.
    runs: Mutex<JoinSet<()>>,
    /// The slot each runner-started run is starting, by task. The runner
    /// leaves that slot alone until the run records it.
    starting: Mutex<HashMap<ScheduleTaskId, DateTime<Utc>>>,
    /// Places for runs that are starting their thread right now.
    start_places: Arc<Semaphore>,
    /// Rolling delivery times per task, for the webhook rate limit, and per
    /// [`reads_key`] for a task with filters.
    deliveries: AsyncMutex<HashMap<String, VecDeque<Instant>>>,
    #[cfg(test)]
    test: TestControl,
}

/// Test-only switches around the journal commit.
#[cfg(test)]
#[derive(Default)]
struct TestControl {
    fail_commit: AtomicBool,
    fail_upsert: AtomicBool,
    /// A shorter [`START_PLACE_DEADLINE`], in milliseconds, when not zero.
    start_place_ms: std::sync::atomic::AtomicU64,
    /// A shorter [`SHUTDOWN_START_GRACE`], in milliseconds, when not zero.
    shutdown_grace_ms: std::sync::atomic::AtomicU64,
    /// Holds every start of a task on this harness until a permit is added,
    /// as a stuck checkout hook or a wedged harness would.
    stall_starts: Mutex<Option<(rein_protocol::HarnessKind, Arc<Semaphore>)>>,
}

impl ScheduleService {
    /// Opens the service and restores every stored task.
    ///
    /// `host` is the only host this daemon can start a thread on. Tasks naming
    /// another host are rejected at save time rather than failing at run time.
    pub async fn open(
        journal: Arc<dyn Journal>,
        manager: Arc<ThreadManager>,
        host: rein_protocol::HostId,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ScheduleServiceError> {
        let mut stored = journal.list_schedules().await?;
        let mut recovered = dispatch::recover(journal.as_ref(), &mut stored).await?;
        // The histories are read once: the upgrade check below needs the run a
        // task was disarmed by, and the overlap check needs the last thread that
        // actually ran, even when a later skip is the newest entry.
        let mut histories = HashMap::new();
        for task in &stored {
            histories.insert(
                task.task_id.clone(),
                journal.schedule_runs(&task.task_id, HISTORY_LIMIT).await?,
            );
        }
        // A once slot that is already spent must not stay armed, even if a
        // daemon stopped between admitting it and recording its run. A marker
        // written before the zone joined the slot identity names only the
        // local date and time; it is migrated in place so the upgrade cannot
        // arm a spent slot again.
        for task in &mut stored {
            if let Some(slot) = task.once_consumed_slot.clone()
                && !slot.contains('@')
                && task.schedule.legacy_once_slot().as_deref() == Some(slot.as_str())
                && let Some(identity) = task.schedule.once_slot(&task.timezone)
            {
                task.once_consumed_slot = Some(identity);
            }
            if recovered.held.contains(&task.task_id)
                || recovered.accepted.contains_key(&task.task_id)
                || recovered.retry.contains_key(&task.task_id)
            {
                continue;
            }
            if task.once_consumed_slot.is_some()
                && task.once_consumed_slot == task.schedule.once_slot(&task.timezone)
            {
                if task.next_run_at.is_some() {
                    tracing::warn!(task=%task.task_id,"a legacy Once slot may already have run and has no dispatch receipt. Leaving it spent");
                }
                task.next_run_at = None;
            }
            // A task an older daemon disarmed kept `enabled`, so it opened with
            // Pause offered for a task that could never run and kept holding its
            // thread's checkout. A webhook task has no clock slot by design and
            // a spent Once task already shows as spent: only a clock task that
            // lost its slot was disarmed.
            let spent_once =
                task.once_consumed && matches!(task.schedule, ScheduleSpec::Once { .. });
            let runs = histories.get(&task.task_id);
            if task.enabled
                && task.next_run_at.is_none()
                && !task.schedule.is_webhook()
                && !spent_once
                // Only a task whose last *clock* run is the disarm failure was
                // disarmed by an older daemon. A manual **Run now** after the
                // disarm is a newer history entry but never armed a slot, so it
                // does not hide the disarm. An enabled row whose stored slot
                // merely failed to decode never failed to run: pausing it would
                // drop the timestamp the person's task still owns and free its
                // checkout for no reason, so it is left exactly as stored.
                && runs.is_some_and(|runs| last_clock_run_disarmed(runs))
            {
                // Only the pause changes; every other stored field stays.
                task.enabled = false;
                if let Err(error) = journal.upsert_schedule(task).await {
                    tracing::warn!(
                        task = %task.task_id,
                        %error,
                        "could not save the pause of a task that has no next run"
                    );
                }
            }
        }
        // Older daemons still append history but never update the separate
        // overlap guard. A surviving Started row is always newer evidence.
        let mut started_threads = recovered.previous;
        for task in &stored {
            if let Some(thread_id) = histories
                .get(&task.task_id)
                .and_then(|runs| {
                    runs.iter()
                        .find(|run| run.outcome == ScheduleRunOutcome::Started)
                })
                .and_then(|run| run.thread_id.clone())
            {
                started_threads.insert(task.task_id.clone(), thread_id);
            }
        }
        let mut holds: HashMap<_, _> = recovered
            .held
            .into_iter()
            .map(|id| {
                (
                    id,
                    LaunchHold {
                        notice_due: false,
                        retry_at: clock.now(),
                        reason: HELD_RECEIPT,
                    },
                )
            })
            .collect();
        // A missing thread is no proof its work ended. A damaged row has
        // the manager's own live hold, which can clear after repair.
        for task in &stored {
            let id = &task.task_id;
            let previous = recovered
                .accepted
                .get(id)
                .and_then(|saved| saved.run.thread_id.as_ref())
                .or_else(|| started_threads.get(id));
            for target in task
                .thread_id
                .iter()
                .chain(previous.filter(|prior| task.thread_id.as_ref() != Some(*prior)))
            {
                if !manager.quarantined(target)
                    && !matches!(manager.lookup_thread(target).await, Ok(Some(_)))
                {
                    tracing::error!(task=%id,thread=%target,"scheduled thread is missing. Holding until repair");
                    holds.entry(id.clone()).or_insert(LaunchHold {
                        notice_due: false,
                        retry_at: clock.now(),
                        reason: HELD_THREAD,
                    });
                }
            }
        }
        // A held manual request is re-read from its saved intent once
        // all its threads are available.
        recovered.retry.retain(|id, _| !holds.contains_key(id));
        let mut wakeups = HashMap::new();
        let mut retries = HashMap::new();
        let mut admission_retry = HashMap::new();
        for task in &stored {
            if task.enabled
                && let Some((due, failures)) = task.once_retry
                && task.next_run_at == Some(due)
                && let Some(at) = task.once_retry_at
            {
                retries.insert(task.task_id.clone(), failures);
                admission_retry.insert(task.task_id.clone(), at);
            }
            note_wakeup(&mut wakeups, task);
        }
        let tasks = stored
            .into_iter()
            .map(|task| (task.task_id.clone(), task))
            .collect();
        let (events, _) = broadcast::channel(64);
        let service = Self {
            inner: Arc::new(Inner {
                held_launches: Mutex::new(holds),
                journal,
                manager,
                clock,
                host,
                tasks: AsyncMutex::new(tasks),
                task_locks: Mutex::new(HashMap::new()),
                in_flight: Mutex::new(recovered.retry.keys().cloned().collect()),
                resumed: Mutex::new(recovered.retry),
                started_threads: AsyncMutex::new(started_threads),
                pending: Mutex::new(HashMap::new()),
                retries: Mutex::new(retries),
                admission_retry: Mutex::new(admission_retry),
                events,
                wakeups: Mutex::new(wakeups),
                wake: Notify::new(),
                closed: AtomicBool::new(false),
                runner: Mutex::new(None),
                runs: Mutex::new(JoinSet::new()),
                starting: Mutex::new(HashMap::new()),
                start_places: Arc::new(Semaphore::new(MAX_STARTING_RUNS)),
                deliveries: AsyncMutex::new(HashMap::new()),
                #[cfg(test)]
                test: TestControl::default(),
            }),
        };
        for (id, accepted) in recovered.accepted {
            // The prompt and receipt have already committed. Only restore
            // the binding, previous thread, history and clock.
            let now = service.inner.clock.now().max(accepted.run.started_at);
            if let Err(error) = service
                .record(
                    &id,
                    &accepted.intent.task,
                    accepted.run,
                    accepted.intent.trigger,
                    now,
                    AfterRun::Advance,
                    Some(accepted.key),
                )
                .await
            {
                tracing::warn!(task=%id,%error,"scheduled launch is accepted but its history still needs saving");
            }
        }
        Ok(service)
    }

    /// Subscribes to task changes.
    ///
    /// Events carry a [`ScheduleTask`] whose secret webhook path is skipped in
    /// serialisation, so a view client can listen without learning it.
    pub fn subscribe(&self) -> broadcast::Receiver<ScheduleEvent> {
        self.inner.events.subscribe()
    }

    pub(crate) fn starting_run(&self) -> bool {
        !lock(&self.inner.in_flight).is_empty() || !lock(&self.inner.starting).is_empty()
    }

    /// Every task, oldest first.
    pub async fn list(&self) -> Vec<ScheduleTask> {
        let previous = self.inner.started_threads.lock().await.clone();
        let mut list: Vec<ScheduleTask> = self.inner.tasks.lock().await.values().cloned().collect();
        // Show the hold in the existing last-run row without making it
        // history or replacing the overlap guard of the last real run.
        for task in &mut list {
            if self.held(task, &previous) {
                let detail = lock(&self.inner.held_launches).get(&task.task_id).map_or(
                    "The task's thread needs repair. Check the damaged conversations on this computer and restart rein after repair.",
                    |hold| hold.reason,
                );
                self.inner.show_hold(task, detail);
            }
        }
        list.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.task_id.as_str().cmp(right.task_id.as_str()))
        });
        list
    }

    /// One task.
    pub async fn task(&self, task_id: &ScheduleTaskId) -> Option<ScheduleTask> {
        self.inner.tasks.lock().await.get(task_id).cloned()
    }

    /// A task's runs, newest first.
    pub async fn runs(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<Vec<ScheduleRun>, ScheduleServiceError> {
        if !self.inner.tasks.lock().await.contains_key(task_id) {
            return Err(ScheduleServiceError::NotFound(task_id.clone()));
        }
        Ok(self
            .inner
            .journal
            .schedule_runs(task_id, HISTORY_LIMIT)
            .await?)
    }

    /// A webhook task's secret path, for an admin request.
    pub async fn webhook_url(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<Option<String>, ScheduleServiceError> {
        let task = self
            .inner
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| ScheduleServiceError::NotFound(task_id.clone()))?;
        Ok(task.webhook_path)
    }

    /// Creates a task from the editor's fields.
    pub async fn create(&self, draft: ScheduleDraft) -> Result<ScheduleTask, ScheduleServiceError> {
        let now = self.inner.clock.now();
        let task_id = ScheduleTaskId::new_uuid_v7();
        let task = self.prepare(task_id, draft, now, None)?;
        self.inner.journal.upsert_schedule(&task).await?;
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task.clone()),
        });
        self.wake();
        Ok(task)
    }

    /// Replaces a task's editable fields.
    pub async fn update(
        &self,
        task_id: &ScheduleTaskId,
        draft: ScheduleDraft,
    ) -> Result<ScheduleTask, ScheduleServiceError> {
        self.update_seen(task_id, draft, None).await
    }

    pub(crate) async fn update_seen(
        &self,
        task_id: &ScheduleTaskId,
        draft: ScheduleDraft,
        expected: Option<DateTime<Utc>>,
    ) -> Result<ScheduleTask, ScheduleServiceError> {
        let _write = self.write_lock(task_id).await;
        let now = self.inner.clock.now();
        let existing = self
            .inner
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| ScheduleServiceError::NotFound(task_id.clone()))?;
        if expected.is_some_and(|seen| seen != existing.updated_at) {
            return Err(ScheduleServiceError::Conflict("This task changed while you were editing it. Review the latest settings and save again.".into()));
        }
        let mut task = self.prepare(task_id.clone(), draft, now, Some(&existing))?;
        task.updated_at = revision(existing.updated_at, now);

        self.inner.journal.upsert_schedule(&task).await?;
        self.reset_admission_wait(task_id);
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task.clone()),
        });
        self.wake();
        Ok(task)
    }

    /// Deletes a task and its run history.
    pub async fn delete(&self, task_id: &ScheduleTaskId) -> Result<(), ScheduleServiceError> {
        let _write = self.write_lock(task_id).await;
        if !self.inner.journal.delete_schedule(task_id).await? {
            return Err(ScheduleServiceError::NotFound(task_id.clone()));
        }
        self.inner.tasks.lock().await.remove(task_id);
        self.inner.started_threads.lock().await.remove(task_id);
        lock(&self.inner.pending).remove(task_id);
        lock(&self.inner.admission_retry).remove(task_id);
        lock(&self.inner.held_launches).remove(task_id);
        lock(&self.inner.retries).remove(task_id);
        // The rate window and the per-task lock go with the task (ADR-123).
        // A caller already waiting on this lock holds its own handle and then
        // finds the task gone, as it would have anyway.
        {
            let mut deliveries = self.inner.deliveries.lock().await;
            deliveries.remove(task_id.as_str());
            deliveries.remove(&reads_key(task_id));
        }
        lock(&self.inner.task_locks).remove(task_id);
        self.inner.announce(ScheduleEvent::Removed {
            task_id: task_id.clone(),
        });
        self.wake();
        Ok(())
    }

    /// Enables or disables a task.
    ///
    /// Enabling recomputes the next run from now. That is not a catch-up: a
    /// task paused for a week resumes on its next real slot instead of firing
    /// immediately for every missed slot (there is only ever one catch-up, and
    /// it belongs to daemon downtime). Disabling clears `next_run_at`, because
    /// a paused task has no next run.
    pub async fn set_enabled(
        &self,
        task_id: &ScheduleTaskId,
        enabled: bool,
    ) -> Result<ScheduleTask, ScheduleServiceError> {
        let _write = self.write_lock(task_id).await;
        let now = self.inner.clock.now();
        let mut task = self
            .inner
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| ScheduleServiceError::NotFound(task_id.clone()))?;
        task.enabled = enabled;
        task.once_retry_at = None;
        task.once_retry = task.once_retry.map(|(due, _)| (due, 0));
        task.updated_at = revision(task.updated_at, now);
        if enabled && !task.schedule.is_webhook() {
            if task.once_consumed && matches!(task.schedule, ScheduleSpec::Once { .. }) {
                return Err(ScheduleServiceError::Invalid(
                    "This once task has already run and cannot run again.".into(),
                ));
            }
            task.next_run_at = match task.once_retry {
                Some((due, _)) => Some(due),
                None => self.advance(&task, now)?,
            };
            if task.next_run_at.is_none() && matches!(task.schedule, ScheduleSpec::Once { .. }) {
                return Err(ScheduleServiceError::Invalid(
                    "This once task has already passed its date and cannot run again.".into(),
                ));
            }
        } else {
            task.next_run_at = None;
        }
        self.inner.journal.upsert_schedule(&task).await?;
        self.reset_admission_wait(task_id);
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task.clone()),
        });
        self.wake();
        Ok(task)
    }

    /// Replaces a webhook task's URL path, returning the task and its new path.
    ///
    /// The path is returned from this admin-only call rather than stored in the
    /// task body, which never carries it.
    pub async fn rotate_webhook(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<(ScheduleTask, Option<String>), ScheduleServiceError> {
        let _write = self.write_lock(task_id).await;
        let mut task = self
            .inner
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| ScheduleServiceError::NotFound(task_id.clone()))?;
        if !task.schedule.is_webhook() {
            return Err(ScheduleServiceError::Invalid(
                "Only a webhook task has a URL to rotate.".into(),
            ));
        }
        task.webhook_path = Some(new_webhook_path());
        task.webhook_path_set = true;
        task.updated_at = revision(task.updated_at, self.inner.clock.now());
        self.inner.journal.upsert_schedule(&task).await?;
        self.reset_admission_wait(task_id);
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task.clone()),
        });
        Ok((task.clone(), task.webhook_path))
    }

    /// Runs a task once, outside its schedule.
    ///
    /// A manual run is allowed while the task is paused: the person asked for
    /// this run, and it does not change the schedule or the enabled state.
    pub async fn run_now(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        let task = self
            .task(task_id)
            .await
            .ok_or_else(|| ScheduleServiceError::NotFound(task_id.clone()))?;
        if task.schedule.is_webhook() {
            return Err(ScheduleServiceError::Conflict(
                "A webhook task only runs when its URL is called.".into(),
            ));
        }
        // A run that continues its thread queues behind a turn that is still
        // running there, so asking for one now never collides with it (an
        // agent asking from inside that very turn included).
        if self.blocked_by(&task, Trigger::Manual).await.is_some() {
            return Err(ScheduleServiceError::Conflict(
                "The previous run is still working. Wait for it to finish.".into(),
            ));
        }
        match self.admit(task_id, Trigger::Manual, None).await {
            Ok((task, reservation)) => {
                let prompt = task.prompt.clone();
                self.execute(reservation, task, Trigger::Manual, prompt)
                    .await
            }
            Err(AdmissionError::NotFound) => Err(ScheduleServiceError::NotFound(task_id.clone())),
            Err(AdmissionError::Busy(_)) => Err(ScheduleServiceError::Conflict(
                "A run for this task is already starting.".into(),
            )),
            Err(AdmissionError::Held) => Err(ScheduleServiceError::Conflict(
                "This task is waiting for its launch receipt or previous thread to be verified. Check the daemon log.".into(),
            )),
            Err(AdmissionError::Storage) => Err(ScheduleServiceError::Internal(
                "Rein could not save this launch. Check available disk space and try again.".into(),
            )),
            Err(AdmissionError::Pending) => Err(ScheduleServiceError::Conflict(
                "The daemon is still saving the previous run. Try again in a moment.".into(),
            )),
            Err(AdmissionError::Disabled | AdmissionError::NotDue | AdmissionError::StaleSlot) => {
                Err(ScheduleServiceError::Conflict(
                    "This task cannot run right now.".into(),
                ))
            }
            // A manual run never validates the next clock slot, so this is
            // only reachable through a scheduled admission.
            Err(AdmissionError::Uncomputable(reason)) => {
                Err(ScheduleServiceError::Conflict(reason))
            }
        }
    }

    /// [`Self::run_now`] for a caller that can go away while the launch is being
    /// saved: dropped between taking the task's place and its reservation, it
    /// would leave the task marked as starting until the daemon restarts.
    pub(crate) async fn run_now_to_its_end(
        &self,
        task_id: ScheduleTaskId,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        let service = self.clone();
        let run = crate::server::checked_task(crate::server::current_permission(), async move {
            service.run_now(&task_id).await
        });
        tokio::spawn(run).await.unwrap_or_else(|error| {
            Err(ScheduleServiceError::Internal(format!(
                "the run ended early: {error}"
            )))
        })
    }

    /// The first half of a webhook delivery.
    ///
    /// This checks the secret path and takes a rate-limit slot before the
    /// caller reads the body, parses the query or copies headers. A wrong path
    /// therefore costs the daemon nothing but a hash comparison.
    pub async fn begin_webhook(&self, secret: &str) -> WebhookStart {
        let task = {
            let tasks = self.inner.tasks.lock().await;
            tasks
                .values()
                .find(|task| {
                    task.schedule.is_webhook()
                        && task.enabled
                        && task
                            .webhook_path
                            .as_deref()
                            .and_then(|path| path.strip_prefix(WEBHOOK_PREFIX))
                            .is_some_and(|stored| constant_time_eq(stored, secret))
                })
                .cloned()
        };
        let Some(task) = task else {
            return WebhookStart::NotFound;
        };
        if placeholder_count(&task.prompt) > rein_protocol::MAX_WEBHOOK_PLACEHOLDERS {
            return WebhookStart::Rejected(
                "The prompt has too many placeholders; edit the task.".into(),
            );
        }
        // With filters, the run slot is taken once a delivery matches.
        let run_slot = if filters(&task).is_empty() {
            let Some(slot) = self.take_delivery_slot(&task.task_id).await else {
                return WebhookStart::RateLimited;
            };
            Some(slot)
        } else if self.take_read_slot(&task.task_id).await.is_some() {
            None
        } else {
            return WebhookStart::RateLimited;
        };
        WebhookStart::Start(Box::new(WebhookAdmission {
            task_id: task.task_id,
            path: task.webhook_path,
            run_slot,
        }))
    }

    /// Checks a delivery against the task's filters, reserves the task and
    /// starts the run on its own task.
    ///
    /// The HTTP answer does not wait for a harness. The reservation is held
    /// until the run is recorded, so a second delivery that arrives meanwhile
    /// is skipped with a reason. A delivery that does not match never holds
    /// it, and leaves no entry in the history, where it would push out the
    /// real runs: the task counts it instead (ADR-268).
    ///
    /// The task may have been edited, or its URL replaced, while the body was
    /// read. The task as it is now decides, under the lock an edit takes and
    /// before anything is counted for it: a run slot, or a skip.
    pub async fn deliver_webhook(
        &self,
        admission: WebhookAdmission,
        request: WebhookRequest,
    ) -> WebhookOutcome {
        let WebhookAdmission {
            task_id,
            path,
            run_slot,
        } = admission;
        let admitted = {
            let _write = self.write_lock(&task_id).await;
            let current = self.inner.tasks.lock().await.get(&task_id).cloned();
            let Some(task) = current.filter(|task| {
                task.schedule.is_webhook() && task.enabled && task.webhook_path == path
            }) else {
                return WebhookOutcome::NotFound;
            };
            if let Some(path) = webhook::failed_filter(filters(&task), &request) {
                if let Some(slot) = run_slot {
                    self.return_delivery_slot(&task_id, slot).await;
                }
                self.note_filtered(&task_id, path).await;
                return WebhookOutcome::Filtered;
            }
            if run_slot.is_none() && self.take_delivery_slot(&task_id).await.is_none() {
                return WebhookOutcome::RateLimited;
            }
            let prompt = match render_prompt(&task.prompt, &request) {
                Ok(prompt) => prompt,
                Err(message) => return WebhookOutcome::Rejected(message),
            };
            let result = self
                .admit_locked(task, Trigger::Webhook, None, Some(prompt.clone()))
                .await;
            if matches!(result, Err(AdmissionError::Held)) {
                // Only append history. Writing the task could overwrite the
                // very receipt or timing data that needs repair.
                let mut skip = ScheduleRun {
                    run_id: 0,
                    task_id: task_id.clone(),
                    scheduled_for: None,
                    started_at: self.inner.clock.now(),
                    thread_id: None,
                    outcome: ScheduleRunOutcome::Skipped,
                    detail: Some("Webhook skipped while the task is held for recovery.".into()),
                };
                if let Err(error) = self
                    .inner
                    .journal
                    .append_schedule_run(&mut skip, HISTORY_LIMIT)
                    .await
                {
                    tracing::warn!(%task_id, %error, "could not save a skipped webhook");
                }
                return WebhookOutcome::Held;
            }
            result.map(|(task, reservation)| (task, reservation, prompt))
        };
        let (task, reservation, prompt) = match admitted {
            Ok(admitted) => admitted,
            Err(AdmissionError::Busy(blocked)) => {
                self.record_skip(&task_id, None, blocked, Trigger::Webhook)
                    .await;
                return WebhookOutcome::Skipped;
            }
            // The previous run is still waiting for its journal write. Do not
            // queue another delivery behind it.
            Err(AdmissionError::Pending) => return WebhookOutcome::Skipped,
            Err(AdmissionError::Storage) => return WebhookOutcome::Unavailable,
            Err(_) => return WebhookOutcome::NotFound,
        };
        let service = self.clone();
        tokio::spawn(async move {
            if let Err(error) = service
                .execute(reservation, task, Trigger::Webhook, prompt)
                .await
            {
                tracing::warn!(error = %error, "webhook run failed to start");
            }
        });
        WebhookOutcome::Accepted
    }

    /// Runs every task whose next run is due, once each.
    ///
    /// The runner loop calls this; tests call it with a clock they control.
    pub async fn run_due(&self) {
        let now = self.inner.clock.now();
        // A retry belongs to an earlier run that already started; write it
        // before anything else can be admitted.
        self.flush_pending(now).await;
        let due: Vec<_> = lock(&self.inner.held_launches)
            .iter()
            .filter(|(_, hold)| hold.retry_at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if let Err(error) = self.recheck_held(&id, now).await {
                tracing::warn!(task=%id, %error, "could not verify a held launch");
            }
        }
        // Drop can mark a launch interrupted while the task map is
        // locked. Publish on the runner wake, under the usual edit lock.
        let notices: Vec<_> = lock(&self.inner.held_launches)
            .iter()
            .filter(|(_, hold)| hold.notice_due)
            .map(|(id, _)| id.clone())
            .collect();
        for id in notices {
            let _write = self.write_lock(&id).await;
            if let Some(task) = self.task(&id).await {
                self.inner.announce(ScheduleEvent::Upserted {
                    task: Box::new(task),
                });
            }
        }
        // A manual or webhook dispatch owns a distinct request, independent
        // of any clock slot. Resume only the stored, unaccepted request.
        let resumed = std::mem::take(&mut *lock(&self.inner.resumed));
        for (id, (launch, intent)) in resumed {
            let write = self.write_lock(&id).await;
            let Some(task) = self.task(&id).await else {
                lock(&self.inner.in_flight).remove(&id);
                continue;
            };
            if (!task.enabled && intent.trigger != Trigger::Manual)
                || task.updated_at != intent.task.updated_at
            {
                if let Err(error) = self.cancel_launch(task, &launch).await {
                    tracing::warn!(task=%id,%error,"could not return a cancelled launch");
                }
                lock(&self.inner.in_flight).remove(&id);
                continue;
            }
            drop(write);
            if self.held(&task, &*self.inner.started_threads.lock().await) {
                lock(&self.inner.resumed).insert(id, (launch, intent));
                continue;
            }
            let reservation = Reservation {
                inner: self.inner.clone(),
                task_id: id.clone(),
                launch,
                once_spent: None,
                finished: false,
            };
            let Ok(place) = self.inner.start_places.clone().acquire_owned().await else {
                break;
            };
            let prompt = intent.delivery.unwrap_or_else(|| task.prompt.clone());
            let service = self.clone();
            lock(&self.inner.runs).spawn(async move {
                if let Err(error) = service
                    .execute_in(reservation, task, intent.trigger, prompt, Some(place))
                    .await
                {
                    tracing::warn!(task=%id,%error,"could not resume a scheduled dispatch");
                }
                service.wake();
            });
        }
        let admission_retry = lock(&self.inner.admission_retry).clone();
        let due: Vec<(ScheduleTaskId, DateTime<Utc>)> = {
            let tasks = self.inner.tasks.lock().await;
            tasks
                .values()
                .filter(|task| {
                    task.enabled
                        && !task.schedule.is_webhook()
                        && task.next_run_at.is_some_and(|at| at <= now)
                        && admission_retry.get(&task.task_id).is_none_or(|deadline|*deadline<=now)
                        // A slot whose run is still starting is that run's to record.
                        && !self.is_starting(task)
                })
                .filter_map(|task| task.next_run_at.map(|at| (task.task_id.clone(), at)))
                .collect()
        };
        // Finished runs leave the set as they go.
        {
            let mut runs = lock(&self.inner.runs);
            while runs.try_join_next().is_some() {}
        }
        for (task_id, slot) in due {
            if self.inner.closed.load(Ordering::SeqCst) {
                break;
            }
            // A place to start in is taken before admission: admission spends
            // a once slot, so a run must never be admitted and then wait. When
            // every place is taken this waits for one, at most until a stuck
            // start's place deadline; shutdown closes the places and ends the
            // wait with nothing spent.
            let Ok(place) = Arc::clone(&self.inner.start_places).acquire_owned().await else {
                break;
            };
            // Admission stays one at a time: it reserves the slot under the
            // task's lock. The start itself runs on its own task.
            match self.admit(&task_id, Trigger::Scheduled, Some(slot)).await {
                Ok((task, reservation)) => {
                    let service = self.clone();
                    lock(&self.inner.runs).spawn(async move {
                        service.run_admitted(reservation, task, slot, place).await;
                    });
                }
                Err(AdmissionError::Busy(blocked)) => {
                    self.record_skip(&task_id, Some(slot), blocked, Trigger::Scheduled)
                        .await;
                }
                // The schedule cannot name the slot after this one: disarm it
                // and record why, so no thread is started for a task that
                // could never record its run.
                Err(AdmissionError::Uncomputable(reason)) => {
                    self.record_uncomputable(&task_id, slot, reason).await;
                }
                // A pause, an edit, another runner or a pending journal write
                // already owns this slot. Nothing is dispatched.
                Err(_) => {}
            }
        }
    }

    pub(crate) async fn held_by_thread(&self) -> HashMap<rein_protocol::ThreadId, u32> {
        let previous = self.inner.started_threads.lock().await.clone();
        let mut counts = HashMap::new();
        for task in self
            .inner
            .tasks
            .lock()
            .await
            .values()
            .filter(|task| task.enabled)
        {
            let prior = previous
                .get(&task.task_id)
                .filter(|id| Some(*id) != task.thread_id.as_ref());
            for id in task.thread_id.iter().chain(prior) {
                if self.inner.manager.quarantined(id) {
                    *counts.entry(id.clone()).or_insert(0) += 1;
                }
            }
        }
        counts
    }

    /// Whether a run is starting that decides about the armed slot: the slot's
    /// own, or one by hand while a returned slot waits for its retry.
    fn is_starting(&self, task: &ScheduleTask) -> bool {
        let slot = lock(&self.inner.starting).get(&task.task_id).copied();
        let any = lock(&self.inner.in_flight).contains(&task.task_id);
        (slot.is_some() && slot == task.next_run_at) || (any && task.once_retry.is_some())
    }

    /// Takes back a place that no reservation holds yet. The runner can have
    /// passed over a returned slot meanwhile, so it looks again.
    fn let_go(&self, task_id: &ScheduleTaskId, trigger: Trigger) {
        lock(&self.inner.in_flight).remove(task_id);
        if trigger == Trigger::Manual {
            self.inner.wake.notify_one();
        }
    }

    fn held(
        &self,
        task: &ScheduleTask,
        previous: &HashMap<ScheduleTaskId, rein_protocol::ThreadId>,
    ) -> bool {
        lock(&self.inner.held_launches).contains_key(&task.task_id)
            || task
                .thread_id
                .iter()
                .chain(previous.get(&task.task_id))
                .any(|id| self.inner.manager.quarantined(id))
    }

    /// Reuse crash recovery for this key only. No second attempt can
    /// race an accepting append or an edit while the task is held.
    async fn recheck_held(
        &self,
        id: &ScheduleTaskId,
        now: DateTime<Utc>,
    ) -> Result<(), ScheduleServiceError> {
        let _write = self.write_lock(id).await;
        {
            let mut held = lock(&self.inner.held_launches);
            let Some(hold) = held.get_mut(id).filter(|hold| hold.retry_at <= now) else {
                return Ok(());
            };
            hold.retry_at = now + backoff_for(1);
        }
        if lock(&self.inner.in_flight).contains(id) || lock(&self.inner.pending).contains_key(id) {
            return Ok(());
        }
        if !self.inner.tasks.lock().await.contains_key(id) {
            lock(&self.inner.held_launches).remove(id);
            return Ok(());
        }
        let journal = self.inner.journal.as_ref();
        let Some(mut task) = journal.schedule(id).await? else {
            return Ok(());
        };
        let mut recovered = dispatch::recover(journal, std::slice::from_mut(&mut task)).await?;
        if recovered.held.contains(id) {
            if let Some(hold) = lock(&self.inner.held_launches).get_mut(id) {
                hold.notice_due |= hold.reason != HELD_RECEIPT;
                hold.reason = HELD_RECEIPT;
            }
            return Ok(());
        }
        let previous = journal
            .schedule_runs(id, HISTORY_LIMIT)
            .await?
            .into_iter()
            .find(|run| run.outcome == ScheduleRunOutcome::Started)
            .and_then(|run| run.thread_id)
            .or_else(|| recovered.previous.remove(id));
        let accepted = recovered.accepted.remove(id);
        let latest = accepted
            .as_ref()
            .and_then(|saved| saved.run.thread_id.as_ref())
            .or(previous.as_ref());
        for target in task.thread_id.iter().chain(latest) {
            if !matches!(self.inner.manager.lookup_thread(target).await, Ok(Some(_))) {
                if let Some(hold) = lock(&self.inner.held_launches).get_mut(id) {
                    hold.notice_due |= hold.reason != HELD_THREAD;
                    hold.reason = HELD_THREAD;
                }
                return Ok(());
            }
        }
        if let Some(previous) = previous {
            self.inner
                .started_threads
                .lock()
                .await
                .insert(id.clone(), previous);
        }
        self.inner
            .tasks
            .lock()
            .await
            .insert(id.clone(), task.clone());
        if let Some(intent) = recovered.retry.remove(id) {
            lock(&self.inner.in_flight).insert(id.clone());
            lock(&self.inner.resumed).insert(id.clone(), intent);
        }
        lock(&self.inner.held_launches).remove(id);
        if let Some(saved) = accepted {
            self.record_locked(
                id,
                &saved.intent.task,
                saved.run,
                saved.intent.trigger,
                now.max(saved.intent.started_at),
                AfterRun::Advance,
                Some(saved.key),
            )
            .await?;
        } else {
            self.inner.announce(ScheduleEvent::Upserted {
                task: Box::new(task),
            });
        }
        Ok(())
    }

    /// The next instant any enabled task is due, if there is one.
    ///
    /// A task whose run is waiting for a journal write is left out of the
    /// scheduled set: the runner wakes on that write's own deadline instead of
    /// treating a past slot it cannot admit as due right now.
    pub async fn next_due(&self) -> Option<DateTime<Utc>> {
        let (pending_deadline, pending_ids) = {
            let pending = lock(&self.inner.pending);
            (
                pending.values().map(|pending| pending.due_at).min(),
                pending.keys().cloned().collect::<HashSet<_>>(),
            )
        };
        let admission_retry = lock(&self.inner.admission_retry).clone();
        let previous = self.inner.started_threads.lock().await.clone();
        let scheduled = self
            .inner
            .tasks
            .lock()
            .await
            .values()
            .filter(|task| task.enabled && !task.schedule.is_webhook())
            .filter(|task| !pending_ids.contains(&task.task_id) && !self.held(task, &previous))
            // A slot whose run is still starting is not due again; the run
            // wakes the runner when it records.
            .filter(|task| !self.is_starting(task))
            .filter_map(|task| task.next_run_at.map(|at|admission_retry.get(&task.task_id).copied().unwrap_or(at).max(at)))
            .min();
        scheduled.into_iter().chain(pending_deadline).min()
    }

    /// Starts the timer.
    pub fn start(&self) {
        let mut slot = lock(&self.inner.runner);
        if slot.is_some() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let handle = tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                if inner.closed.load(Ordering::Relaxed) {
                    break;
                }
                let service = ScheduleService {
                    inner: Arc::clone(&inner),
                };
                service.run_due().await;
                let now = inner.clock.now();
                let next = service.next_due().await;
                let recheck = lock(&inner.held_launches)
                    .values()
                    .map(|hold| hold.retry_at)
                    .min();
                let wait = runner_wait(now, next.into_iter().chain(recheck).min());
                tokio::select! {
                    _ = inner.wake.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        });
        *slot = Some(handle);
    }

    /// Stops the timer and the scheduled runs it started.
    ///
    /// Nothing new is admitted once this begins: the start places close, so a
    /// runner waiting for one stops with nothing spent. A run that was admitted
    /// but had not begun starting its thread gives its slot back. A run already
    /// starting gets a short grace to finish and record itself, so a restart
    /// does not start its slot a second time; only one still going after that
    /// is cancelled.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.start_places.close();
        self.inner.wake.notify_one();
        let grace = self.shutdown_grace();
        let handle = lock(&self.inner.runner).take();
        if let Some(mut handle) = handle {
            // The runner stops at its next check; it is cancelled only if it
            // is stuck inside a journal write past the grace.
            if tokio::time::timeout(grace, &mut handle).await.is_err() {
                handle.abort();
                let _ = handle.await;
            }
        }
        let mut runs = std::mem::take(&mut *lock(&self.inner.runs));
        let drained =
            tokio::time::timeout(grace, async { while runs.join_next().await.is_some() {} }).await;
        if drained.is_err() {
            runs.shutdown().await;
        }
    }

    fn shutdown_grace(&self) -> Duration {
        #[cfg(test)]
        {
            let ms = self.inner.test.shutdown_grace_ms.load(Ordering::SeqCst);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        SHUTDOWN_START_GRACE
    }

    /// Starts one admitted clock run, holding the start place admission took.
    ///
    /// The task is read again first. One deleted, paused or shut down since
    /// admission starts nothing, and a once slot its admission spent is given
    /// back: a run that never started must not use up the slot.
    async fn run_admitted(
        &self,
        mut reservation: Reservation,
        task: ScheduleTask,
        slot: DateTime<Utc>,
        place: OwnedSemaphorePermit,
    ) {
        let task_id = task.task_id.clone();
        let current = self.inner.tasks.lock().await.get(&task_id).cloned();
        let launch = !self.inner.closed.load(Ordering::SeqCst)
            && current
                .is_some_and(|current| current.enabled && current.updated_at == task.updated_at);
        if !launch {
            drop(place);
            self.give_back_unstarted(&reservation).await;
            reservation.finished = true;
            tracing::info!(task = %task_id, %slot, "a scheduled run was stopped before it started");
            return;
        }
        let prompt = task.prompt.clone();
        if let Err(error) = self
            .execute_in(reservation, task, Trigger::Scheduled, prompt, Some(place))
            .await
        {
            tracing::warn!(task = %task_id, error = %error, "scheduled run failed to start");
        }
    }

    /// Undoes what admission spent for a run that never started: the once
    /// slot marker goes back to what it was, in memory and in the journal.
    /// A task deleted meanwhile has nothing to give back.
    async fn give_back_unstarted(&self, reservation: &Reservation) {
        let Some(spent) = reservation.once_spent.as_ref() else {
            return;
        };
        let task_id = &reservation.task_id;
        let _write = self.write_lock(task_id).await;
        let Some(mut task) = self.inner.tasks.lock().await.get(task_id).cloned() else {
            return;
        };
        if task.once_consumed_slot.as_deref() != Some(spent.slot.as_str()) {
            return;
        }
        task.once_consumed_slot = spent.previous_slot.clone();
        task.once_consumed = spent.previous_consumed;
        if let Some(due) = spent.original_due {
            task.once_retry.get_or_insert((due, 0));
        }
        if task.enabled && task.next_run_at.is_none() {
            task.next_run_at = spent.original_due;
        }
        self.inner
            .tasks
            .lock()
            .await
            .insert(task_id.clone(), task.clone());
        if let Err(error) = self.inner.journal.upsert_schedule(&task).await {
            tracing::warn!(task = %task_id, %error, "could not give back an unstarted once slot");
        }
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task),
        });
    }

    /// Creates a task whose runs continue `thread_id` from the first run on
    /// (ADR-078).
    ///
    /// This is how an agent schedules work into its own thread: a one-shot
    /// wake-up, or a recurring task that reports back to the conversation that
    /// asked for it. The destination must keep one thread.
    pub async fn create_for_thread(
        &self,
        draft: ScheduleDraft,
        thread_id: rein_protocol::ThreadId,
    ) -> Result<ScheduleTask, ScheduleServiceError> {
        if draft.destination == ScheduleDestination::NewThread {
            return Err(ScheduleServiceError::Invalid(
                "A task bound to a thread must continue that thread.".into(),
            ));
        }
        let now = self.inner.clock.now();
        let task_id = ScheduleTaskId::new_uuid_v7();
        let mut task = self.prepare(task_id, draft, now, None)?;
        task.thread_id = Some(thread_id);
        self.inner.journal.upsert_schedule(&task).await?;
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task.clone()),
        });
        self.wake();
        Ok(task)
    }

    /// A thread's pending wake-ups, earliest first (ADR-078).
    pub fn wakeups_for(
        &self,
        thread_id: &rein_protocol::ThreadId,
    ) -> Vec<(DateTime<Utc>, ScheduleTaskId)> {
        let mut wakeups: Vec<(DateTime<Utc>, ScheduleTaskId)> = lock(&self.inner.wakeups)
            .iter()
            .filter(|(_, (thread, _))| thread == thread_id)
            .map(|(task_id, (_, at))| (*at, task_id.clone()))
            .collect();
        wakeups.sort();
        wakeups
    }

    /// Threads an enabled task continues, so worktree cleanup can keep them.
    pub async fn kept_threads(&self) -> HashSet<rein_protocol::ThreadId> {
        self.inner
            .tasks
            .lock()
            .await
            .values()
            .filter(|task| task.enabled)
            .filter_map(|task| task.thread_id.clone())
            .collect()
    }

    /// Records one delivery against the rolling limit, or refuses it.
    async fn take_delivery_slot(&self, task_id: &ScheduleTaskId) -> Option<Instant> {
        self.take_slot(
            task_id.as_str().to_owned(),
            WEBHOOK_RATE_LIMIT_PER_MINUTE as usize,
        )
        .await
    }

    /// Gives back a run slot that turned out to start nothing.
    async fn return_delivery_slot(&self, task_id: &ScheduleTaskId, slot: Instant) {
        let mut deliveries = self.inner.deliveries.lock().await;
        if let Some(entries) = deliveries.get_mut(task_id.as_str())
            && let Some(at) = entries.iter().position(|taken| *taken == slot)
        {
            entries.remove(at);
        }
    }

    /// Records one delivery whose body is read to check the task's filters,
    /// or refuses it.
    async fn take_read_slot(&self, task_id: &ScheduleTaskId) -> Option<Instant> {
        self.take_slot(reads_key(task_id), WEBHOOK_READS_PER_MINUTE)
            .await
    }

    async fn take_slot(&self, key: String, limit: usize) -> Option<Instant> {
        let now = Instant::now();
        // `None` within a minute of boot on Windows, whose clock starts there:
        // no delivery can be older than that.
        let cutoff = now.checked_sub(Duration::from_secs(60));
        let mut deliveries = self.inner.deliveries.lock().await;
        let entries = deliveries.entry(key).or_default();
        while entries
            .front()
            .is_some_and(|at| cutoff.is_some_and(|cutoff| *at < cutoff))
        {
            entries.pop_front();
        }
        if entries.len() >= limit {
            return None;
        }
        entries.push_back(now);
        Some(now)
    }

    /// Counts a delivery the task's filters ignored, and which one did.
    ///
    /// Only in memory, and announced with the task's next change: whoever
    /// holds the URL decides how often this runs. The caller holds the task's
    /// write lock, so no save from an older read loses the count.
    async fn note_filtered(&self, task_id: &ScheduleTaskId, path: String) {
        let now = self.inner.clock.now();
        let mut tasks = self.inner.tasks.lock().await;
        if let Some(task) = tasks.get_mut(task_id) {
            let count = task.webhook_filtered.as_ref().map_or(0, |seen| seen.count);
            task.webhook_filtered = Some(WebhookFiltered {
                count: count.saturating_add(1),
                last_at: now,
                path,
            });
        }
    }

    fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Takes the per-task write lock.
    async fn write_lock(&self, task_id: &ScheduleTaskId) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = lock(&self.inner.task_locks);
            Arc::clone(
                locks
                    .entry(task_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    fn reset_admission_wait(&self, id: &ScheduleTaskId) {
        lock(&self.inner.admission_retry).remove(id);
        lock(&self.inner.retries).remove(id);
    }

    fn defer_admission(&self, id: &ScheduleTaskId) {
        let failures = {
            let mut retries = lock(&self.inner.retries);
            let count = retries.entry(id.clone()).or_default();
            *count = count.saturating_add(1);
            *count
        };
        // The clock slot (and hence its dispatch key) stays unchanged.
        lock(&self.inner.admission_retry)
            .insert(id.clone(), self.inner.clock.now() + backoff_for(failures));
    }

    /// Atomically rechecks eligibility and reserves a task for one trigger.
    async fn admit(
        &self,
        task_id: &ScheduleTaskId,
        trigger: Trigger,
        slot: Option<DateTime<Utc>>,
    ) -> Result<(ScheduleTask, Reservation), AdmissionError> {
        let _write = self.write_lock(task_id).await;
        let task = self
            .inner
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or(AdmissionError::NotFound)?;
        self.admit_locked(task, trigger, slot, None).await
    }

    /// [`Self::admit`] for `task` as read under its write lock, which the
    /// caller still holds.
    async fn admit_locked(
        &self,
        task: ScheduleTask,
        trigger: Trigger,
        slot: Option<DateTime<Utc>>,
        delivery: Option<String>,
    ) -> Result<(ScheduleTask, Reservation), AdmissionError> {
        let task_id = &task.task_id.clone();
        // A run that started but could not be written owns the task until its
        // retry lands; nothing new is admitted behind it.
        if lock(&self.inner.pending).contains_key(task_id) {
            return Err(AdmissionError::Pending);
        }
        match trigger {
            // The clock and a webhook need an enabled task. A manual run is
            // the person asking directly, so it works on a paused task too.
            Trigger::Scheduled | Trigger::Webhook => {
                if !task.enabled {
                    return Err(AdmissionError::Disabled);
                }
            }
            Trigger::Manual => {}
        }
        match trigger {
            Trigger::Scheduled => {
                let expected = slot.ok_or(AdmissionError::NotDue)?;
                // The slot must still be the task's current one. A pause, an
                // edit or another runner may have moved it since the runner
                // collected its due list.
                if task.next_run_at != Some(expected) {
                    return Err(AdmissionError::StaleSlot);
                }
                if expected > self.inner.clock.now() {
                    return Err(AdmissionError::NotDue);
                }
                // The slot after this one has to be known before a thread is
                // started. Otherwise the run could never be recorded, its
                // backoff would leave the old slot armed, and every backoff
                // would start another thread.
                if !matches!(task.schedule, ScheduleSpec::Once { .. })
                    && let Err(error) = self.advance(&task, self.inner.clock.now().max(expected))
                {
                    return Err(AdmissionError::Uncomputable(error.to_string()));
                }
            }
            Trigger::Webhook => {
                if !task.schedule.is_webhook() {
                    return Err(AdmissionError::NotFound);
                }
            }
            Trigger::Manual if task.schedule.is_webhook() => return Err(AdmissionError::StaleSlot),
            Trigger::Manual => {}
        }
        // A skip would spend a one-shot wake. Leave the original slot
        // armed while the target or a prior run cannot be inspected.
        {
            let previous = self.inner.started_threads.lock().await;
            // Reservation::drop publishes an interruption under this
            // lock. Admission must see either its reservation or its hold.
            let mut in_flight = lock(&self.inner.in_flight);
            if self.held(&task, &previous) {
                return Err(AdmissionError::Held);
            }
            if !in_flight.insert(task_id.clone()) {
                // A manual start can still spend this retry. A busy skip
                // would lose the slot if the manual prompt is refused.
                if trigger == Trigger::Scheduled
                    && (task.once_retry.is_some()
                        || lock(&self.inner.starting).get(task_id) == slot.as_ref())
                {
                    return Err(AdmissionError::StaleSlot);
                }
                return Err(AdmissionError::Busy(Blocked {
                    thread_id: None,
                    reason: ALREADY_STARTING,
                }));
            }
        }
        // A previous run's thread may still be working even though this task
        // has no run in flight. Check it under the same admission so a webhook
        // answer can say "skipped" instead of "accepted".
        if let Some(blocked) = self.blocked_by(&task, trigger).await {
            self.let_go(task_id, trigger);
            return Err(AdmissionError::Busy(blocked));
        }
        let started_at = self.inner.clock.now();
        let intent = dispatch::Intent {
            task: task.clone(),
            trigger,
            started_at,
            next: slot
                .filter(|_| {
                    trigger == Trigger::Scheduled
                        && !matches!(task.schedule, ScheduleSpec::Once { .. })
                })
                .and_then(|slot| self.advance(&task, started_at.max(slot)).ok().flatten()),
            delivery,
        };
        let launch = intent.key();
        let mut task = task;
        // A once slot is consumed when it is admitted, not when its run is
        // recorded: a journal failure, a pause or a restart between admission
        // and the write must not make the same slot run twice. The marker is
        // the slot's identity, so an edit to a different date, time or zone
        // arms a new slot and the repeated fall-back hour is still one slot.
        // A wake-up run by hand spends its one slot too: it already woke the
        // thread, and its clock run must not wake it a second time.
        // A returned slot waits for the manual run's receipt instead.
        // Refusing the prompt must leave the original deadline intact.
        let manual_wakeup = trigger == Trigger::Manual
            && is_wakeup(&task)
            && (task.once_retry.is_none() || task.once_consumed);
        let mut once_spent = None;
        if (matches!(trigger, Trigger::Scheduled) || manual_wakeup)
            && let Some(slot_id) = task.schedule.once_slot(&task.timezone)
        {
            if task.once_consumed_slot.as_deref() == Some(slot_id.as_str()) {
                // A restart between admission and the run's own write leaves
                // the spent marker with the old slot still armed. Clear it so
                // it can never be dispatched again.
                task.next_run_at = None;
                self.inner
                    .tasks
                    .lock()
                    .await
                    .insert(task_id.clone(), task.clone());
                if let Err(error) = self.inner.journal.upsert_schedule(&task).await {
                    tracing::warn!(task = %task_id, %error, "could not clear a spent once slot");
                }
                // The wake-up snapshot must drop it too, or its thread keeps
                // waiting on a slot that will never run.
                self.inner.announce(ScheduleEvent::Upserted {
                    task: Box::new(task.clone()),
                });
                self.let_go(task_id, trigger);
                return Err(AdmissionError::StaleSlot);
            }
            task.once_retry_at = None;
            let previous_slot = task.once_consumed_slot.replace(slot_id.clone());
            let previous_consumed = std::mem::replace(&mut task.once_consumed, true);
            if manual_wakeup {
                task.next_run_at = None;
            }
            once_spent = Some(OnceSpend {
                slot: slot_id,
                previous_slot,
                previous_consumed,
                original_due: intent.task.next_run_at,
            });
        }
        if let Err(error) = self.persist_intent(&task, &intent, &launch).await {
            self.let_go(task_id, trigger);
            tracing::warn!(%task_id,%error,"could not persist the dispatch intent");
            if matches!(trigger, Trigger::Scheduled) {
                self.defer_admission(task_id);
            }
            return Err(AdmissionError::Storage);
        }
        // Run now leaves the clock's retry deadline alone unless it
        // spends the slot itself (a wake-up on an existing thread).
        if trigger != Trigger::Manual || once_spent.is_some() {
            lock(&self.inner.admission_retry).remove(task_id);
        }
        if once_spent.is_some() {
            self.inner
                .tasks
                .lock()
                .await
                .insert(task_id.clone(), task.clone());
        }
        if trigger == Trigger::Scheduled
            && let Some(slot) = slot
        {
            lock(&self.inner.starting).insert(task_id.clone(), slot);
        }
        Ok((
            task,
            Reservation {
                inner: Arc::clone(&self.inner),
                task_id: task_id.clone(),
                once_spent,
                finished: false,
                launch,
            },
        ))
    }

    /// Starts or continues the right thread for one run, then records it.
    async fn execute(
        &self,
        reservation: Reservation,
        task: ScheduleTask,
        trigger: Trigger,
        prompt: String,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        self.execute_in(reservation, task, trigger, prompt, None)
            .await
    }

    /// [`Self::execute`] for a run that holds one of the
    /// [`MAX_STARTING_RUNS`] start places while it starts.
    async fn execute_in(
        &self,
        mut reservation: Reservation,
        task: ScheduleTask,
        trigger: Trigger,
        prompt: String,
        place: Option<OwnedSemaphorePermit>,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        let result = self
            .execute_reserved(&reservation, task, trigger, prompt, place)
            .await;
        reservation.finished = true;
        result
    }

    async fn execute_reserved(
        &self,
        reservation: &Reservation,
        task: ScheduleTask,
        trigger: Trigger,
        prompt: String,
        place: Option<OwnedSemaphorePermit>,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        let started_at = self.inner.clock.now();
        let scheduled_for = match trigger {
            Trigger::Scheduled => task.next_run_at,
            Trigger::Manual | Trigger::Webhook => None,
        };
        if let Some(blocked) = self.blocked_by(&task, trigger).await {
            let run = ScheduleRun {
                run_id: 0,
                task_id: task.task_id.clone(),
                scheduled_for,
                started_at,
                thread_id: blocked.thread_id,
                outcome: ScheduleRunOutcome::Skipped,
                detail: Some(blocked.reason.into()),
            };
            return self
                .record(
                    &task.task_id,
                    &task,
                    run,
                    trigger,
                    started_at,
                    AfterRun::Advance,
                    Some(reservation.launch.clone()),
                )
                .await;
        }
        let departed = self.departed_thread(&task).await;
        let result = match (&departed, place) {
            (Some(_), _) => Err(ManagerError::Conflict(THREAD_DEPARTED.to_owned())),
            (None, Some(place)) => {
                self.start_in_place(&task, prompt, place, &reservation.launch)
                    .await
            }
            (None, None) => self.start_thread(&task, prompt, &reservation.launch).await,
        };
        // A thread never comes back from another computer: a task that keeps
        // sending into it is paused with this failure, not failed at every
        // slot (ADR-250).
        let after = match &departed {
            Some(_) => AfterRun::Pause(Pause::ThreadDeparted),
            None if matches!(result, Err(ManagerError::ScheduledProviderChanged)) => {
                AfterRun::Pause(Pause::ProviderChanged(task.updated_at))
            }
            None => AfterRun::Advance,
        };
        let (thread_id, outcome, detail) = match result {
            Ok(run) => (
                Some(run.thread_id),
                ScheduleRunOutcome::Started,
                run.waits.then(|| RUN_WAITS.to_owned()),
            ),
            Err(error) => {
                let target = if departed.is_some() {
                    departed
                } else if task.destination == ScheduleDestination::NewThread {
                    None
                } else {
                    self.busy_thread(&task).await
                };
                (target, ScheduleRunOutcome::Failed, Some(error.to_string()))
            }
        };
        let run = ScheduleRun {
            run_id: 0,
            task_id: task.task_id.clone(),
            scheduled_for,
            started_at,
            thread_id,
            outcome,
            detail,
        };
        let recorded = self
            .record(
                &task.task_id,
                &task,
                run,
                trigger,
                started_at,
                after,
                Some(reservation.launch.clone()),
            )
            .await?;
        if outcome == ScheduleRunOutcome::Failed {
            return Err(ScheduleServiceError::Internal(
                recorded
                    .detail
                    .clone()
                    .unwrap_or_else(|| "The run could not start.".into()),
            ));
        }
        Ok(recorded)
    }

    /// [`Self::start_thread`] for a run the clock started, holding its start
    /// place for at most [`START_PLACE_DEADLINE`].
    async fn start_in_place(
        &self,
        task: &ScheduleTask,
        prompt: String,
        place: OwnedSemaphorePermit,
        launch: &str,
    ) -> Result<StartedRun, ManagerError> {
        let start = self.start_thread(task, prompt, launch);
        tokio::pin!(start);
        tokio::select! {
            result = &mut start => return result,
            () = tokio::time::sleep(self.start_place_deadline()) => {}
        }
        drop(place);
        tracing::warn!(
            task = %task.task_id,
            "a scheduled run is slow to start; letting other runs start meanwhile"
        );
        start.await
    }

    fn start_place_deadline(&self) -> Duration {
        #[cfg(test)]
        {
            let ms = self.inner.test.start_place_ms.load(Ordering::SeqCst);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        START_PLACE_DEADLINE
    }

    /// Starts or continues the right thread for one run.
    ///
    /// A one-thread destination runs on the task's model, and on the effort and
    /// fast tier the task names, so a run uses the settings the task was saved
    /// with rather than whatever the thread last switched to. A run that waits
    /// brings them along (ADR-268).
    async fn start_thread(
        &self,
        task: &ScheduleTask,
        prompt: String,
        launch: &str,
    ) -> Result<StartedRun, ManagerError> {
        #[cfg(test)]
        {
            let stall = lock(&self.inner.test.stall_starts)
                .as_ref()
                .filter(|(harness, _)| *harness == task.harness)
                .map(|(_, gate)| Arc::clone(gate));
            if let Some(gate) = stall
                && let Ok(permit) = gate.acquire().await
            {
                permit.forget();
            }
        }
        let open = |prompt: String| NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: task.host.clone(),
            harness: task.harness,
            agent_id: task.agent_id.clone(),
            workspace_path: task.workspace_path.clone(),
            model: task.model.clone(),
            prompt,
            attachments: Vec::new(),
            runtime_mode: task.runtime_mode,
            reasoning_effort: task.reasoning_effort.clone(),
            fast: task.fast.unwrap_or(false),
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: Some(launch.to_owned()),
        };
        let manager = &self.inner.manager;
        let run = ScheduledRun {
            provider: Some((task.harness, task.agent_id.clone())),
            task_id: task.task_id.clone(),
            model: task.model.clone(),
            reasoning_effort: task.reasoning_effort.clone(),
            fast: task.fast,
        };
        let kept = kept_thread(task);
        if let Some(thread_id) = kept
            && task.destination == ScheduleDestination::ContinueThread
        {
            return manager
                .send_scheduled_message(
                    thread_id,
                    prompt,
                    Some(task.runtime_mode),
                    run,
                    Some(launch.to_owned()),
                )
                .await
                .map(|accepted| StartedRun {
                    thread_id: accepted.thread_id,
                    waits: accepted.queued_message_id.is_some(),
                });
        }
        let (thread_id, turn_id) = if let Some(thread_id) = kept {
            let accepted = manager
                .send_scheduled_fresh(thread_id, prompt, Some(task.runtime_mode), &run, launch)
                .await?;
            (accepted.thread_id, accepted.turn_id)
        } else {
            let CreatedThread {
                thread_id, turn_id, ..
            } = manager
                .create_thread_for_work(open(prompt), Some(task.runtime_mode), None)
                .await?;
            (thread_id, turn_id)
        };
        // The next slot has to know this turn from the person's (ADR-268). The
        // task is still reserved here, so no slot can look before it is noted.
        manager
            .note_scheduled_turn(&thread_id, &turn_id, &task.task_id)
            .await;
        Ok(StartedRun {
            thread_id,
            waits: false,
        })
    }

    /// The thread a task's previous run used, for the overlap check.
    ///
    /// The last *started* thread wins over the task's destination thread and
    /// over the newest history entry, so a skip recorded late cannot make the
    /// runner forget that a thread is still working.
    async fn busy_thread(&self, task: &ScheduleTask) -> Option<rein_protocol::ThreadId> {
        if let Some(thread_id) = self
            .inner
            .started_threads
            .lock()
            .await
            .get(&task.task_id)
            .cloned()
        {
            return Some(thread_id);
        }
        task.thread_id.clone()
    }

    /// What a run of `task` must not start on top of, with the reason its
    /// history shows.
    ///
    /// A run asked for by hand, and a wake-up, whose one slot a skip would
    /// lose, queue behind whatever runs in the thread they continue. So does
    /// a clock run behind somebody else's turn, unless a run of the same task
    /// already waits there (ADR-268). Everything else needs its last run to be
    /// over.
    async fn blocked_by(&self, task: &ScheduleTask, trigger: Trigger) -> Option<Blocked> {
        if is_wakeup(task) || (trigger == Trigger::Manual && queues_behind_turn(task)) {
            return None;
        }
        let overlapped = |thread_id| Blocked {
            thread_id: Some(thread_id),
            reason: STILL_WORKING,
        };
        let Some(thread_id) = task
            .thread_id
            .as_ref()
            .filter(|_| trigger == Trigger::Scheduled && queues_behind_turn(task))
        else {
            return self.overlapped_thread(task).await.map(overlapped);
        };
        let reason = match self
            .inner
            .manager
            .scheduled_run_place(thread_id, &task.task_id)
            .await
        {
            ScheduledRunPlace::Free | ScheduledRunPlace::BehindTurn => {
                // A run it started in another thread, before it was given this
                // one, may still work.
                let last = self
                    .busy_thread(task)
                    .await
                    .filter(|last| last != thread_id)?;
                let busy = self.inner.manager.thread_is_busy(&last).await;
                return busy.then(|| overlapped(last));
            }
            ScheduledRunPlace::OwnRun => STILL_WORKING,
            ScheduledRunPlace::AlreadyWaits => "An earlier run still waits in the thread's queue.",
            ScheduledRunPlace::NeedsPerson => "The thread waits for your answer.",
            ScheduledRunPlace::LimitPaused => "The thread is paused by a usage limit.",
        };
        Some(Blocked {
            thread_id: Some(thread_id.clone()),
            reason,
        })
    }

    /// The thread whose unfinished work a run of `task` must not overlap.
    ///
    /// Besides a busy thread, that is one waiting on background work when the
    /// run starts a fresh session there: the new session would end the live
    /// one, and that work with it (ADR-228, ADR-250). A run in a new thread or
    /// the same session leaves such work alone.
    async fn overlapped_thread(&self, task: &ScheduleTask) -> Option<rein_protocol::ThreadId> {
        if let Some(thread_id) = self.busy_thread(task).await
            && self.inner.manager.thread_is_busy(&thread_id).await
        {
            return Some(thread_id);
        }
        if task.destination == ScheduleDestination::FreshSession
            && let Some(thread_id) = &task.thread_id
            && self.inner.manager.runs_waited_work(thread_id).await
        {
            return Some(thread_id.clone());
        }
        None
    }

    /// The thread `task` continues, when it moved to another computer.
    async fn departed_thread(&self, task: &ScheduleTask) -> Option<rein_protocol::ThreadId> {
        let thread_id = kept_thread(task)?;
        self.inner
            .manager
            .departed(thread_id)
            .await
            .then(|| thread_id.clone())
    }

    /// Disarms and pauses a task whose schedule cannot name its next slot, and
    /// says why.
    ///
    /// The due run is not dispatched: its thread could never be recorded, and
    /// each backoff of the unrecorded run would start another. Pausing it too
    /// keeps the list honest: a task that will never run again is not one the
    /// toggle can offer to pause, and it stops holding its thread's checkout
    /// against worktree cleanup. The task keeps its history and shows the
    /// failure until the schedule is fixed and the task is resumed.
    ///
    /// The pause and the **Failed** run that explains it are one write,
    /// committed under the task's write lock: the failure is never lost while
    /// the pause survives. The write also rechecks the task's current settings,
    /// so an edit the person makes first wins and the slot runs once instead of
    /// being paused by the refusal that was produced before the edit.
    async fn record_uncomputable(
        &self,
        task_id: &ScheduleTaskId,
        slot: DateTime<Utc>,
        reason: String,
    ) {
        let now = self.inner.clock.now();
        let Some(task) = self.task(task_id).await else {
            return;
        };
        let run = ScheduleRun {
            run_id: 0,
            task_id: task_id.clone(),
            scheduled_for: Some(slot),
            started_at: now,
            thread_id: None,
            outcome: ScheduleRunOutcome::Failed,
            detail: Some(format!(
                "{DISARM_DETAIL_PREFIX} {reason} Fix the schedule to run it again."
            )),
        };
        if let Err(error) = self
            .record(
                task_id,
                &task,
                run,
                Trigger::Scheduled,
                now,
                AfterRun::Pause(Pause::NoNextSlot),
                None,
            )
            .await
        {
            tracing::warn!(%task_id, error = %error, "could not record a disarmed schedule");
        }
    }

    /// Records a slot that was skipped, with its reason.
    async fn record_skip(
        &self,
        task_id: &ScheduleTaskId,
        slot: Option<DateTime<Utc>>,
        blocked: Blocked,
        trigger: Trigger,
    ) -> Option<ScheduleRun> {
        let task = self.task(task_id).await?;
        let thread_id = match blocked.thread_id {
            Some(thread_id) => Some(thread_id),
            None => self.busy_thread(&task).await,
        };
        let run = ScheduleRun {
            run_id: 0,
            task_id: task_id.clone(),
            scheduled_for: slot,
            started_at: self.inner.clock.now(),
            thread_id,
            outcome: ScheduleRunOutcome::Skipped,
            detail: Some(blocked.reason.into()),
        };
        match self
            .record(
                task_id,
                &task,
                run,
                trigger,
                self.inner.clock.now(),
                AfterRun::Advance,
                None,
            )
            .await
        {
            Ok(run) => Some(run),
            Err(error) => {
                tracing::warn!(%task_id, error = %error, "could not record a skipped slot");
                None
            }
        }
    }

    /// Both a resumed request and a live start may lose to an edit.
    /// The caller owns the task write lock and its reservation.
    async fn cancel_launch(&self, mut task: ScheduleTask, key: &str) -> Result<(), JournalError> {
        if let Err(error) = dispatch::cancel(self.inner.journal.as_ref(), &mut task, key).await {
            self.inner.hold_interrupted(&task.task_id);
            return Err(error);
        }
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task),
        });
        self.wake();
        Ok(())
    }

    /// Appends a run and advances the task's clock, then tells every client.
    ///
    /// The task's post-run state goes live before the journal write: if the
    /// write fails, the runner still sees the real next slot and the run waits
    /// for its own retry, so the slot is never admitted again. An automatic
    /// pause is the exception: it is published only once the write that carries
    /// the failure explaining it has landed.
    ///
    /// The current row is re-read under the per-task lock, so only bookkeeping
    /// fields are written: an edit or rotation that happened while the run was
    /// starting is kept, never reverted to the run's snapshot.
    #[allow(clippy::too_many_arguments)]
    async fn record(
        &self,
        task_id: &ScheduleTaskId,
        snapshot: &ScheduleTask,
        run: ScheduleRun,
        trigger: Trigger,
        now: DateTime<Utc>,
        after: AfterRun,
        launch: Option<String>,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        let _write = self.write_lock(task_id).await;
        self.record_locked(task_id, snapshot, run, trigger, now, after, launch)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_locked(
        &self,
        task_id: &ScheduleTaskId,
        snapshot: &ScheduleTask,
        mut run: ScheduleRun,
        trigger: Trigger,
        now: DateTime<Utc>,
        after: AfterRun,
        launch: Option<String>,
    ) -> Result<ScheduleRun, ScheduleServiceError> {
        // A task deleted while its run was starting must not be resurrected by
        // the run's own bookkeeping.
        let Some(mut task) = self.inner.tasks.lock().await.get(task_id).cloned() else {
            return Ok(run);
        };
        // A write that is already waiting owns the task. Only a skip can reach
        // this point then, and a skip is not worth a second pending write.
        if run.outcome == ScheduleRunOutcome::Skipped
            && lock(&self.inner.pending).contains_key(task_id)
        {
            return Ok(run);
        }
        if run.outcome != ScheduleRunOutcome::Started
            && task.updated_at != snapshot.updated_at
            && let Some(key) = launch.as_deref()
        {
            self.cancel_launch(task, key).await?;
            return Err(ScheduleServiceError::Conflict(
                "The task changed before this run started.".into(),
            ));
        }
        // Bind the run's thread as the destination only while the destination
        // identity still matches the run's snapshot. A harness, agent or
        // workspace change during the run starts a fresh thread next time.
        if run.outcome == ScheduleRunOutcome::Started
            && task.destination != ScheduleDestination::NewThread
            && task.thread_id.is_none()
            && same_destination(&task, snapshot)
        {
            task.thread_id = run.thread_id.clone();
        }
        // An automatic pause is part of the same write as the failure that
        // explains it, and only lands while the task's current settings still
        // call for it. They are checked here, under the same write, because
        // the failure was produced from an older read: a person who corrected
        // the task in between owns it, so the pause is dropped and the failure
        // stays as history.
        let mut pausing = None;
        if let AfterRun::Pause(pause) = after
            && self.pause_still_applies(pause, &task, &run, now)
        {
            task.next_run_at = None;
            task.enabled = false;
            task.updated_at = revision(task.updated_at, now);
            pausing = Some(pause);
        } else if after != AfterRun::Pause(Pause::NoNextSlot)
            // A corrected schedule keeps its slot armed, to run once.
            && matches!(trigger, Trigger::Scheduled)
            && run.scheduled_for.is_some()
            && task.next_run_at == run.scheduled_for
        {
            if matches!(task.schedule, ScheduleSpec::Once { .. }) {
                task.once_consumed_slot = task.schedule.once_slot(&task.timezone);
                task.once_consumed = task.once_consumed_slot.is_some();
                task.next_run_at = None;
            } else {
                // Counted from the slot when the wall clock stepped
                // back behind it since admission (WSL2 does after a
                // host sleep): `next_after` is strictly after, so it
                // can never hand back the slot that just fired.
                let after = run.scheduled_for.map_or(now, |slot| now.max(slot));
                match self.advance(&task, after) {
                    Ok(next) => task.next_run_at = next,
                    Err(error) => {
                        // The clock can jump after the admission check. The
                        // accepted prompt still needs its history and receipt
                        // retired in the same write as the pause.
                        task.enabled = false;
                        task.next_run_at = None;
                        task.updated_at = revision(task.updated_at, now);
                        run.detail = Some(match run.detail.take() {
                            Some(detail) => format!("{detail} {error}"),
                            None => error.to_string(),
                        });
                    }
                }
            }
        }
        // Publish the advanced clock first: even if the journal write fails,
        // the runner must not see the old slot and admit it again. A pause is
        // not published on its own, so an edit made while its write is still
        // retrying cannot save the pause without the failure behind it.
        if pausing.is_none() {
            self.inner
                .tasks
                .lock()
                .await
                .insert(task.task_id.clone(), task.clone());
        }
        if let Err(error) = self.commit(&mut run, &mut task, launch.as_deref()).await {
            let reason = format!("The run could not be saved: {error}");
            self.enqueue_retry(task_id.clone(), run, now, &reason, pausing, launch);
            if pausing.is_none() {
                self.inner.announce(ScheduleEvent::Upserted {
                    task: Box::new(task),
                });
            }
            return Err(ScheduleServiceError::Internal(reason));
        }
        task.last_run = Some(run.clone());
        if run.outcome == ScheduleRunOutcome::Started
            && let Some(thread_id) = run.thread_id.clone()
        {
            self.inner
                .started_threads
                .lock()
                .await
                .insert(task_id.clone(), thread_id);
        }
        self.inner
            .tasks
            .lock()
            .await
            .insert(task.task_id.clone(), task.clone());
        self.inner.announce(ScheduleEvent::Upserted {
            task: Box::new(task),
        });
        Ok(run)
    }

    /// Queues a run whose journal write failed for its own retry deadline.
    ///
    /// `pause` keeps the automatic pause staged with the run: the retry either
    /// writes both or, when the person has moved the clock on since, only the
    /// failure.
    fn enqueue_retry(
        &self,
        task_id: ScheduleTaskId,
        run: ScheduleRun,
        now: DateTime<Utc>,
        reason: &str,
        pause: Option<Pause>,
        launch: Option<String>,
    ) {
        let failures = {
            let mut retries = lock(&self.inner.retries);
            let failures = retries.entry(task_id.clone()).or_insert(0);
            *failures = failures.saturating_add(1);
            *failures
        };
        tracing::warn!(
            task = %task_id,
            failures,
            %reason,
            "a run could not be recorded; retrying only that write"
        );
        lock(&self.inner.pending).insert(
            task_id,
            PendingWrite {
                launch,
                run,
                pause,
                due_at: now + backoff_for(failures),
            },
        );
        self.wake();
    }

    /// Writes every pending run whose retry deadline has passed.
    ///
    /// This writes the run and the current task row only; it never re-admits
    /// the slot, so a retry cannot start a second run. A staged automatic pause
    /// is written with its failure only while it still applies
    /// ([`Self::pause_still_applies`]); a person who fixed the task first keeps
    /// it enabled, and the same slot then runs once. The entry stays in the map
    /// during the attempt so admission cannot slip a new run in behind it.
    async fn flush_pending(&self, now: DateTime<Utc>) {
        let due: Vec<ScheduleTaskId> = {
            let pending = lock(&self.inner.pending);
            pending
                .iter()
                .filter(|(_, pending)| pending.due_at <= now)
                .map(|(task_id, _)| task_id.clone())
                .collect()
        };
        for task_id in due {
            let _write = self.write_lock(&task_id).await;
            let (mut run, pause, launch) = {
                let mut pending = lock(&self.inner.pending);
                match pending.get_mut(&task_id) {
                    Some(pending) if pending.due_at <= now => {
                        // Park the entry on the retry cap while this attempt
                        // runs, so a second wake cannot write it twice.
                        pending.due_at = now + chrono::Duration::seconds(RETRY_CAP_SECS);
                        (pending.run.clone(), pending.pause, pending.launch.clone())
                    }
                    _ => continue,
                }
            };
            let Some(mut task) = self.inner.tasks.lock().await.get(&task_id).cloned() else {
                lock(&self.inner.pending).remove(&task_id);
                continue;
            };
            if pause.is_some_and(|pause| self.pause_still_applies(pause, &task, &run, now)) {
                task.next_run_at = None;
                task.enabled = false;
                task.updated_at = revision(task.updated_at, now);
            }
            match self.commit(&mut run, &mut task, launch.as_deref()).await {
                Ok(()) => {
                    lock(&self.inner.pending).remove(&task_id);
                    let mut live = task;
                    live.last_run = Some(run.clone());
                    if run.outcome == ScheduleRunOutcome::Started
                        && let Some(thread_id) = run.thread_id.clone()
                    {
                        self.inner
                            .started_threads
                            .lock()
                            .await
                            .insert(task_id.clone(), thread_id);
                    }
                    self.inner
                        .tasks
                        .lock()
                        .await
                        .insert(task_id.clone(), live.clone());
                    self.inner.announce(ScheduleEvent::Upserted {
                        task: Box::new(live),
                    });
                }
                Err(error) => {
                    let failures = {
                        let mut retries = lock(&self.inner.retries);
                        let failures = retries.entry(task_id.clone()).or_insert(0);
                        *failures = failures.saturating_add(1);
                        *failures
                    };
                    tracing::warn!(
                        task = %task_id,
                        failures,
                        %error,
                        "the pending run could not be saved; backing off its retry"
                    );
                    if let Some(pending) = lock(&self.inner.pending).get_mut(&task_id) {
                        pending.run = run;
                        pending.due_at = now + backoff_for(failures);
                    }
                }
            }
        }
    }

    /// Commits the run and the task together, with the test-only journal hook.
    async fn commit(
        &self,
        run: &mut ScheduleRun,
        task: &mut ScheduleTask,
        launch: Option<&str>,
    ) -> Result<(), JournalError> {
        #[cfg(test)]
        if self.inner.test.fail_commit.swap(false, Ordering::SeqCst) {
            return Err(JournalError::Database(sqlx::Error::Protocol(
                "test: the journal commit failed".into(),
            )));
        }
        // Stage the slot change with history, including on a write retry.
        // A Once run without a clock time is manual. Its accepted prompt
        // satisfies a returned slot, even if it bound the first thread.
        let mut once_update = None;
        if run.outcome == ScheduleRunOutcome::Started
            && run.scheduled_for.is_none()
            && task.once_retry.is_some()
            && let Some(slot) = task.schedule.once_slot(&task.timezone)
        {
            let mut candidate = task.clone();
            candidate.once_consumed_slot = Some(slot);
            candidate.once_consumed = true;
            candidate.next_run_at = None;
            candidate.once_retry = None;
            candidate.once_retry_at = None;
            once_update = Some(candidate);
        } else if run.outcome == ScheduleRunOutcome::Failed
            && task.once_consumed
            && let Some(key) = launch
        {
            let mut candidate = task.clone();
            let retry_revision =
                dispatch::refund_failed(self.inner.journal.as_ref(), &mut candidate, key).await?;
            if retry_revision.is_some() {
                // Once the next wait would be an hour, ask the person to
                // resume explicitly. Only count failures to start a prompt.
                if candidate.enabled
                    && candidate.once_retry.is_some_and(|(_, count)| {
                        backoff_for(count).num_seconds() >= RETRY_CAP_SECS
                    })
                {
                    candidate.enabled = false;
                    candidate.next_run_at = None;
                    candidate.updated_at = revision(candidate.updated_at, self.inner.clock.now());
                }
                // Commit the wait with the returned slot. Restart must
                // neither retry immediately nor start the count over.
                if candidate.enabled
                    && retry_revision == Some(candidate.updated_at)
                    && let Some((_, failures)) = candidate.once_retry
                {
                    candidate.once_retry_at = Some(self.inner.clock.now() + backoff_for(failures));
                }
                once_update = Some(candidate);
            }
        }
        self.inner
            .journal
            .commit_schedule_run(
                run,
                once_update.as_ref().unwrap_or(task),
                HISTORY_LIMIT,
                launch,
            )
            .await?;
        if let Some(saved) = once_update {
            *task = saved;
            if let (Some((_, failures)), Some(at)) = (task.once_retry, task.once_retry_at) {
                lock(&self.inner.retries).insert(task.task_id.clone(), failures);
                lock(&self.inner.admission_retry).insert(task.task_id.clone(), at);
                return Ok(());
            }
            lock(&self.inner.admission_retry).remove(&task.task_id);
        }
        lock(&self.inner.retries).remove(&task.task_id);
        Ok(())
    }

    /// Writes one task row, with a test-only failure hook.
    async fn persist_intent(
        &self,
        task: &ScheduleTask,
        intent: &dispatch::Intent,
        launch: &str,
    ) -> Result<(), JournalError> {
        #[cfg(test)]
        if self.inner.test.fail_upsert.swap(false, Ordering::SeqCst) {
            return Err(JournalError::Io(std::io::Error::other(
                "test: the schedule upsert failed",
            )));
        }
        dispatch::admit(self.inner.journal.as_ref(), task, intent, launch).await
    }

    /// The next instant after `now` for a task's schedule.
    fn advance(
        &self,
        task: &ScheduleTask,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, ScheduleServiceError> {
        if task.once_consumed && matches!(task.schedule, ScheduleSpec::Once { .. }) {
            return Ok(None);
        }
        let tz = parse_timezone(&task.timezone).map_err(|error| {
            ScheduleServiceError::Internal(format!("the task has an invalid time zone: {error}"))
        })?;
        next_after(&task.schedule, tz, task.created_at, now).map_err(|error| {
            ScheduleServiceError::Internal(format!("the schedule has no next run: {error}"))
        })
    }

    /// Whether the automatic pause staged for `run` still applies.
    ///
    /// Both the first attempt and its retry ask this about the task's
    /// *current* settings, so the two cannot drift apart: a person who corrects
    /// the task in between keeps it enabled, and the original failure stays as
    /// history.
    ///
    /// A pause for a missing next slot belongs to the run that could not name
    /// one, so it applies while the task still holds that run's slot and still
    /// cannot name a slot after it; a corrected schedule runs that slot once.
    /// A pause for a departed thread applies while the task still sends into
    /// the thread its run failed on.
    fn pause_still_applies(
        &self,
        pause: Pause,
        task: &ScheduleTask,
        run: &ScheduleRun,
        now: DateTime<Utc>,
    ) -> bool {
        match pause {
            Pause::NoNextSlot => {
                run.scheduled_for.is_some()
                    && task.next_run_at == run.scheduled_for
                    && !matches!(self.advance(task, now), Ok(Some(_)))
            }
            Pause::ProviderChanged(version) => task.enabled && task.updated_at == version,
            Pause::ThreadDeparted => {
                task.enabled
                    && run.thread_id.is_some()
                    && kept_thread(task) == run.thread_id.as_ref()
            }
        }
    }

    /// Validates a draft and builds the stored task.
    fn prepare(
        &self,
        task_id: ScheduleTaskId,
        draft: ScheduleDraft,
        now: DateTime<Utc>,
        existing: Option<&ScheduleTask>,
    ) -> Result<ScheduleTask, ScheduleServiceError> {
        let name = draft.name.trim();
        if name.is_empty() {
            return Err(ScheduleServiceError::Invalid(
                "Give the task a name so it can be recognized in the list.".into(),
            ));
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(ScheduleServiceError::Invalid(format!(
                "A task name is at most {MAX_NAME_CHARS} characters."
            )));
        }
        if name.contains(['\n', '\r']) {
            return Err(ScheduleServiceError::Invalid(
                "A task name must be one line.".into(),
            ));
        }
        if draft.host != self.inner.host {
            return Err(ScheduleServiceError::Invalid(format!(
                "Scheduled tasks run on this daemon's host ({}).",
                self.inner.host
            )));
        }
        let workspace = draft.workspace_path.as_str();
        crate::projects::picker_path(std::path::Path::new(workspace))
            .map_err(|error| ScheduleServiceError::Invalid(error.message))?;
        if workspace.is_empty() || !std::path::Path::new(workspace).is_absolute() {
            return Err(ScheduleServiceError::Invalid(
                "The workspace must be an absolute path on this host.".into(),
            ));
        }
        let model = draft.model.trim();
        if model.is_empty() {
            return Err(ScheduleServiceError::Invalid("Choose a model.".into()));
        }
        let prompt = draft.prompt.trim();
        if prompt.is_empty() {
            return Err(ScheduleServiceError::Invalid(
                "Write the prompt the task should send.".into(),
            ));
        }
        if prompt.len() > MAX_PROMPT_BYTES {
            return Err(ScheduleServiceError::Invalid(format!(
                "A prompt is at most {} KiB.",
                MAX_PROMPT_BYTES / 1024
            )));
        }
        let agent_id = match draft.harness {
            HarnessKind::Acp => {
                let agent = draft.agent_id.as_deref().map(str::trim).unwrap_or_default();
                if agent.is_empty() {
                    return Err(ScheduleServiceError::Invalid(
                        "An ACP task must name a configured agent.".into(),
                    ));
                }
                Some(agent.to_owned())
            }
            _ => None,
        };
        let timezone = if draft.timezone.trim().is_empty() {
            math::daemon_timezone().1
        } else {
            draft.timezone.trim().to_owned()
        };
        let tz = parse_timezone(&timezone)
            .map_err(|error| ScheduleServiceError::Invalid(error.message().to_owned()))?;
        math::validate(&draft.schedule)
            .map_err(|error| ScheduleServiceError::Invalid(error.message().to_owned()))?;
        if draft.schedule.is_webhook()
            && placeholder_count(prompt) > rein_protocol::MAX_WEBHOOK_PLACEHOLDERS
        {
            return Err(ScheduleServiceError::Invalid(format!(
                "A webhook prompt may use at most {} placeholders.",
                rein_protocol::MAX_WEBHOOK_PLACEHOLDERS
            )));
        }
        // Absent (an older client, or an agent) keeps the task's filters:
        // dropping them unsaid would start a run for every delivery.
        let webhook_filters = if draft.schedule.is_webhook() {
            match draft.webhook_filters {
                Some(filters) => {
                    webhook::checked_filters(filters).map_err(ScheduleServiceError::Invalid)?
                }
                None => existing
                    .and_then(|task| task.webhook_filters.clone())
                    .unwrap_or_default(),
            }
        } else {
            Vec::new()
        };
        let webhook_filtered = existing
            .filter(|task| filters(task) == webhook_filters.as_slice())
            .and_then(|task| task.webhook_filtered.clone());
        // An effort and a fast tier belong to one harness's model. A client
        // that does not name them (an older one) keeps the task's while that
        // stays the same.
        let same_model = existing.filter(|task| {
            task.harness == draft.harness && task.agent_id == agent_id && task.model == model
        });
        let reasoning_effort = match &draft.reasoning_effort {
            Some(effort) => Some(effort.trim().to_owned()).filter(|effort| !effort.is_empty()),
            None => same_model.and_then(|task| task.reasoning_effort.clone()),
        };
        let fast = draft.fast.or_else(|| same_model.and_then(|task| task.fast));
        let mut thread_id = existing.and_then(|task| task.thread_id.clone());
        if draft.destination == ScheduleDestination::NewThread {
            thread_id = None;
        }
        if let Some(existing) = existing
            && (existing.workspace_path != workspace
                || existing.host != draft.host
                || existing.harness != draft.harness
                || existing.agent_id != agent_id)
        {
            // Moving a one-thread task to another workspace or harness starts a
            // fresh thread on its next run: the old conversation belongs to a
            // different agent or checkout.
            thread_id = None;
        }
        let webhook_path = if draft.schedule.is_webhook() {
            match existing.and_then(|task| task.webhook_path.clone()) {
                Some(path) => Some(path),
                None => Some(new_webhook_path()),
            }
        } else {
            None
        };
        // A spent once slot stays spent when the task is edited or resumed;
        // only naming a different once date, time or zone arms it again.
        let once_slot = draft.schedule.once_slot(&timezone);
        let once_consumed_slot = existing
            .and_then(|task| task.once_consumed_slot.clone())
            .filter(|slot| once_slot.as_deref() == Some(slot.as_str()));
        let once_consumed = once_consumed_slot.is_some();
        let schedule_is_webhook = draft.schedule.is_webhook();
        let same_once = existing.filter(|task| {
            once_slot.is_some() && task.schedule == draft.schedule && task.timezone == timezone
        });
        let once_retry = same_once
            .and_then(|task| task.once_retry)
            .map(|(due, _)| (due, 0));
        let computed_next = if schedule_is_webhook || once_consumed {
            None
        } else if let Some(due) = same_once
            .and_then(|task| task.next_run_at)
            .or_else(|| once_retry.map(|(due, _)| due))
        {
            // Editing a failed prompt must not invalidate its original
            // reservation just because that instant is now in the past.
            Some(due)
        } else {
            next_after(
                &draft.schedule,
                tz,
                existing.map_or(now, |task| task.created_at),
                now,
            )
            .map_err(|error| ScheduleServiceError::Invalid(error.message().to_owned()))?
        };
        if !schedule_is_webhook && !once_consumed && computed_next.is_none() {
            return Err(ScheduleServiceError::Invalid(
                "This once task's date and time are in the past. Choose a future time.".into(),
            ));
        }
        // A disabled task has no next run; enabling it computes one from now.
        let next_run_at = if draft.enabled { computed_next } else { None };
        let created_at = existing.map_or(now, |task| task.created_at);
        Ok(ScheduleTask {
            task_id,
            name: name.to_owned(),
            host: draft.host,
            workspace_path: workspace.to_owned(),
            harness: draft.harness,
            agent_id,
            model: model.to_owned(),
            reasoning_effort,
            fast,
            runtime_mode: draft.runtime_mode,
            prompt: prompt.to_owned(),
            schedule: draft.schedule,
            webhook_filters: Some(webhook_filters),
            webhook_filtered,
            timezone,
            destination: draft.destination,
            enabled: draft.enabled,
            thread_id,
            webhook_path_set: webhook_path.is_some(),
            webhook_path,
            once_consumed,
            once_consumed_slot,
            once_retry,
            once_retry_at: None,
            next_run_at,
            last_run: existing.and_then(|task| task.last_run.clone()),
            created_at,
            updated_at: now,
        })
    }

    /// [`Self::run_due`], then waits for the runs it started to be recorded.
    #[cfg(test)]
    pub(crate) async fn run_due_settled(&self) {
        self.run_due().await;
        let mut runs = std::mem::take(&mut *lock(&self.inner.runs));
        while runs.join_next().await.is_some() {}
    }

    /// Test seam: hold every start of a task on `harness` until the returned
    /// gate gets permits.
    #[cfg(test)]
    pub(crate) fn stall_starts(&self, harness: rein_protocol::HarnessKind) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *lock(&self.inner.test.stall_starts) = Some((harness, Arc::clone(&gate)));
        gate
    }

    /// Test seam: a shorter grace for starts still going at shutdown.
    #[cfg(test)]
    pub(crate) fn set_shutdown_grace(&self, grace: Duration) {
        self.inner
            .test
            .shutdown_grace_ms
            .store(grace.as_millis().max(1) as u64, Ordering::SeqCst);
    }

    /// Test seam: a shorter hold on a starting run's place.
    #[cfg(test)]
    pub(crate) fn set_start_place_deadline(&self, deadline: Duration) {
        self.inner
            .test
            .start_place_ms
            .store(deadline.as_millis().max(1) as u64, Ordering::SeqCst);
    }

    /// Test seam: make the next journal commit fail.
    #[cfg(test)]
    pub(crate) fn fail_next_commit(&self) {
        self.inner.test.fail_commit.store(true, Ordering::SeqCst);
    }

    /// Test seam: make the next task-row upsert fail.
    #[cfg(test)]
    pub(crate) fn fail_next_upsert(&self) {
        self.inner.test.fail_upsert.store(true, Ordering::SeqCst);
    }
}

/// A task's reserved in-flight slot, released when the run path lets go.
struct Reservation {
    inner: Arc<Inner>,
    task_id: ScheduleTaskId,
    /// The once slot this admission spent, so a run that never starts can
    /// give it back.
    once_spent: Option<OnceSpend>,
    finished: bool,
    launch: String,
}

/// A once slot spent by admission, with the marker it replaced.
struct OnceSpend {
    slot: String,
    previous_slot: Option<String>,
    previous_consumed: bool,
    original_due: Option<DateTime<Utc>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // A panic or cancelled future may have happened on either side
        // of acceptance. Only the durable receipt can tell which.
        let mut in_flight = lock(&self.inner.in_flight);
        if !self.finished && !self.inner.closed.load(Ordering::SeqCst) {
            self.inner.hold_interrupted(&self.task_id);
        }
        lock(&self.inner.starting).remove(&self.task_id);
        in_flight.remove(&self.task_id);
        drop(in_flight);
        self.inner.wake.notify_one();
    }
}

/// Why admission refused a trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AdmissionError {
    NotFound,
    Disabled,
    Busy(Blocked),
    Held,
    NotDue,
    StaleSlot,
    /// The previous run is waiting for its history write.
    Pending,
    /// This launch could not be saved.
    Storage,
    /// The schedule cannot name the slot after this one, so the run is not
    /// dispatched and the task is disarmed with a visible reason.
    Uncomputable(String),
}

/// Why a run did not start: the thread in its way, when one is, and the words
/// its history shows.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Blocked {
    thread_id: Option<rein_protocol::ThreadId>,
    reason: &'static str,
}

/// Where a run went.
struct StartedRun {
    thread_id: rein_protocol::ThreadId,
    /// Its prompt waits in the thread's queue (ADR-268).
    waits: bool,
}

// Only edits advance the revision. A frozen or backwards clock must
// not let a second writer through with the first writer's snapshot.
fn revision(previous: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    now.max(
        previous
            .checked_add_signed(chrono::TimeDelta::nanoseconds(1))
            .unwrap_or(previous),
    )
}

/// What caused a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Trigger {
    Scheduled,
    Manual,
    Webhook,
}

/// How a recorded run updates the task's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterRun {
    /// Advance to the schedule's next slot, or spend a Once marker.
    Advance,
    /// Pause the task with the failure that explains it, unless the person
    /// changed the task meanwhile; it advances then.
    Pause(Pause),
}

/// Why a task is paused by its own run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause {
    /// Its schedule cannot name the slot after this one.
    NoNextSlot,
    /// The thread it continues moved to another computer (ADR-250).
    ThreadDeparted,
    /// The receiving thread switched away from this revision's provider.
    ProviderChanged(DateTime<Utc>),
}

/// A run whose journal write failed, waiting for its own retry deadline.
struct PendingWrite {
    launch: Option<String>,
    run: ScheduleRun,
    /// Why this run also pauses the task, as one write, when it does.
    pause: Option<Pause>,
    due_at: DateTime<Utc>,
}

/// How long the runner sleeps before its next pass: until the next slot, but
/// never longer than [`MAX_RUNNER_SLEEP`] while one is armed, so a suspend
/// cannot push a slot back by its own length.
fn runner_wait(now: DateTime<Utc>, next: Option<DateTime<Utc>>) -> Duration {
    next.map(|at| {
        (at - now)
            .to_std()
            .unwrap_or(Duration::ZERO)
            .min(MAX_RUNNER_SLEEP)
    })
    .unwrap_or(IDLE_WAKE)
    .max(Duration::from_millis(1))
}

/// The wait before retrying a run whose recording failed.
fn backoff_for(failures: u32) -> chrono::Duration {
    let factor = 1i64 << failures.saturating_sub(1).min(16);
    chrono::Duration::seconds(RETRY_BASE_SECS.saturating_mul(factor).min(RETRY_CAP_SECS))
}

/// Whether a run is the failure that disarmed a task: its schedule could not
/// name the slot after this one.
fn is_disarm_failure(run: &ScheduleRun) -> bool {
    run.outcome == ScheduleRunOutcome::Failed
        && run
            .detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with(DISARM_DETAIL_PREFIX))
}

/// Whether the newest run the clock produced is the disarm failure.
///
/// Runs are newest first. A manual **Run now** pressed after the disarm adds a
/// newer entry but never armed a clock slot, so the search walks back to the
/// newest run that has one; a scheduled run after the disarm would be that run
/// instead, and the task was not left disarmed. Webhook runs have no slot
/// either and are skipped the same way.
fn last_clock_run_disarmed(runs: &[ScheduleRun]) -> bool {
    runs.iter()
        .find(|run| run.scheduled_for.is_some())
        .is_some_and(is_disarm_failure)
}

/// Whether two task rows name the same destination thread identity.
///
/// A run's result may only bind its thread as the destination while the
/// harness, agent, host and workspace are still the ones the run started with.
fn same_destination(left: &ScheduleTask, right: &ScheduleTask) -> bool {
    left.host == right.host
        && left.workspace_path == right.workspace_path
        && left.harness == right.harness
        && left.agent_id == right.agent_id
}

fn new_webhook_path() -> String {
    format!("{WEBHOOK_PREFIX}{}", crate::auth::generate_token())
}

pub(crate) fn constant_time_eq(left: &str, right: &str) -> bool {
    left.len() == right.len() && left.as_bytes().ct_eq(right.as_bytes()).unwrap_u8() == 1
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The one thread a task sends every run into, once it has one.
fn kept_thread(task: &ScheduleTask) -> Option<&rein_protocol::ThreadId> {
    task.thread_id
        .as_ref()
        .filter(|_| task.destination != ScheduleDestination::NewThread)
}

/// The filters a webhook task has, if any.
fn filters(task: &ScheduleTask) -> &[rein_protocol::WebhookFilter] {
    task.webhook_filters.as_deref().unwrap_or_default()
}

/// The key a task's reads are counted under in [`Inner::deliveries`].
fn reads_key(task_id: &ScheduleTaskId) -> String {
    format!("{task_id}/reads")
}

/// Whether a task's runs continue a thread it already has, so a run asked
/// for while a turn is running there queues behind that turn.
fn queues_behind_turn(task: &ScheduleTask) -> bool {
    task.destination == ScheduleDestination::ContinueThread && task.thread_id.is_some()
}

/// Whether a task is a wake-up: an enabled once task that continues a thread
/// it already has (ADR-078).
///
/// Its prompt queues behind a turn that is running when it comes due instead
/// of skipping the slot, because a once task has no later slot to run in, and
/// it holds its thread in Waiting until it runs.
fn is_wakeup(task: &ScheduleTask) -> bool {
    task.enabled
        && matches!(task.schedule, ScheduleSpec::Once { .. })
        && task.destination == ScheduleDestination::ContinueThread
        && task.thread_id.is_some()
}

impl crate::threads::WakeupSource for ScheduleService {
    fn wakeups_for(
        &self,
        thread_id: &rein_protocol::ThreadId,
    ) -> Vec<(DateTime<Utc>, ScheduleTaskId)> {
        ScheduleService::wakeups_for(self, thread_id)
    }
}

impl Inner {
    fn hold_interrupted(&self, id: &ScheduleTaskId) {
        lock(&self.held_launches).insert(
            id.clone(),
            LaunchHold {
                notice_due: true,
                retry_at: self.clock.now() + backoff_for(1),
                reason: HELD_INTERRUPTED,
            },
        );
        self.wake.notify_one();
    }

    fn show_hold(&self, task: &mut ScheduleTask, detail: &str) {
        task.last_run = Some(ScheduleRun {
            run_id: 0,
            task_id: task.task_id.clone(),
            scheduled_for: task.next_run_at,
            started_at: self.clock.now(),
            thread_id: None,
            outcome: ScheduleRunOutcome::Skipped,
            detail: Some(detail.into()),
        });
    }

    /// Records a task change in the wake-up snapshot, then announces it.
    fn announce(&self, mut event: ScheduleEvent) {
        if let ScheduleEvent::Upserted { task } = &mut event
            && let Some(hold) = lock(&self.held_launches).get_mut(&task.task_id)
        {
            hold.notice_due = false;
            self.show_hold(task, hold.reason);
        }
        {
            let mut wakeups = lock(&self.wakeups);
            match &event {
                ScheduleEvent::Upserted { task } => note_wakeup(&mut wakeups, task),
                ScheduleEvent::Removed { task_id } => {
                    wakeups.remove(task_id);
                }
            }
        }
        let _ = self.events.send(event);
    }
}

/// Puts a task's pending wake-up in the snapshot, or takes it out.
fn note_wakeup(
    wakeups: &mut HashMap<ScheduleTaskId, (rein_protocol::ThreadId, DateTime<Utc>)>,
    task: &ScheduleTask,
) {
    // A once task whose slot was already spent (a crash after admission
    // left its next run armed) wakes nothing.
    match (
        is_wakeup(task) && !task.once_consumed,
        task.thread_id.clone(),
        task.next_run_at,
    ) {
        (true, Some(thread_id), Some(at)) => {
            wakeups.insert(task.task_id.clone(), (thread_id, at));
        }
        _ => {
            wakeups.remove(&task.task_id);
        }
    }
}

#[cfg(test)]
mod tests;
