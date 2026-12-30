//! What a workflow step does on a thread it did not create, or after its
//! first turn (ADR-152).
//!
//! A step's message is named before it is sent ([`client_item_id`]), so the
//! turn it opens can be found in the thread's log and a resend after a restart
//! finds the first one. It is sent on the person's behalf but never taken for
//! their word: it yields to their Stop and does not end it.
//!
//! The turns rein starts because something the thread waited for happened are
//! named too ([`WakeKind`]), so a step that waits for them can tell them from
//! a message the person sent.

use super::*;

/// Why rein started a turn by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeKind {
    /// A watched pull request changed.
    PullRequest,
    /// A subagent finished, or a one-time wake-up came due.
    Background,
}

impl WakeKind {
    const ALL: [Self; 2] = [Self::PullRequest, Self::Background];

    const fn prefix(self) -> &'static str {
        match self {
            Self::PullRequest => "item_wake_pr_",
            Self::Background => "item_wake_bg_",
        }
    }

    fn new_item_id(self) -> String {
        format!("{}{}", self.prefix(), uuid::Uuid::now_v7().simple())
    }

    /// The wake whose message is `item_id`.
    pub(crate) fn of_item(item_id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| item_id.starts_with(kind.prefix()))
    }
}

/// Where a step's message is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowMessage {
    /// It never reached the thread.
    Unsent,
    /// It waits behind another turn.
    Queued(QueuedMessageId),
    /// It opened its turn, or is about to.
    Started,
    /// It was taken out of the queue before it started.
    Removed,
}

impl ThreadManager {
    /// [`Self::send_automatic_message`] for a turn that starts because
    /// something the thread waited for happened.
    pub(crate) async fn send_wake(
        &self,
        thread_id: &ThreadId,
        kind: WakeKind,
        text: String,
        ceiling: Option<RuntimeMode>,
        grant: Option<WorkGrant>,
    ) -> Result<AcceptedMessage, ManagerError> {
        self.send_guarded_wake(thread_id, kind, text, ceiling, grant, Vec::new())
            .await
    }

    pub(crate) async fn send_guarded_wake(
        &self,
        thread_id: &ThreadId,
        kind: WakeKind,
        text: String,
        ceiling: Option<RuntimeMode>,
        grant: Option<WorkGrant>,
        pr_news: Vec<crate::pr_links::PrNews>,
    ) -> Result<AcceptedMessage, ManagerError> {
        self.send_message_with_work(
            thread_id,
            text,
            Vec::new(),
            SendWork {
                client_message_id: pr_news.first().and_then(|part| part.ticket.clone()),
                pr_news,
                ceiling,
                grant,
                item_id: Some(kind.new_item_id()),
                automatic: true,
                ..SendWork::default()
            },
        )
        .await
    }

    /// Whether a workflow step may write to `thread_id`: one of the person's
    /// own threads on this computer, neither archived nor stopped by them.
    /// A subagent, a side chat, a thread another computer runs here and one
    /// working for an outside agent belong to someone else.
    pub(crate) async fn check_workflow_target(
        &self,
        thread_id: &ThreadId,
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        if !self
            .permits_agent_control(thread_id, &self.local_host(), None)
            .await
        {
            return Err(ManagerError::Conflict(format!(
                "thread {thread_id} is a subagent, a side chat or works for someone else, so a workflow cannot continue it"
            )));
        }
        let record = handle.lock().await;
        if record.state.is_archived() {
            return Err(ManagerError::Conflict(format!(
                "thread {thread_id} is archived; restore it before a workflow continues it"
            )));
        }
        record.check_person_stop(true)
    }

    /// Where the message a step named `message_id` is.
    pub(crate) async fn workflow_message(
        &self,
        thread_id: &ThreadId,
        message_id: &str,
    ) -> Result<WorkflowMessage, ManagerError> {
        let item_id = client_item_id(message_id);
        let handle = self.inner.handle(thread_id).await?;
        {
            let record = handle.lock().await;
            let named =
                |stored: &StoredQueuedMessage| stored.item_id.as_deref() == Some(item_id.as_str());
            if let Some(row) = record.meta.queued.iter().find(|stored| named(stored)) {
                return Ok(WorkflowMessage::Queued(row.message.message_id.clone()));
            }
            if record
                .meta
                .claimed
                .iter()
                .any(|claim| named(&claim.message))
            {
                return Ok(WorkflowMessage::Started);
            }
        }
        let failed =
            |error: crate::journal::JournalError| ManagerError::Internal(error.to_string());
        if self
            .inner
            .journal
            .message_item(thread_id, &item_id)
            .await
            .map_err(failed)?
            .is_some()
        {
            return Ok(WorkflowMessage::Started);
        }
        let receipt = self
            .inner
            .journal
            .send_receipt(thread_id, message_id, self.now())
            .await
            .map_err(failed)?;
        Ok(if receipt.is_some() {
            WorkflowMessage::Removed
        } else {
            WorkflowMessage::Unsent
        })
    }

    /// Sends a step's message under its name, once. Its turn runs with no more
    /// autonomy than `ceiling`.
    pub(crate) async fn send_workflow_message(
        &self,
        thread_id: &ThreadId,
        message_id: &str,
        text: String,
        ceiling: RuntimeMode,
    ) -> Result<(), ManagerError> {
        if self.workflow_message(thread_id, message_id).await? != WorkflowMessage::Unsent {
            return Ok(());
        }
        self.check_workflow_target(thread_id).await?;
        self.send_message_with_work(
            thread_id,
            text,
            Vec::new(),
            SendWork {
                ceiling: Some(ceiling),
                item_id: Some(client_item_id(message_id)),
                client_message_id: Some(message_id.to_owned()),
                automatic: true,
                yields_to_stop: true,
                ..SendWork::default()
            },
        )
        .await
        .map(|_| ())
    }

    /// Takes a step's message out of the queue if it still waits there.
    pub(crate) async fn unqueue_workflow_message(
        &self,
        thread_id: &ThreadId,
        message_id: &str,
    ) -> Result<(), ManagerError> {
        let WorkflowMessage::Queued(queued) = self.workflow_message(thread_id, message_id).await?
        else {
            return Ok(());
        };
        let removed = self
            .queue_message(thread_id, &queued, QueueAction::Remove)
            .await;
        let Err(error) = removed else {
            return Ok(());
        };
        match self.workflow_message(thread_id, message_id).await? {
            WorkflowMessage::Queued(_) => Err(error),
            // It started in between: its turn is stopped like any other.
            _ => Ok(()),
        }
    }

    /// What the thread waits on right now, read from every source rather than
    /// from the last published summary.
    pub(crate) async fn workflow_waits(
        &self,
        thread_id: &ThreadId,
    ) -> Vec<rein_protocol::ThreadWait> {
        let Ok(handle) = self.inner.handle(thread_id).await else {
            return Vec::new();
        };
        let mut record = handle.lock().await;
        if record.state.is_settled() {
            return Vec::new();
        }
        self.inner.gather_waits(&mut record, self.now()).0
    }

    /// Ends what the thread waits on, as a Stop with no turn running does, so
    /// nothing a cancelled step was waiting for starts another turn.
    pub(crate) async fn end_workflow_waits(
        &self,
        thread_id: &ThreadId,
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        match self.stop_waiting(&handle, thread_id).await {
            // Nothing was waited on.
            Ok(()) | Err(ManagerError::Conflict(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// While a step's work `holder` runs on a thread that existed before it,
    /// the thread's agent gets no control over other threads: the turn runs by
    /// itself, like the ones [`AGENT_LAUNCH_PREFIX`] marks.
    pub(crate) fn hold_for_workflow(&self, thread_id: &ThreadId, holder: &str) {
        self.workflow_holds()
            .entry(thread_id.as_str().to_owned())
            .or_default()
            .insert(holder.to_owned());
    }

    /// Ends [`Self::hold_for_workflow`].
    pub(crate) fn release_from_workflow(&self, thread_id: &ThreadId, holder: &str) {
        let mut holds = self.workflow_holds();
        if let Some(holders) = holds.get_mut(thread_id.as_str()) {
            holders.remove(holder);
            if holders.is_empty() {
                holds.remove(thread_id.as_str());
            }
        }
    }

    /// Whether a workflow step's work runs on a thread it did not create.
    pub(super) fn held_for_workflow(&self, thread_id: &ThreadId) -> bool {
        self.workflow_holds().contains_key(thread_id.as_str())
    }

    fn workflow_holds(&self) -> std::sync::MutexGuard<'_, HashMap<String, HashSet<String>>> {
        self.inner
            .workflow_holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use rein_harness::FakeHarness;

    use super::*;
    use crate::harnesses::StaticHarnessCatalog;
    use crate::journal::SqliteJournal;

    /// A person's own full-access thread; its first turn runs until `harness`
    /// ends it.
    async fn rig(harness: FakeHarness) -> (ThreadManager, CreatedThread, tempfile::TempDir) {
        let workspace = tempfile::tempdir().expect("workspace");
        let host = HostId::new("host_test");
        let manager = ThreadManager::open(
            Arc::new(SqliteJournal::in_memory().await.expect("journal")),
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
            host.clone(),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager");
        let created = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "start".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create");
        (manager, created, workspace)
    }

    async fn idle(manager: &ThreadManager, thread: &ThreadId) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while manager.turn_in_flight(thread).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the turn ends");
    }

    async fn send(manager: &ThreadManager, thread: &ThreadId) -> Result<(), ManagerError> {
        manager
            .send_workflow_message(
                thread,
                "workflow-1-0",
                "go on".into(),
                RuntimeMode::FullAccess,
            )
            .await
    }

    #[test]
    fn a_wake_is_told_from_a_message() {
        for kind in WakeKind::ALL {
            assert_eq!(WakeKind::of_item(&kind.new_item_id()), Some(kind));
        }
        assert_eq!(WakeKind::of_item("item_user_1"), None);
        assert_eq!(WakeKind::of_item(&client_item_id("workflow-1-0")), None);
    }

    #[tokio::test]
    async fn a_steps_message_is_sent_once() {
        let (manager, thread, _workspace) = rig(FakeHarness::new()).await;
        let thread = thread.thread_id;
        idle(&manager, &thread).await;
        assert_eq!(
            manager
                .workflow_message(&thread, "workflow-1-0")
                .await
                .unwrap(),
            WorkflowMessage::Unsent
        );
        send(&manager, &thread).await.expect("sent");
        send(&manager, &thread).await.expect("a resend is a no-op");
        idle(&manager, &thread).await;
        assert_eq!(
            manager
                .workflow_message(&thread, "workflow-1-0")
                .await
                .unwrap(),
            WorkflowMessage::Started
        );
        let item = client_item_id("workflow-1-0");
        let sent = manager
            .get_thread(&thread, 0)
            .await
            .expect("thread")
            .events
            .into_iter()
            .filter(|event| {
                matches!(&event.event, Event::ItemCompleted {
                    item: Item::Message { item_id, .. }, ..
                } if item_id == &item)
            })
            .count();
        assert_eq!(sent, 1);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_waiting_message_can_be_taken_back_and_is_not_sent_again() {
        let (harness, _gate) = FakeHarness::new().with_completion_gate();
        let (manager, thread, _workspace) = rig(harness).await;
        let thread = thread.thread_id;
        send(&manager, &thread).await.expect("queued");
        assert!(matches!(
            manager
                .workflow_message(&thread, "workflow-1-0")
                .await
                .unwrap(),
            WorkflowMessage::Queued(_)
        ));
        manager
            .unqueue_workflow_message(&thread, "workflow-1-0")
            .await
            .expect("taken back");
        assert_eq!(
            manager
                .workflow_message(&thread, "workflow-1-0")
                .await
                .unwrap(),
            WorkflowMessage::Removed
        );
        send(&manager, &thread).await.expect("no-op");
        assert_eq!(manager.thread_queue_len(&thread).await, Some(0));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_stopped_an_archived_and_an_unknown_thread_are_refused() {
        let (manager, thread, _workspace) = rig(FakeHarness::new()).await;
        let thread = thread.thread_id;
        idle(&manager, &thread).await;
        manager.archive_thread(&thread).await.expect("archive");
        let error = send(&manager, &thread).await.unwrap_err();
        assert!(error.to_string().contains("archived"), "{error}");
        manager.unarchive_thread(&thread).await.expect("restore");
        manager
            .inner
            .handle(&thread)
            .await
            .expect("handle")
            .lock()
            .await
            .meta
            .restart
            .stopped_at = Some(manager.now());
        let error = send(&manager, &thread).await.unwrap_err();
        assert!(error.to_string().contains("the person stopped"), "{error}");
        assert!(matches!(
            send(&manager, &ThreadId::new("th_none")).await,
            Err(ManagerError::NotFound(_))
        ));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_held_thread_gives_its_agent_no_control_over_others() {
        let (harness, _gate) = FakeHarness::new().with_completion_gate();
        let (manager, created, _workspace) = rig(harness).await;
        let thread = created.thread_id;
        let host = manager.local_host();
        let caller = Some((HarnessKind::ClaudeCode, None));
        assert!(manager.permits_agent_control(&thread, &host, caller).await);
        manager.hold_for_workflow(&thread, "one");
        manager.hold_for_workflow(&thread, "two");
        manager.release_from_workflow(&thread, "one");
        assert!(!manager.permits_agent_control(&thread, &host, caller).await);
        // It is still a thread a step may write to.
        manager
            .check_workflow_target(&thread)
            .await
            .expect("a target");
        manager.release_from_workflow(&thread, "two");
        assert!(manager.permits_agent_control(&thread, &host, caller).await);
        manager.shutdown().await;
    }
}
