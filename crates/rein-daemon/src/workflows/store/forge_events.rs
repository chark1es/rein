//! What a workflow's repository triggers have already seen.
//!
//! One row per workflow and event says since when it watches which
//! repository; one row per item says that the item was dealt with, whether it
//! started a run or was too old to. The run itself also carries a key naming
//! the item, so a stop between the two writes still starts it once.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rein_protocol::WorkflowEventKind;
use sqlx::Row;

use super::{Result, Store, immediate, parse_time, time};

pub(super) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_events (
    workflow TEXT NOT NULL,
    event TEXT NOT NULL,
    source TEXT NOT NULL,
    armed_at TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    floor INTEGER NOT NULL,
    PRIMARY KEY (workflow, event)
);
CREATE TABLE IF NOT EXISTS workflow_event_items (
    workflow TEXT NOT NULL,
    event TEXT NOT NULL,
    number INTEGER NOT NULL,
    PRIMARY KEY (workflow, event, number)
);
"#;

/// Items remembered one by one; older ones are covered by the floor.
const KEEP_ITEMS: i64 = 500;

/// Where one workflow's watch of one event stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventState {
    /// The repository it watches.
    pub source: String,
    /// When it started watching. Nothing opened earlier starts a run.
    pub armed_at: DateTime<Utc>,
    /// When the last complete look began.
    pub checked_at: DateTime<Utc>,
    /// Items up to this number are done with.
    pub floor: u32,
}

fn number_from(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

impl Store {
    /// The stored watch, when there is one.
    pub async fn event_state(
        &self,
        workflow: &str,
        event: WorkflowEventKind,
    ) -> Result<Option<EventState>> {
        let row = sqlx::query(
            "SELECT source, armed_at, checked_at, floor FROM workflow_events
             WHERE workflow = ? AND event = ?",
        )
        .bind(workflow)
        .bind(event.as_str())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        // An unreadable time reads as no watch, which starts a new one: that
        // can skip an item but never replays old ones.
        let (Some(armed_at), Some(checked_at)) = (
            parse_time(row.try_get("armed_at")?),
            parse_time(row.try_get("checked_at")?),
        ) else {
            return Ok(None);
        };
        Ok(Some(EventState {
            source: row.try_get("source")?,
            armed_at,
            checked_at,
            floor: number_from(row.try_get("floor")?),
        }))
    }

    /// Starts watching `source` from `now` on, forgetting any earlier watch.
    pub async fn arm_event(
        &self,
        workflow: &str,
        event: WorkflowEventKind,
        source: &str,
        floor: u32,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut tx = immediate(&self.writer).await?;
        sqlx::query("DELETE FROM workflow_event_items WHERE workflow = ? AND event = ?")
            .bind(workflow)
            .bind(event.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workflow_events (workflow, event, source, armed_at, checked_at, floor)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (workflow, event) DO UPDATE SET source = excluded.source,
                armed_at = excluded.armed_at, checked_at = excluded.checked_at,
                floor = excluded.floor",
        )
        .bind(workflow)
        .bind(event.as_str())
        .bind(source)
        .bind(time(now))
        .bind(time(now))
        .bind(i64::from(floor))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every watch, by workflow and event.
    pub async fn armed_events(&self) -> Result<Vec<(String, WorkflowEventKind)>> {
        let rows = sqlx::query("SELECT workflow, event FROM workflow_events")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let event: String = row.try_get("event")?;
            if let Some(event) = WorkflowEventKind::parse(&event) {
                out.push((row.try_get("workflow")?, event));
            }
        }
        Ok(out)
    }

    /// Stops a watch and forgets what it saw.
    pub async fn disarm_event(&self, workflow: &str, event: WorkflowEventKind) -> Result<()> {
        let mut tx = immediate(&self.writer).await?;
        for sql in [
            "DELETE FROM workflow_event_items WHERE workflow = ? AND event = ?",
            "DELETE FROM workflow_events WHERE workflow = ? AND event = ?",
        ] {
            sqlx::query(sql)
                .bind(workflow)
                .bind(event.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The items already dealt with above the floor.
    pub async fn seen_event_items(
        &self,
        workflow: &str,
        event: WorkflowEventKind,
    ) -> Result<HashSet<u32>> {
        let rows =
            sqlx::query("SELECT number FROM workflow_event_items WHERE workflow = ? AND event = ?")
                .bind(workflow)
                .bind(event.as_str())
                .fetch_all(&self.pool)
                .await?;
        rows.iter()
            .map(|row| Ok(number_from(row.try_get("number")?)))
            .collect()
    }

    /// Records that an item was dealt with.
    pub async fn mark_event_item(
        &self,
        workflow: &str,
        event: WorkflowEventKind,
        number: u32,
    ) -> Result<()> {
        sqlx::query(
            "INSERT OR IGNORE INTO workflow_event_items (workflow, event, number) VALUES (?, ?, ?)",
        )
        .bind(workflow)
        .bind(event.as_str())
        .bind(i64::from(number))
        .execute(&self.writer)
        .await?;
        Ok(())
    }

    /// Records a complete look that began at `checked_at`, and folds all but
    /// the newest items into the floor.
    pub async fn event_checked(
        &self,
        workflow: &str,
        event: WorkflowEventKind,
        checked_at: DateTime<Utc>,
    ) -> Result<()> {
        let mut tx = immediate(&self.writer).await?;
        sqlx::query(
            "UPDATE workflow_events SET checked_at = ?3, floor = MAX(floor, COALESCE((
                SELECT number FROM workflow_event_items WHERE workflow = ?1 AND event = ?2
                ORDER BY number DESC LIMIT 1 OFFSET ?4), 0))
             WHERE workflow = ?1 AND event = ?2",
        )
        .bind(workflow)
        .bind(event.as_str())
        .bind(time(checked_at))
        .bind(KEEP_ITEMS)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM workflow_event_items WHERE workflow = ?1 AND event = ?2 AND number <= (
                SELECT floor FROM workflow_events WHERE workflow = ?1 AND event = ?2)",
        )
        .bind(workflow)
        .bind(event.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUE: WorkflowEventKind = WorkflowEventKind::IssueOpened;

    #[tokio::test]
    async fn old_items_fold_into_the_floor_and_a_new_watch_starts_clean() {
        let store = Store::in_memory().await.expect("store");
        let now = Utc::now();
        store
            .arm_event("w", ISSUE, "github|app", 10, now)
            .await
            .expect("arm");
        for number in 11..=(10 + 503) {
            store
                .mark_event_item("w", ISSUE, number)
                .await
                .expect("mark");
        }
        store.event_checked("w", ISSUE, now).await.expect("checked");
        let state = store
            .event_state("w", ISSUE)
            .await
            .expect("read")
            .expect("armed");
        assert_eq!(state.floor, 13);
        let seen = store.seen_event_items("w", ISSUE).await.expect("seen");
        assert_eq!(seen.len(), 500);
        assert!(!seen.contains(&13) && seen.contains(&14));

        store
            .arm_event("w", ISSUE, "github|other", 2, now)
            .await
            .expect("arm again");
        assert!(
            store
                .seen_event_items("w", ISSUE)
                .await
                .expect("seen")
                .is_empty()
        );
        store.disarm_event("w", ISSUE).await.expect("disarm");
        assert!(store.armed_events().await.expect("armed").is_empty());
    }
}
