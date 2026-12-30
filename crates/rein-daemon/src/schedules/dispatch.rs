//! A durable hand-off between the task clock and the thread journal. The
//! prompt append itself moves admitted -> accepted. A missing or unreadable
//! receipt in any other state is never permission to repeat the send.

use super::*;
use rein_protocol::{QueuedMessageId, ThreadId, TurnId};
use sqlx::Row;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Intent {
    pub task: ScheduleTask,
    pub trigger: Trigger,
    pub started_at: DateTime<Utc>,
    pub delivery: Option<String>,
    // Also move the clock understood by daemons without launch receipts.
    #[serde(default)]
    pub next: Option<DateTime<Utc>>,
}

impl Intent {
    pub fn key(&self) -> String {
        if self.trigger != Trigger::Scheduled {
            return format!("{LAUNCH_PREFIX}{}", uuid::Uuid::now_v7());
        }
        let task = &self.task;
        let slot = serde_json::to_vec(&(
            &task.task_id,
            task.updated_at,
            &task.schedule,
            &task.timezone,
            task.next_run_at,
            self.trigger,
        ))
        .expect("scheduled slot");
        format!("{LAUNCH_PREFIX}{}", blake3::hash(&slot))
    }
}

pub(super) async fn admit(
    journal: &dyn Journal,
    task: &ScheduleTask,
    intent: &Intent,
    key: &str,
) -> Result<(), JournalError> {
    let pool = journal.sql_pool().ok_or_else(|| {
        JournalError::Migration("Scheduled prompts need a durable dispatch journal.".into())
    })?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let changed=sqlx::query(
        "UPDATE daemon_schedules SET launch=?,launch_state='admitted',launch_json=?
         WHERE task_id=? AND updated_at=? AND launch_receipt IS NULL
           AND ((launch IS NULL AND launch_state IS NULL AND launch_json IS NULL) OR launch_state='cancelled')")
        .bind(key).bind(serde_json::to_string(intent)?).bind(task.task_id.as_str())
        .bind(task.updated_at.to_rfc3339()).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(JournalError::Migration(
            "The task changed or has an outstanding launch.".into(),
        ));
    }
    crate::journal::upsert_schedule_row(&mut tx, task).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Recovery {
    pub retry: HashMap<ScheduleTaskId, (String, Intent)>,
    pub previous: HashMap<ScheduleTaskId, ThreadId>,
    pub held: HashSet<ScheduleTaskId>,
    pub accepted: HashMap<ScheduleTaskId, Accepted>,
}
pub(super) struct Accepted {
    pub key: String,
    pub intent: Intent,
    pub run: ScheduleRun,
}

struct Stored {
    launch: Option<String>,
    launch_state: Option<String>,
    launch_json: Option<String>,
    launch_receipt: Option<String>,
    previous_thread_id: Option<String>,
}

enum Action {
    Idle,
    Return(Box<Intent>),
    Retry(String, Box<Intent>),
    Finish(Box<Accepted>),
}

fn reconcile(task: &ScheduleTask, saved: Stored) -> Option<Action> {
    let (key, state, json, receipt) = (
        saved.launch,
        saved.launch_state,
        saved.launch_json,
        saved.launch_receipt,
    );
    if key.is_none() && state.is_none() && json.is_none() && receipt.is_none() {
        return Some(Action::Idle);
    }
    let key = key?;
    let intent: Intent = serde_json::from_str(&json?).ok()?;
    if intent.task.task_id != task.task_id
        || !key.starts_with(LAUNCH_PREFIX)
        || (intent.trigger == Trigger::Scheduled
            && (intent.task.next_run_at.is_none() || key != intent.key()))
    {
        return None;
    }
    match (state?.as_str(), receipt) {
        ("admitted", None)
            if intent.trigger != Trigger::Scheduled
                && (task.enabled || intent.trigger == Trigger::Manual)
                && task.updated_at == intent.task.updated_at =>
        {
            if task.draft() != intent.task.draft()
                || task.thread_id != intent.task.thread_id
                || (intent.trigger == Trigger::Webhook) != intent.delivery.is_some()
            {
                return None;
            }
            Some(Action::Retry(key, Box::new(intent)))
        }
        ("admitted" | "cancelled", None) => Some(Action::Return(Box::new(intent))),
        ("accepted", Some(json)) => {
            let (thread, turn, queued): (ThreadId, TurnId, Option<QueuedMessageId>) =
                serde_json::from_str(&json).ok()?;
            if thread.as_str().is_empty()
                || turn.as_str().is_empty()
                || kept_thread(&intent.task).is_some_and(|id| id != &thread)
            {
                return None;
            }
            let run = ScheduleRun {
                run_id: 0,
                task_id: task.task_id.clone(),
                scheduled_for: if intent.trigger == Trigger::Scheduled {
                    intent.task.next_run_at
                } else {
                    None
                },
                started_at: intent.started_at,
                thread_id: Some(thread),
                outcome: ScheduleRunOutcome::Started,
                detail: queued.map(|_| RUN_WAITS.to_owned()),
            };
            Some(Action::Finish(Box::new(Accepted { key, intent, run })))
        }
        _ => None,
    }
}

pub(super) async fn recover(
    journal: &dyn Journal,
    tasks: &mut [ScheduleTask],
) -> Result<Recovery, JournalError> {
    let mut result = Recovery::default();
    if tasks.is_empty() {
        return Ok(result);
    }
    let Some(pool) = journal.sql_pool() else {
        result
            .held
            .extend(tasks.iter().map(|task| task.task_id.clone()));
        return Ok(result);
    };
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut rows = HashMap::new();
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT task_id, launch, launch_state, launch_json, launch_receipt, previous_thread_id,
        next_run_at, tuning_json FROM daemon_schedules",
    );
    if let [task] = tasks {
        query
            .push(" WHERE task_id=")
            .push_bind(task.task_id.as_str().to_owned());
    }
    for row in query.build().fetch_all(&mut *tx).await? {
        rows.insert(row.try_get::<String, _>("task_id")?, row);
    }
    for task in tasks {
        let id = task.task_id.clone();
        let action = rows.remove(id.as_str()).and_then(|row| {
            if row
                .try_get::<Option<&str>, _>("next_run_at")
                .ok()?
                .is_some()
                && task.next_run_at.is_none()
            {
                return None;
            }
            if let Some(tuning) = row.try_get::<Option<&str>, _>("tuning_json").ok()? {
                serde_json::from_str::<crate::journal::ScheduleTuning>(tuning).ok()?;
            }
            let stored = Stored {
                launch: row.try_get("launch").ok()?,
                launch_state: row.try_get("launch_state").ok()?,
                launch_json: row.try_get("launch_json").ok()?,
                launch_receipt: row.try_get("launch_receipt").ok()?,
                previous_thread_id: row.try_get("previous_thread_id").ok()?,
            };
            if let Some(prior) = &stored.previous_thread_id {
                if prior.is_empty() {
                    return None;
                }
                result
                    .previous
                    .insert(id.clone(), ThreadId::new(prior.clone()));
            }
            reconcile(task, stored)
        });
        match action {
            Some(Action::Idle) => {}
            Some(Action::Finish(accepted)) => {
                // A downgraded daemon can already have run a later slot.
                // Appending the older receipt last would overwrite that
                // run's overlap guard. The old daemon already advanced
                // beyond this receipt, so leave its history in place.
                let prior = accepted
                    .intent
                    .task
                    .last_run
                    .as_ref()
                    .map_or(0, |run| run.run_id);
                let superseded:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM daemon_schedule_runs WHERE task_id=? AND outcome='started' AND run_id>?)")
                    .bind(id.as_str()).bind(i64::try_from(prior).unwrap_or(i64::MAX)).fetch_one(&mut *tx).await?;
                if superseded {
                    tracing::warn!(task=%id, "an older daemon already recorded a later run. Keeping its history");
                    sqlx::query("UPDATE daemon_schedules SET launch=NULL, launch_state=NULL, launch_json=NULL, launch_receipt=NULL WHERE task_id=?")
                        .bind(id.as_str()).execute(&mut *tx).await?;
                    continue;
                }
                // A one-shot or an uncomputable clock had no successor.
                // Recompute the final state from the slot in record().
                if accepted.intent.trigger == Trigger::Scheduled
                    && task.enabled
                    && task.next_run_at.is_none()
                    && task.schedule == accepted.intent.task.schedule
                    && task.timezone == accepted.intent.task.timezone
                {
                    task.next_run_at = accepted.intent.task.next_run_at;
                }
                result.accepted.insert(id, *accepted);
            }
            Some(Action::Retry(key, intent)) => {
                result.retry.insert(id, (key, *intent));
            }
            Some(Action::Return(intent)) => {
                if refund(task, &intent) {
                    crate::journal::upsert_schedule_row(&mut tx, task).await?;
                }
                sqlx::query("UPDATE daemon_schedules SET launch=NULL,launch_state=NULL,launch_json=NULL WHERE task_id=? AND launch_receipt IS NULL AND launch_state IN ('admitted','cancelled')")
                    .bind(id.as_str()).execute(&mut *tx).await?;
            }
            None => {
                tracing::error!(task=%id,"unreadable scheduled dispatch. Holding until repair");
                result.held.insert(id);
            }
        }
    }
    tx.commit().await?;
    Ok(result)
}

fn refund(task: &mut ScheduleTask, intent: &Intent) -> bool {
    // No accepted prompt. Only undo a marker this admission
    // spent. An edit can have armed an entirely different slot.
    if (intent.trigger == Trigger::Scheduled
        || (intent.trigger == Trigger::Manual && is_wakeup(&intent.task)))
        && let Some(slot) = intent.task.schedule.once_slot(&intent.task.timezone)
        && task.once_consumed_slot.as_ref() == Some(&slot)
        && task.schedule.once_slot(&task.timezone).as_ref() == Some(&slot)
    {
        task.once_consumed_slot = None;
        task.once_consumed = false;
        if let Some(due) = intent.task.next_run_at {
            // A paused task has no visible clock. Keep the original slot
            // resumable even if its date passes before it is enabled.
            task.once_retry.get_or_insert((due, 0));
        }
        if task.enabled {
            task.next_run_at = intent.task.next_run_at;
        }
        return true;
    }

    false
}

/// Read the original due time, including for a manual wake-up recovered
/// after restart. The caller owns the task write lock. Retiring this same
/// unaccepted key in the history transaction is the final comparison.
pub(super) async fn refund_failed(
    journal: &dyn Journal,
    task: &mut ScheduleTask,
    key: &str,
) -> Result<Option<DateTime<Utc>>, JournalError> {
    let pool = journal
        .sql_pool()
        .ok_or_else(|| JournalError::Migration("Missing dispatch journal".into()))?;
    let json: String = sqlx::query_scalar(
        "SELECT launch_json FROM daemon_schedules WHERE task_id=? AND launch=?
         AND launch_state IN ('admitted','cancelled') AND launch_receipt IS NULL",
    )
    .bind(task.task_id.as_str())
    .bind(key)
    .fetch_one(pool)
    .await?;
    let intent: Intent = serde_json::from_str(&json)?;
    if intent.task.task_id != task.task_id
        || (intent.trigger == Trigger::Scheduled && intent.key() != key)
    {
        return Err(JournalError::Migration("The failed launch changed.".into()));
    }
    if !refund(task, &intent) {
        return Ok(None);
    }
    if let Some(due) = intent.task.next_run_at {
        let failures = if task.updated_at == intent.task.updated_at {
            task.once_retry
                .map_or(1, |(_, count)| count.saturating_add(1))
        } else {
            0
        };
        task.once_retry = Some((due, failures));
    }
    Ok(Some(intent.task.updated_at))
}

/// An edit won the race with the accepting append. Only undo the
/// matching unaccepted reservation, never spend the edited slot on it.
pub(super) async fn cancel(
    journal: &dyn Journal,
    task: &mut ScheduleTask,
    key: &str,
) -> Result<(), JournalError> {
    let pool = journal
        .sql_pool()
        .ok_or_else(|| JournalError::Migration("Missing dispatch journal".into()))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let json: String = sqlx::query_scalar(
        "SELECT launch_json FROM daemon_schedules
        WHERE task_id=? AND launch=? AND launch_state='cancelled' AND launch_receipt IS NULL",
    )
    .bind(task.task_id.as_str())
    .bind(key)
    .fetch_one(&mut *tx)
    .await?;
    let intent: Intent = serde_json::from_str(&json)?;
    if intent.task.task_id != task.task_id
        || (intent.trigger == Trigger::Scheduled && intent.key() != key)
    {
        return Err(JournalError::Migration(
            "The cancelled launch changed.".into(),
        ));
    }
    if refund(task, &intent) {
        crate::journal::upsert_schedule_row(&mut tx, task).await?;
    }
    sqlx::query("UPDATE daemon_schedules SET launch=NULL,launch_json=NULL,launch_state=NULL WHERE task_id=?")
        .bind(task.task_id.as_str()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
