//! The archive and marking a thread unread (ADR-274).
//!
//! Archiving is a stored fact of its own (`ThreadEvent::Archived`), never
//! read off a settlement. It ends what settling ends, through the same path
//! ([`ThreadManager::put_away`]), so nothing rein runs by itself is left to
//! wake a thread nobody lists. The journal keeps every message.

use super::*;

impl ThreadRecord {
    /// Refuses a thread no list shows as a row: it lists under its thread,
    /// and could not be found again from the archive.
    pub(super) fn check_archivable(&self) -> Result<(), ManagerError> {
        if groups::groupable(&self.meta) {
            return Ok(());
        }
        Err(ManagerError::Conflict(
            "a subagent or side chat is put away with its thread; archive that thread instead"
                .into(),
        ))
    }
}

impl ThreadManager {
    /// Archives a thread. Refused when [`Self::settle_thread`] would be, and
    /// for a subagent or a side chat. A second archive changes nothing.
    pub async fn archive_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadSummary, ManagerError> {
        self.put_away(thread_id, PutAway::Archive).await
    }

    /// Restores an archived thread, to Settled if it was settled before and
    /// to Active otherwise. Writes nothing for a thread that is not archived.
    pub async fn unarchive_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        let now = self.now();
        if !record.state.is_archived() {
            return Ok(record.summary(&self.inner.options.settings, now));
        }
        let domain = vec![ThreadEvent::Unarchived { at: now }];
        self.inner
            .emit(&mut record, domain, Vec::new())
            .await
            .map(|(summary, _)| summary)
    }

    /// Marks the last finished turn as not seen yet, until the next visit.
    pub async fn mark_thread_unread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        let now = self.now();
        if record.state.last_turn_completed_at.is_none() {
            return Err(ManagerError::Conflict(format!(
                "thread {thread_id} has no finished turn to mark unread"
            )));
        }
        if rein_core::is_unread(&record.state) {
            return Ok(record.summary(&self.inner.options.settings, now));
        }
        let domain = vec![ThreadEvent::MarkedUnread { at: now }];
        self.inner
            .emit(&mut record, domain, Vec::new())
            .await
            .map(|(summary, _)| summary)
    }
}
