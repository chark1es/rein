//! How many of one thread's subagents may be at work at once (ADR-273).
//!
//! The records are the count: a thread's own direct children whose run has
//! not ended, on whatever computer they run. A start that does not have its
//! record in place yet (its checkout is still being made, say) holds a
//! [`Place`] instead, taken under the same lock as the count, so two starts
//! never both take the last one. A place that is dropped is given back, so
//! no failure path has to remember to.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rein_protocol::ThreadId;

use super::{Inner, Record, SubagentError};

/// The places held, by parent thread.
#[derive(Clone, Default)]
pub(super) struct Places(Arc<Mutex<HashMap<ThreadId, usize>>>);

impl Places {
    pub(super) fn any_held(&self) -> bool {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        !held.is_empty()
    }

    fn held(&self, parent: &ThreadId) -> usize {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.get(parent).copied().unwrap_or(0)
    }
}

/// One start's place among its parent's subagents, until it is dropped.
pub(super) struct Place {
    places: Places,
    parent: ThreadId,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut held = self.places.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = held.get_mut(&self.parent) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.parent);
            }
        }
    }
}

/// "1 subagent", "3 subagents".
pub(super) fn subagents(count: usize) -> String {
    format!("{count} subagent{}", if count == 1 { "" } else { "s" })
}

/// What a person reads when a start is refused.
pub(super) fn refusal(limit: &u8, active: &usize) -> String {
    format!(
        "This thread has {} at work, and this computer allows {limit} at once. Wait for one to \
         finish or stop one, then try again. The limit is in Settings, under Threads.",
        subagents(*active)
    )
}

impl Inner {
    /// The most subagents one thread may have at work, when limited.
    pub(super) async fn active_limit(&self) -> Option<u8> {
        self.threads
            .thread_lifecycle_settings()
            .await
            .active_subagent_limit()
    }

    /// How many of `parent`'s subagents are at work or being started. A child
    /// that runs here for another computer counts there, not here.
    fn active(&self, records: &HashMap<String, Record>, parent: &ThreadId) -> usize {
        let running = records
            .values()
            .filter(|record| {
                record.origin.is_none()
                    && &record.view.parent_thread_id == parent
                    && !record.view.is_terminal()
            })
            .count();
        running + self.places.held(parent) + self.threads.held_child_count(parent)
    }

    /// The limit, and how many of `parent`'s subagents are at work.
    pub(super) async fn active_places(&self, parent: &ThreadId) -> (Option<u8>, usize) {
        let limit = self.active_limit().await;
        let records = self.records.lock().await;
        (limit, self.active(&records, parent))
    }

    /// Refuses one more subagent of `parent` at the limit. The caller holds
    /// the records' lock until its record counts, or takes a [`Place`].
    pub(super) fn check_place(
        &self,
        records: &HashMap<String, Record>,
        parent: &ThreadId,
        limit: Option<u8>,
    ) -> Result<(), SubagentError> {
        let active = self.active(records, parent);
        match limit {
            Some(limit) if active >= usize::from(limit) => {
                Err(SubagentError::AtLimit { limit, active })
            }
            _ => Ok(()),
        }
    }

    /// Checks the limit and holds a place for a start whose record comes
    /// later. Held without a limit too: one may be set meanwhile.
    pub(super) fn hold_place(
        &self,
        records: &HashMap<String, Record>,
        parent: &ThreadId,
        limit: Option<u8>,
    ) -> Result<Place, SubagentError> {
        self.check_place(records, parent, limit)?;
        let mut held = self.places.0.lock().unwrap_or_else(PoisonError::into_inner);
        *held.entry(parent.clone()).or_default() += 1;
        Ok(Place {
            places: self.places.clone(),
            parent: parent.clone(),
        })
    }

    /// [`Self::hold_place`] for a caller that does not hold the records.
    pub(super) async fn take_place(&self, parent: &ThreadId) -> Result<Place, SubagentError> {
        let limit = self.active_limit().await;
        let records = self.records.lock().await;
        self.hold_place(&records, parent, limit)
    }
}

#[cfg(test)]
mod tests {
    use rein_protocol::{SubagentId, SubagentIsolation, SubagentState, ThreadLifecycleSettings};

    use super::super::SubagentManager;
    use super::super::tests::{finished, supervisor, test_record};
    use super::*;

    async fn limit_to(subagents: &SubagentManager, limit: u8) {
        subagents
            .inner
            .threads
            .set_thread_lifecycle_settings(ThreadLifecycleSettings {
                max_active_subagents: Some(limit),
                ..Default::default()
            })
            .await
            .expect("settings");
    }

    /// Puts a child of `th_parent` in `state` among the records.
    async fn child(
        subagents: &SubagentManager,
        id: &str,
        state: SubagentState,
        change: impl FnOnce(&mut Record),
    ) {
        let mut record = test_record(finished(id, state, "", None));
        change(&mut record);
        let mut records = subagents.inner.records.lock().await;
        records.insert(id.into(), record);
    }

    fn parent() -> ThreadId {
        ThreadId::new("th_parent")
    }

    #[tokio::test]
    async fn only_a_threads_own_unfinished_children_count() {
        let data = tempfile::tempdir().expect("data");
        let subagents = supervisor(data.path()).await;
        assert!(!subagents.has_pending_work().await);
        let place = subagents.inner.take_place(&parent()).await.unwrap();
        assert!(subagents.has_pending_work().await);
        drop(place);
        assert!(!subagents.has_pending_work().await);
        for (id, state) in [
            ("sa_1", SubagentState::Starting),
            ("sa_2", SubagentState::Running),
            ("sa_3", SubagentState::AwaitingApproval),
            ("sa_4", SubagentState::Scheduled),
            ("sa_5", SubagentState::Completed),
            ("sa_6", SubagentState::Failed),
            ("sa_7", SubagentState::Cancelled),
            ("sa_8", SubagentState::BudgetExceeded),
        ] {
            child(&subagents, id, state, |_| {}).await;
        }
        // A grandchild counts for the child that started it.
        child(&subagents, "sa_9", SubagentState::Running, |record| {
            record.view.parent_thread_id = ThreadId::new("th_sa_2");
        })
        .await;
        // A run that goes on after a restart counts like any other.
        child(&subagents, "sa_10", SubagentState::Running, |record| {
            record.continuing_until = Some(std::time::Instant::now());
        })
        .await;
        let inner = &subagents.inner;
        assert_eq!(inner.active_places(&parent()).await, (None, 5));
        assert!(subagents.has_pending_work().await);
        assert!(inner.take_place(&parent()).await.is_ok(), "no limit is set");

        limit_to(&subagents, 6).await;
        assert!(inner.take_place(&parent()).await.is_ok());
        // Lowered below what runs: nothing stops, and nothing more starts.
        limit_to(&subagents, 2).await;
        assert_eq!(inner.active_places(&parent()).await, (Some(2), 5));
        assert!(matches!(
            inner.take_place(&parent()).await,
            Err(SubagentError::AtLimit {
                limit: 2,
                active: 5
            })
        ));
        assert!(inner.take_place(&ThreadId::new("th_sa_2")).await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn starts_at_the_same_moment_never_share_the_last_place() {
        let data = tempfile::tempdir().expect("data");
        let subagents = supervisor(data.path()).await;
        child(&subagents, "sa_1", SubagentState::Running, |_| {}).await;
        limit_to(&subagents, 2).await;
        let starts: Vec<_> = (0..16)
            .map(|_| {
                let inner = Arc::clone(&subagents.inner);
                tokio::spawn(async move { inner.take_place(&parent()).await })
            })
            .collect();
        let mut held = Vec::new();
        for start in starts {
            held.extend(start.await.expect("start").ok());
        }
        assert_eq!(held.len(), 1);
        // A start that failed gives its place back.
        held.clear();
        assert_eq!(subagents.inner.active_places(&parent()).await.1, 1);
        assert!(subagents.inner.take_place(&parent()).await.is_ok());
    }

    #[tokio::test]
    async fn spawns_and_follow_ups_are_refused_at_the_limit() {
        let data = tempfile::tempdir().expect("data");
        let folder = tempfile::tempdir().expect("folder");
        let (subagents, parent) =
            super::super::tests::supervisor_with_parent(data.path(), folder.path()).await;
        child(&subagents, "sa_done", SubagentState::Completed, |record| {
            record.view.parent_thread_id = parent.clone();
        })
        .await;
        let request = rein_protocol::SpawnSubagentRequest {
            parent_thread: parent.clone(),
            task: "help".into(),
            harness: None,
            host: None,
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Worktree,
            context: Default::default(),
            budget: Default::default(),
            launch: Default::default(),
        };
        limit_to(&subagents, 1).await;
        // The folder is no repository: the start fails and holds nothing.
        assert!(matches!(
            subagents.spawn(request.clone()).await,
            Err(SubagentError::Invalid(_))
        ));
        assert_eq!(subagents.inner.active_places(&parent).await, (Some(1), 0));

        child(&subagents, "sa_busy", SubagentState::Running, |record| {
            record.view.parent_thread_id = parent.clone();
        })
        .await;
        let refused = |result: Result<_, SubagentError>| {
            let error = result.expect_err("refused at the limit");
            assert!(matches!(
                error,
                SubagentError::AtLimit {
                    limit: 1,
                    active: 1
                }
            ));
        };
        refused(subagents.spawn(request).await);
        let done = SubagentId::new("sa_done");
        refused(subagents.follow_up(&done, "more", None).await);
        let view = subagents.get(&done).await.expect("view");
        assert_eq!(view.state, SubagentState::Completed, "it reads as before");

        // A finished child on another computer needs a place here too.
        subagents
            .inner
            .records
            .lock()
            .await
            .get_mut("sa_done")
            .expect("record")
            .view
            .remote = Some(rein_protocol::SubagentRemote {
            machine_id: Some("m_studio".into()),
            machine_name: "Studio".into(),
            reachable: true,
            last_seen: None,
            native_subagents: Vec::new(),
            subagents: Vec::new(),
        });
        refused(subagents.follow_up(&done, "more", None).await);
    }
}
