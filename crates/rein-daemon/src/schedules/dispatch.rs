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
    for row in sqlx::query(
        "SELECT task_id, launch, launch_state, launch_json, launch_receipt, previous_thread_id,
        next_run_at, tuning_json
        FROM daemon_schedules",
    )
    .fetch_all(&mut *tx)
    .await?
    {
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
                result.accepted.insert(id, *accepted);
            }
            Some(Action::Retry(key, intent)) => {
                result.retry.insert(id, (key, *intent));
            }
            Some(Action::Return(intent)) => {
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
                    if task.enabled {
                        task.next_run_at = intent.task.next_run_at;
                    }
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
